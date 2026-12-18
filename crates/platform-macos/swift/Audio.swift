// opendive Swift bridge — audio.
//
// One AVAudioEngine per voice stream. With voice processing on, the
// microphone runs through Apple's VoiceProcessingIO unit (echo
// cancellation, noise suppression, automatic gain), and the model's speech
// plays through that same unit, so the echo canceller hears exactly what
// the speakers play. Also here: the default output's mute, and the
// microphone permission (read without prompting).
//
// Real-time rules: the capture and render blocks call straight into Rust,
// each under an unfair lock of its own (capture and render may run on two
// IO threads, and must not wait on each other) that they only ever try:
// when `od_audio_stop` holds it the stream is going away, and the block
// skips (render plays silence). They neither allocate nor wait.
//
// Measured on an M4 MacBook Air (macOS 26) with voice processing on: the
// input node delivers 7 identical channels at 48 kHz (channel 0 is the
// processed microphone); the engine starts only if the main mixer is
// connected to the output node explicitly, at the hardware rate (-10875
// otherwise). The IO buffer sets how soon a flush is heard: at the default
// 512 frames a 24 kHz source renders 256 frames every 10.67 ms, 11.7 ms
// ahead of the hardware; at 128 frames, 64 every 2.67 ms, 3.8 ms ahead
// (CPU 12% of a core either way). The built-in speakers add 12.8 ms of
// their own (device plus stream latency, their DSP). The IO buffer size is
// per process: other apps keep theirs.

import AVFoundation
import AudioToolbox
import CoreAudio
import Foundation
import os

/// Capture callback into Rust: (context, samples, frame count, samples per
/// frame (1 unless the buffer is interleaved; channel 0 is first), sample
/// rate, ns of the first sample on the `od_audio_now_ns` clock).
public typealias ODAudioInputCallback = @convention(c) (
    UnsafeMutableRawPointer?, UnsafePointer<Float>?, Int32, Int32, Double, UInt64
) -> Void

/// Render callback into Rust: (context, mono output, frame count, ns at
/// which the first sample leaves the speaker). Returns the frames it filled
/// from its queue, having zero-filled the rest.
public typealias ODAudioOutputCallback = @convention(c) (
    UnsafeMutableRawPointer?, UnsafeMutablePointer<Float>?, Int32, UInt64
) -> Int32

/// `od_audio_start` flags.
private let flagCapture: UInt32 = 1 << 0
private let flagVoiceProcessing: UInt32 = 1 << 1
private let flagPlay: UInt32 = 1 << 2
/// Let voice processing duck other apps as much as macOS does by default
/// (otherwise opendive asks for the least ducking).
private let flagDuckOthers: UInt32 = 1 << 3

/// The clock of audio timestamps and of the input tap (`CLOCK_UPTIME_RAW`,
/// the same as host time in ns).
@_cdecl("od_audio_now_ns")
public func od_audio_now_ns() -> UInt64 {
    clock_gettime_nsec_np(CLOCK_UPTIME_RAW)
}

private func nanos(_ ts: UnsafePointer<AudioTimeStamp>) -> UInt64 {
    ts.pointee.mFlags.contains(.hostTimeValid)
        ? AudioConvertHostTimeToNanos(ts.pointee.mHostTime)
        : clock_gettime_nsec_np(CLOCK_UPTIME_RAW)
}

// MARK: - Permission

/// The microphone permission, read without prompting: 0 not determined,
/// 1 restricted, 2 denied, 3 granted.
@_cdecl("od_audio_mic_status")
public func od_audio_mic_status() -> Int32 {
    Int32(AVCaptureDevice.authorizationStatus(for: .audio).rawValue)
}

/// Ask for the microphone and wait for the answer, at most `timeoutMs`.
/// macOS prompts only while the permission is undetermined; otherwise this
/// returns at once. Returns the status as `od_audio_mic_status`. Never call
/// it on the main thread.
@_cdecl("od_audio_request_mic")
public func od_audio_request_mic(_ timeoutMs: Int32) -> Int32 {
    if AVCaptureDevice.authorizationStatus(for: .audio) != .notDetermined {
        return od_audio_mic_status()
    }
    let sem = DispatchSemaphore(value: 0)
    AVCaptureDevice.requestAccess(for: .audio) { _ in sem.signal() }
    _ = sem.wait(timeout: .now() + .milliseconds(Int(max(timeoutMs, 0))))
    return od_audio_mic_status()
}

// MARK: - Default output device

private func defaultOutputDevice() -> AudioObjectID? {
    var dev = AudioObjectID(kAudioObjectUnknown)
    var size = UInt32(MemoryLayout<AudioObjectID>.size)
    var addr = AudioObjectPropertyAddress(
        mSelector: kAudioHardwarePropertyDefaultOutputDevice,
        mScope: kAudioObjectPropertyScopeGlobal,
        mElement: kAudioObjectPropertyElementMain)
    let r = AudioObjectGetPropertyData(AudioObjectID(kAudioObjectSystemObject), &addr, 0, nil, &size, &dev)
    return r == noErr && dev != kAudioObjectUnknown ? dev : nil
}

private func readU32(
    _ obj: AudioObjectID, _ sel: AudioObjectPropertySelector, _ scope: AudioObjectPropertyScope,
    _ element: UInt32 = kAudioObjectPropertyElementMain
) -> UInt32? {
    var addr = AudioObjectPropertyAddress(mSelector: sel, mScope: scope, mElement: element)
    guard AudioObjectHasProperty(obj, &addr) else { return nil }
    var v: UInt32 = 0
    var size = UInt32(MemoryLayout<UInt32>.size)
    return AudioObjectGetPropertyData(obj, &addr, 0, nil, &size, &v) == noErr ? v : nil
}

private func outputChannels(_ dev: AudioObjectID) -> Int {
    var addr = AudioObjectPropertyAddress(
        mSelector: kAudioDevicePropertyStreamConfiguration,
        mScope: kAudioObjectPropertyScopeOutput,
        mElement: kAudioObjectPropertyElementMain)
    var size: UInt32 = 0
    guard AudioObjectGetPropertyDataSize(dev, &addr, 0, nil, &size) == noErr, size > 0 else { return 0 }
    let raw = UnsafeMutableRawPointer.allocate(
        byteCount: Int(size), alignment: MemoryLayout<AudioBufferList>.alignment)
    defer { raw.deallocate() }
    let list = raw.assumingMemoryBound(to: AudioBufferList.self)
    guard AudioObjectGetPropertyData(dev, &addr, 0, nil, &size, list) == noErr else { return 0 }
    return UnsafeMutableAudioBufferListPointer(list).reduce(0) { $0 + Int($1.mNumberChannels) }
}

/// From a sample leaving the IO cycle to it leaving the device: the
/// device's and its first output stream's latency.
private func outputLatencyNs(_ dev: AudioObjectID) -> UInt64 {
    var rate = Float64(0)
    var size = UInt32(MemoryLayout<Float64>.size)
    var addr = AudioObjectPropertyAddress(
        mSelector: kAudioDevicePropertyNominalSampleRate,
        mScope: kAudioObjectPropertyScopeGlobal,
        mElement: kAudioObjectPropertyElementMain)
    guard AudioObjectGetPropertyData(dev, &addr, 0, nil, &size, &rate) == noErr, rate > 0 else { return 0 }
    var frames = UInt64(readU32(dev, kAudioDevicePropertyLatency, kAudioObjectPropertyScopeOutput) ?? 0)
    var streamsAddr = AudioObjectPropertyAddress(
        mSelector: kAudioDevicePropertyStreams,
        mScope: kAudioObjectPropertyScopeOutput,
        mElement: kAudioObjectPropertyElementMain)
    var streamsSize: UInt32 = 0
    if AudioObjectGetPropertyDataSize(dev, &streamsAddr, 0, nil, &streamsSize) == noErr,
        streamsSize >= UInt32(MemoryLayout<AudioStreamID>.size)
    {
        var streams = [AudioStreamID](
            repeating: 0, count: Int(streamsSize) / MemoryLayout<AudioStreamID>.size)
        if AudioObjectGetPropertyData(dev, &streamsAddr, 0, nil, &streamsSize, &streams) == noErr,
            let first = streams.first
        {
            frames += UInt64(readU32(first, kAudioStreamPropertyLatency, kAudioObjectPropertyScopeGlobal) ?? 0)
        }
    }
    return UInt64((Double(frames) / rate * 1e9).rounded())
}

// MARK: - Mute

/// The elements of the default output that carry a mute control: the main
/// element, or failing that each channel's.
private func muteElements(_ dev: AudioObjectID) -> [UInt32] {
    func has(_ el: UInt32) -> Bool {
        var addr = AudioObjectPropertyAddress(
            mSelector: kAudioDevicePropertyMute, mScope: kAudioObjectPropertyScopeOutput, mElement: el)
        return AudioObjectHasProperty(dev, &addr)
    }
    if has(kAudioObjectPropertyElementMain) { return [kAudioObjectPropertyElementMain] }
    let channels = outputChannels(dev)
    guard channels > 0 else { return [] }
    return (1...channels).map { UInt32($0) }.filter(has)
}

/// The default output's mute: 1 muted, 0 not, -1 no output or no mute
/// control.
@_cdecl("od_audio_output_muted")
public func od_audio_output_muted() -> Int32 {
    guard let dev = defaultOutputDevice() else { return -1 }
    let elements = muteElements(dev)
    let values = elements.compactMap { readU32(dev, kAudioDevicePropertyMute, kAudioObjectPropertyScopeOutput, $0) }
    guard !elements.isEmpty, values.count == elements.count else { return -1 }
    return values.allSatisfy { $0 != 0 } ? 1 : 0
}

/// Mute or unmute the default output. Idempotent: an element already in
/// that state is not written. Returns 1 changed, 0 already so, -1 no output
/// or no mute control, -2 the control is read-only, -3 a read or write
/// failed.
@_cdecl("od_audio_set_output_muted")
public func od_audio_set_output_muted(_ muted: Bool) -> Int32 {
    guard let dev = defaultOutputDevice() else { return -1 }
    let elements = muteElements(dev)
    guard !elements.isEmpty else { return -1 }
    var changed = false
    for el in elements {
        guard let current = readU32(dev, kAudioDevicePropertyMute, kAudioObjectPropertyScopeOutput, el) else {
            return -3
        }
        if (current != 0) == muted { continue }
        var addr = AudioObjectPropertyAddress(
            mSelector: kAudioDevicePropertyMute, mScope: kAudioObjectPropertyScopeOutput, mElement: el)
        var settable: DarwinBoolean = false
        guard AudioObjectIsPropertySettable(dev, &addr, &settable) == noErr, settable.boolValue else {
            return -2
        }
        var value: UInt32 = muted ? 1 : 0
        let size = UInt32(MemoryLayout<UInt32>.size)
        guard AudioObjectSetPropertyData(dev, &addr, 0, nil, size, &value) == noErr else { return -3 }
        changed = true
    }
    return changed ? 1 : 0
}

// MARK: - Voice streams

private struct AudioError: Error, CustomStringConvertible {
    let description: String
    init(_ d: String) { description = d }
}

/// What the real-time blocks reach. Holds nothing that owns the engine, so
/// the blocks (owned by the engine's nodes) make no reference cycle.
private final class Callbacks: @unchecked Sendable {
    /// True while capture may reach Rust. Every capture call into Rust
    /// runs under it, so they never overlap.
    let inputGate = OSAllocatedUnfairLock(initialState: true)
    /// The same for render. A gate per side: the two run on threads of
    /// their own, and neither may wait on the other.
    let outputGate = OSAllocatedUnfairLock(initialState: true)
    let inputContext: UnsafeMutableRawPointer?
    let outputContext: UnsafeMutableRawPointer?
    let onInput: ODAudioInputCallback?
    let onOutput: ODAudioOutputCallback?

    init(
        onInput: ODAudioInputCallback?, onOutput: ODAudioOutputCallback?,
        inputContext: UnsafeMutableRawPointer?, outputContext: UnsafeMutableRawPointer?
    ) {
        self.onInput = onInput
        self.onOutput = onOutput
        self.inputContext = inputContext
        self.outputContext = outputContext
    }

    /// Hand a captured buffer to Rust; never waits (stop holding the gate:
    /// the buffer is dropped).
    func capture(_ abl: UnsafePointer<AudioBufferList>, _ frames: UInt32, _ rate: Double, _ at: UInt64) {
        let list = UnsafeMutableAudioBufferListPointer(UnsafeMutablePointer(mutating: abl))
        guard let deliver = onInput, let first = list.first, let data = first.mData else { return }
        // An interleaved buffer holds every channel, frame by frame;
        // deinterleaved, the first buffer is channel 0 alone.
        let stride = max(Int(first.mNumberChannels), 1)
        let n = min(Int(frames), Int(first.mDataByteSize) / (MemoryLayout<Float>.size * stride))
        guard n > 0 else { return }
        let samples = UnsafePointer(data.assumingMemoryBound(to: Float.self))
        let context = inputContext
        _ = inputGate.withLockIfAvailableUnchecked { open in
            if open { deliver(context, samples, Int32(n), Int32(stride), rate, at) }
        }
    }

    /// Have Rust fill `n` mono samples; returns how many came from its
    /// queue. Never waits (stop holding the gate: 0, the caller plays
    /// silence).
    func render(_ out: UnsafeMutablePointer<Float>, _ n: Int, _ at: UInt64) -> Int32 {
        guard let render = onOutput, n > 0 else { return 0 }
        let context = outputContext
        return outputGate.withLockIfAvailableUnchecked { open in
            open ? render(context, out, Int32(n), at) : 0
        } ?? 0
    }

    /// Close both gates, waiting out a call in flight on either side; none
    /// reaches Rust afterwards.
    func close() {
        inputGate.withLock { $0 = false }
        outputGate.withLock { $0 = false }
    }
}

private final class VoiceStream: @unchecked Sendable {
    let engine = AVAudioEngine()
    let callbacks: Callbacks
    let flags: UInt32
    let playbackRate: Double
    /// IO buffer frames to ask for (0: the device's default).
    let ioFrames: UInt32
    /// Serializes build, reconfiguration and stop.
    let control = NSLock()
    var nodes: [AVAudioNode] = []
    var observer: NSObjectProtocol?
    var stopped = false
    var inputRate: Double = 0
    var inputChannels: UInt32 = 0
    var outputRate: Double = 0
    var latencyNs: UInt64 = 0

    init(flags: UInt32, playbackRate: Double, ioFrames: UInt32, callbacks: Callbacks) {
        self.flags = flags
        self.playbackRate = playbackRate
        self.ioFrames = ioFrames
        self.callbacks = callbacks
    }

    var capture: Bool { flags & flagCapture != 0 }
    var voiceProcessing: Bool { capture && flags & flagVoiceProcessing != 0 }
    var play: Bool { flags & flagPlay != 0 }

    /// (Re)build the graph for the current devices. The engine is stopped.
    func build() throws {
        for n in nodes { engine.detach(n) }
        nodes.removeAll()
        let cb = callbacks
        if capture {
            // Only touched when capturing: the input node alone opens the
            // microphone.
            let input = engine.inputNode
            if input.isVoiceProcessingEnabled != voiceProcessing {
                try input.setVoiceProcessingEnabled(voiceProcessing)
            }
            if voiceProcessing && flags & flagDuckOthers == 0 {
                input.voiceProcessingOtherAudioDuckingConfiguration =
                    AVAudioVoiceProcessingOtherAudioDuckingConfiguration(
                        enableAdvancedDucking: false, duckingLevel: .min)
            }
            let format = input.outputFormat(forBus: 0)
            guard format.sampleRate > 0, format.channelCount > 0 else {
                throw AudioError("no microphone is available")
            }
            inputRate = format.sampleRate
            inputChannels = format.channelCount
            let rate = format.sampleRate
            let sink = AVAudioSinkNode { ts, frames, abl -> OSStatus in
                cb.capture(abl, frames, rate, nanos(ts))
                return noErr
            }
            engine.attach(sink)
            engine.connect(input, to: sink, format: nil)
            nodes.append(sink)
        }
        let hardware = engine.outputNode.outputFormat(forBus: 0)
        guard hardware.sampleRate > 0 else { throw AudioError("no audio output is available") }
        outputRate = hardware.sampleRate
        latencyNs = defaultOutputDevice().map(outputLatencyNs) ?? 0
        let channels = AVAudioChannelCount(min(max(Int(hardware.channelCount), 1), 2))
        guard let mix = AVAudioFormat(standardFormatWithSampleRate: hardware.sampleRate, channels: channels) else {
            throw AudioError("no output format at \(hardware.sampleRate) Hz")
        }
        engine.connect(engine.mainMixerNode, to: engine.outputNode, format: mix)
        if play {
            guard
                let format = AVAudioFormat(
                    commonFormat: .pcmFormatFloat32, sampleRate: playbackRate, channels: 1, interleaved: false)
            else { throw AudioError("no playback format at \(playbackRate) Hz") }
            let latency = latencyNs
            let source = AVAudioSourceNode(format: format) { isSilence, ts, frames, abl -> OSStatus in
                let list = UnsafeMutableAudioBufferListPointer(abl)
                var filled: Int32 = 0
                if let first = list.first, let data = first.mData {
                    let out = data.assumingMemoryBound(to: Float.self)
                    let n = min(Int(frames), Int(first.mDataByteSize) / MemoryLayout<Float>.size)
                    filled = cb.render(out, n, nanos(ts) &+ latency)
                    if filled <= 0 { out.update(repeating: 0, count: n) }
                }
                for b in list.dropFirst() {
                    if let d = b.mData { memset(d, 0, Int(b.mDataByteSize)) }
                }
                if filled <= 0 { isSilence.pointee = true }
                return noErr
            }
            engine.attach(source)
            engine.connect(source, to: engine.mainMixerNode, format: format)
            nodes.append(source)
        }
        if ioFrames > 0 {
            // A request: the unit may round it or keep its own (voice
            // processing refuses 256, takes 128).
            var units = [engine.outputNode.audioUnit]
            if capture && !voiceProcessing { units.append(engine.inputNode.audioUnit) }
            for case let unit? in units {
                var frames = ioFrames
                _ = AudioUnitSetProperty(
                    unit, kAudioDevicePropertyBufferFrameSize, kAudioUnitScope_Global, 0, &frames,
                    UInt32(MemoryLayout<UInt32>.size))
            }
        }
        engine.prepare()
    }

    func start() throws {
        control.lock()
        defer { control.unlock() }
        try build()
        try engine.start()
        // A device change (headphones, a default-device switch) stops the
        // engine: rebuild for the new hardware and carry on. On a queue of
        // its own, so a notification posted while `control` is held (by
        // the thread holding it) cannot deadlock.
        observer = NotificationCenter.default.addObserver(
            forName: .AVAudioEngineConfigurationChange, object: engine, queue: nil
        ) { [weak self] _ in
            guard let stream = self else { return }
            audioReconfigureQueue.async { stream.reconfigure() }
        }
    }

    func reconfigure() {
        control.lock()
        defer { control.unlock() }
        guard !stopped else { return }
        engine.stop()
        // On failure the stream stays silent until the next change (the
        // devices may be mid-switch); stopping it still works.
        try? build()
        try? engine.start()
    }

    func stop() {
        control.lock()
        defer { control.unlock() }
        stopped = true
        // Waits out a callback in flight; none reaches Rust afterwards.
        callbacks.close()
        if let observer { NotificationCenter.default.removeObserver(observer) }
        observer = nil
        engine.stop()
        for n in nodes { engine.detach(n) }
        nodes.removeAll()
        if voiceProcessing {
            // Release the voice-processing unit now, so other apps stop
            // being ducked.
            try? engine.inputNode.setVoiceProcessingEnabled(false)
        }
    }
}

private let audioStreams = Locked<(next: Int64, live: [Int64: VoiceStream])>((1, [:]))
private let audioReconfigureQueue = DispatchQueue(label: "opendive.audio-reconfigure")

/// Start a voice stream (flags: 1 capture the microphone, 2 voice
/// processing, 4 play, 8 let voice processing duck other audio as much as
/// macOS likes), asking for an IO buffer of `ioFrames` (0: the device's
/// default). Capture refuses unless the microphone is already granted:
/// this never prompts. `info` receives input rate, input channels, output
/// rate, output latency in ns, and 1 if voice processing is on. Returns a
/// stream id > 0, or 0 with a JSON error in `err`.
@_cdecl("od_audio_start")
public func od_audio_start(
    _ flags: UInt32, _ playbackRate: Double, _ ioFrames: UInt32, _ onInput: ODAudioInputCallback?,
    _ onOutput: ODAudioOutputCallback?, _ inputContext: UnsafeMutableRawPointer?,
    _ outputContext: UnsafeMutableRawPointer?,
    _ info: UnsafeMutablePointer<Double>?, _ err: UnsafeMutablePointer<UnsafeMutablePointer<UInt8>?>?,
    _ errLen: UnsafeMutablePointer<Int>?
) -> Int64 {
    func fail(_ code: String, _ m: String) -> Int64 {
        err?.pointee = odError(code, m, errLen)
        return 0
    }
    if flags & flagCapture != 0 {
        switch AVCaptureDevice.authorizationStatus(for: .audio) {
        case .authorized: break
        case .notDetermined:
            return fail("permission", "Microphone: not granted yet (run `opendive voice` to be asked)")
        default:
            return fail("permission", "Microphone: denied in System Settings › Privacy & Security › Microphone")
        }
    }
    if flags & flagPlay != 0 && !(8_000...192_000).contains(playbackRate) {
        return fail("backend", "unsupported playback rate \(playbackRate) Hz")
    }
    let stream = VoiceStream(
        flags: flags, playbackRate: playbackRate, ioFrames: min(ioFrames, 4096),
        callbacks: Callbacks(
            onInput: onInput, onOutput: onOutput, inputContext: inputContext, outputContext: outputContext))
    do {
        try stream.start()
    } catch {
        stream.stop()
        return fail("backend", "the audio engine did not start: \(error)")
    }
    if let info {
        info[0] = stream.inputRate
        info[1] = Double(stream.inputChannels)
        info[2] = stream.outputRate
        info[3] = Double(stream.latencyNs)
        info[4] = stream.voiceProcessing && stream.engine.inputNode.isVoiceProcessingEnabled ? 1 : 0
    }
    return audioStreams.with { s in
        let id = s.next
        s.next += 1
        s.live[id] = stream
        return id
    }
}

/// Stop a stream. When this returns no callback is running and none will
/// start: the caller may free the callback contexts.
@_cdecl("od_audio_stop")
public func od_audio_stop(_ id: Int64) {
    guard let s = audioStreams.with({ $0.live.removeValue(forKey: id) }) else { return }
    s.stop()
}

/// Test hook: drive a stream's real-time paths with no device, as its IO
/// threads would. Capture sends 4 interleaved stereo frames (channel 0: 1,
/// 2, 3, 4) stamped 2 while its gate is held (as by a capture call in
/// flight, or by stop), 3 once it is free and 4 once the gates are closed;
/// render asks for 4 samples, stamped 1 while the capture gate is held and
/// 5 once the gates are closed. Rust records which calls reached it.
/// Returns bits: 1 if render filled samples while the capture gate was
/// held; 2 once capture has returned with its gate held (it did not
/// wait); 8 if render filled nothing once the gates were closed.
@_cdecl("od_test_audio_gates")
public func od_test_audio_gates(
    _ onInput: ODAudioInputCallback?, _ onOutput: ODAudioOutputCallback?,
    _ inputContext: UnsafeMutableRawPointer?, _ outputContext: UnsafeMutableRawPointer?
) -> UInt32 {
    let cb = Callbacks(
        onInput: onInput, onOutput: onOutput, inputContext: inputContext, outputContext: outputContext)
    var interleaved: [Float] = [1, -1, 2, -2, 3, -3, 4, -4]
    var out = [Float](repeating: 0, count: 4)
    var bits: UInt32 = 0
    interleaved.withUnsafeMutableBytes { raw in
        var abl = AudioBufferList(
            mNumberBuffers: 1,
            mBuffers: AudioBuffer(mNumberChannels: 2, mDataByteSize: UInt32(raw.count), mData: raw.baseAddress))
        out.withUnsafeMutableBufferPointer { o in
            guard let o = o.baseAddress else { return }
            // A capture call in flight (or stop) holds the capture gate.
            cb.inputGate.withLockUnchecked { _ in
                if cb.render(o, 4, 1) > 0 { bits |= 1 }
                cb.capture(&abl, 4, 48_000, 2)
                bits |= 2
            }
            cb.capture(&abl, 4, 48_000, 3)
            cb.close()
            cb.capture(&abl, 4, 48_000, 4)
            if cb.render(o, 4, 5) == 0 { bits |= 8 }
        }
    }
    return bits
}
