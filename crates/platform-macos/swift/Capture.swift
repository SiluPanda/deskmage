// ScreenCaptureKit capture.
//
// * A stream of small luma frames for change detection: the GPU produces
//   420v (bi-planar Y'CbCr) at the analysis size and the Y plane goes to
//   Rust as is, with ScreenCaptureKit's dirty rects as hints. Frames that
//   ScreenCaptureKit reports as idle reach Rust as "unchanged" (no pixels).
// * Screenshots of a region in BGRA at full resolution. Rust masks secure
//   fields before any pixel can leave the capture layer.
//
// Both can be confined to one window (only its pixels are ever composited
// into the output) and always exclude the apps they are told to exclude,
// at the compositor.

import CoreMedia
import CoreVideo
import Foundation
import ScreenCaptureKit

/// Frame callback: `(ctx, luma, width, height, stride, rects, rectCount,
/// timeNs, kind)`. `kind` 0: a new frame (`luma` valid until return;
/// `rects` holds `rectCount` x,y,w,h quads in frame pixels, or
/// `rectCount` -1 when unknown); 1: unchanged since the last frame
/// (`luma` nil); 2: the stream stopped on its own (display gone, permission
/// revoked).
public typealias FrameCallback = @convention(c) (
    UnsafeMutableRawPointer?, UnsafePointer<UInt8>?, Int32, Int32, Int,
    UnsafePointer<Int32>?, Int32, UInt64, Int32
) -> Void

private func uptimeNs() -> UInt64 { clock_gettime_nsec_np(CLOCK_UPTIME_RAW) }

private struct Failure: Error {
    let message: String
    init(_ message: String) { self.message = message }
}

/// `SCShareableContent`, synchronously (callers are on a blocking thread).
private func shareableContent() -> Result<SCShareableContent, Failure> {
    // ScreenCaptureKit needs this process's window-server connection.
    _ = CGMainDisplayID()
    let sem = DispatchSemaphore(value: 0)
    let result = Locked<Result<SCShareableContent, Failure>>(.failure(Failure("timeout")))
    SCShareableContent.getExcludingDesktopWindows(false, onScreenWindowsOnly: true) { content, error in
        result.with {
            if let content {
                $0 = .success(content)
            } else {
                $0 = .failure(Failure(error?.localizedDescription ?? "no shareable content"))
            }
        }
        sem.signal()
    }
    if sem.wait(timeout: .now() + 5) == .timedOut { return .failure(Failure("timed out listing shareable content")) }
    return result.with { $0 }
}

private func errorCode(_ message: String) -> String {
    let m = message.lowercased()
    return m.contains("declined") || m.contains("permission") || m.contains("not authorized")
        || m.contains("tcc") ? "permission" : "backend"
}

/// The content filter: one window alone, or a display without the
/// excluded apps.
private func contentFilter(
    _ content: SCShareableContent, displayId: UInt32, windowId: UInt32, exclude: Set<String>
) -> Result<(SCContentFilter, SCDisplay), Failure> {
    let display: SCDisplay?
    if windowId != 0 {
        guard let win = content.windows.first(where: { $0.windowID == windowId }) else {
            return .failure(Failure("window \(windowId) is not on screen"))
        }
        let center = CGPoint(x: win.frame.midX, y: win.frame.midY)
        display = content.displays.first(where: { $0.frame.contains(center) }) ?? content.displays.first
        guard let display else { return .failure(Failure("no display")) }
        return .success((SCContentFilter(display: display, including: [win]), display))
    }
    if displayId != 0 {
        display = content.displays.first(where: { $0.displayID == displayId })
    } else {
        display = content.displays.first(where: { $0.displayID == CGMainDisplayID() }) ?? content.displays.first
    }
    guard let display else { return .failure(Failure("display \(displayId) not found")) }
    let me = getpid()
    let excluded = content.applications.filter {
        exclude.contains($0.bundleIdentifier) || $0.processID == me
    }
    return .success((SCContentFilter(display: display, excludingApplications: excluded, exceptingWindows: []), display))
}

private func excludeSet(_ csv: UnsafePointer<CChar>?) -> Set<String> {
    Set(odString(csv).split(separator: ",").map { String($0) }.filter { !$0.isEmpty })
}

// MARK: - Streaming

/// Marks a capture output's queue, so a stop can tell it is running there.
private let outputQueueKey = DispatchSpecificKey<ObjectIdentifier>()

private final class FrameOutput: NSObject, SCStreamOutput, SCStreamDelegate, @unchecked Sendable {
    // Written once before the stream starts, then read on `queue` only.
    let callback: FrameCallback
    let ctx: UInt
    let queue = DispatchQueue(label: "dev.opendive.capture", qos: .userInteractive)
    /// Guards `stopped`, which stop sets and every callback checks first,
    /// so that no callback starts once stop has returned. Recursive: a
    /// callback that stops its own stream already holds it.
    private let lock = NSRecursiveLock()
    private var stopped = false
    private var rects: [Int32] = []

    init(callback: FrameCallback, ctx: UInt) {
        self.callback = callback
        self.ctx = ctx
        super.init()
        queue.setSpecific(key: outputQueueKey, value: ObjectIdentifier(self))
    }

    /// Is this the output's own queue (a callback stopping its stream)?
    var onOwnQueue: Bool { DispatchQueue.getSpecific(key: outputQueueKey) == ObjectIdentifier(self) }

    func stop() {
        lock.lock()
        stopped = true
        lock.unlock()
    }

    private func deliver(_ body: () -> Void) {
        // Holding the lock while calling out: stop() waits for an in-flight
        // callback to finish, and none starts after it.
        lock.lock()
        defer { lock.unlock() }
        if !stopped { body() }
    }

    func stream(_ stream: SCStream, didOutputSampleBuffer sb: CMSampleBuffer, of type: SCStreamOutputType) {
        guard type == .screen,
            let attachments = CMSampleBufferGetSampleAttachmentsArray(sb, createIfNecessary: false)
                as? [[SCStreamFrameInfo: Any]],
            let info = attachments.first,
            let raw = info[.status] as? Int,
            let status = SCFrameStatus(rawValue: raw)
        else { return }
        let ctx = UnsafeMutableRawPointer(bitPattern: self.ctx)
        let now = uptimeNs()
        switch status {
        case .complete:
            guard let pb = CMSampleBufferGetImageBuffer(sb) else { return }
            CVPixelBufferLockBaseAddress(pb, .readOnly)
            defer { CVPixelBufferUnlockBaseAddress(pb, .readOnly) }
            guard CVPixelBufferGetPlaneCount(pb) >= 1,
                let base = CVPixelBufferGetBaseAddressOfPlane(pb, 0)
            else { return }
            let w = CVPixelBufferGetWidthOfPlane(pb, 0)
            let h = CVPixelBufferGetHeightOfPlane(pb, 0)
            let stride = CVPixelBufferGetBytesPerRowOfPlane(pb, 0)
            var count: Int32 = -1
            rects.removeAll(keepingCapacity: true)
            if let dirty = info[.dirtyRects] as? [NSDictionary] {
                count = 0
                // Dirty rects are in the output's pixel space.
                for d in dirty {
                    guard let r = CGRect(dictionaryRepresentation: d as CFDictionary) else { continue }
                    let x0 = max(0, Int(r.minX.rounded(.down))), y0 = max(0, Int(r.minY.rounded(.down)))
                    let x1 = min(w, Int(r.maxX.rounded(.up))), y1 = min(h, Int(r.maxY.rounded(.up)))
                    guard x1 > x0, y1 > y0 else { continue }
                    rects += [Int32(x0), Int32(y0), Int32(x1 - x0), Int32(y1 - y0)]
                    count += 1
                }
            }
            let luma = base.assumingMemoryBound(to: UInt8.self)
            rects.withUnsafeBufferPointer { rp in
                deliver { callback(ctx, luma, Int32(w), Int32(h), stride, rp.baseAddress, count, now, 0) }
            }
        case .idle:
            deliver { callback(ctx, nil, 0, 0, 0, nil, 0, now, 1) }
        default:
            break
        }
    }

    func stream(_ stream: SCStream, didStopWithError error: Error) {
        queue.async { [self] in
            deliver { callback(UnsafeMutableRawPointer(bitPattern: ctx), nil, 0, 0, 0, nil, 0, uptimeNs(), 2) }
        }
    }
}

private final class StreamEntry: @unchecked Sendable {
    let stream: SCStream
    let output: FrameOutput
    init(stream: SCStream, output: FrameOutput) {
        self.stream = stream
        self.output = output
    }
}

private let streams = Locked<(next: Int64, live: [Int64: StreamEntry])>((1, [:]))

/// A stream start's outcome, settled once by whichever comes first: the
/// start's completion, or the caller giving up on it. A stream that
/// starts after the caller gave up has no owner, so its completion stops
/// it.
private final class StartRace: @unchecked Sendable {
    private let lock = NSLock()
    private var completed = false
    private var abandoned = false
    private var failure: String?

    /// The completion: true if the caller gave up first, and a stream that
    /// started must be stopped here.
    func complete(_ error: String?) -> Bool {
        lock.lock()
        defer { lock.unlock() }
        if abandoned { return true }
        completed = true
        failure = error
        return false
    }

    /// The caller gives up: true if the completion has not come (it will
    /// clean up), false if it came meanwhile (its outcome stands).
    func abandon() -> Bool {
        lock.lock()
        defer { lock.unlock() }
        if completed { return false }
        abandoned = true
        return true
    }

    var error: String? {
        lock.lock()
        defer { lock.unlock() }
        return failure
    }
}

/// Test hook: the start race both ways round. Returns bits: 1 a completion
/// after the caller gave up is told to stop its stream; 2 a caller giving
/// up after the completion keeps its outcome; 4 that outcome's error is
/// kept; 8 a completion before any giving up is not told to stop.
@_cdecl("od_test_capture_start_race")
public func od_test_capture_start_race() -> Int32 {
    var bits: Int32 = 0
    let late = StartRace()
    if late.abandon() && late.complete(nil) { bits |= 1 }
    let early = StartRace()
    if !early.complete("refused") { bits |= 8 }
    if !early.abandon() { bits |= 2 }
    if early.error == "refused" { bits |= 4 }
    return bits
}

/// Start a luma stream. `windowId` 0: the display (`displayId` 0: main)
/// minus the excluded bundle ids (comma-separated) and this process;
/// otherwise that window alone, cropped to its frame. `info` receives the
/// global-point region the frames cover (x, y, w, h). Returns a stream id > 0, or 0 with a
/// JSON error in `err`.
@_cdecl("od_capture_start")
public func od_capture_start(
    _ displayId: UInt32, _ windowId: UInt32, _ analysisWidth: Int32, _ maxFps: Int32,
    _ exclude: UnsafePointer<CChar>?, _ callback: FrameCallback, _ ctx: UnsafeMutableRawPointer?,
    _ info: UnsafeMutablePointer<Double>?, _ err: UnsafeMutablePointer<UnsafeMutablePointer<UInt8>?>?,
    _ errLen: UnsafeMutablePointer<Int>?
) -> Int64 {
    func fail(_ m: String) -> Int64 {
        err?.pointee = odError(errorCode(m), m, errLen)
        return 0
    }
    let content: SCShareableContent
    switch shareableContent() {
    case .success(let c): content = c
    case .failure(let e): return fail(e.message)
    }
    let filter: SCContentFilter, display: SCDisplay
    switch contentFilter(content, displayId: displayId, windowId: windowId, exclude: excludeSet(exclude)) {
    case .success(let f): (filter, display) = f
    case .failure(let e): return fail(e.message)
    }
    let cfg = SCStreamConfiguration()
    // The region the frames cover: the display, or (window capture) the
    // window's frame at stream start, so the whole analysis width goes to
    // that window. The engine restarts the stream when the window moves.
    var region = display.frame
    if windowId != 0, let win = content.windows.first(where: { $0.windowID == windowId }) {
        let clipped = win.frame.intersection(display.frame)
        if !clipped.isNull, clipped.width >= 1, clipped.height >= 1 {
            region = clipped
            cfg.sourceRect = clipped.offsetBy(dx: -display.frame.minX, dy: -display.frame.minY)
        }
    }
    let long = max(region.width, region.height)
    let scale = Double(max(analysisWidth, 16)) / long
    cfg.width = max(16, Int((region.width * scale).rounded()) & ~1)
    cfg.height = max(16, Int((region.height * scale).rounded()) & ~1)
    cfg.pixelFormat = kCVPixelFormatType_420YpCbCr8BiPlanarFullRange
    cfg.minimumFrameInterval = CMTime(value: 1, timescale: CMTimeScale(max(1, min(maxFps, 120))))
    cfg.queueDepth = 4
    cfg.showsCursor = false
    cfg.capturesAudio = false

    let output = FrameOutput(callback: callback, ctx: UInt(bitPattern: ctx))
    let stream = SCStream(filter: filter, configuration: cfg, delegate: output)
    do {
        try stream.addStreamOutput(output, type: .screen, sampleHandlerQueue: output.queue)
    } catch {
        return fail("could not add the stream output: \(error.localizedDescription)")
    }
    let entry = StreamEntry(stream: stream, output: output)
    let sem = DispatchSemaphore(value: 0)
    let race = StartRace()
    stream.startCapture { error in
        if race.complete(error?.localizedDescription), error == nil {
            // Started after the caller gave up: nobody owns it.
            entry.stream.stopCapture { _ in }
            try? entry.stream.removeStreamOutput(entry.output, type: .screen)
        }
        sem.signal()
    }
    if sem.wait(timeout: .now() + 5) == .timedOut, race.abandon() {
        output.stop()
        return fail("timed out starting the capture stream")
    }
    if let m = race.error {
        output.stop()
        return fail(m)
    }
    if let info {
        info[0] = region.minX
        info[1] = region.minY
        info[2] = region.width
        info[3] = region.height
    }
    return streams.with { s in
        let id = s.next
        s.next += 1
        s.live[id] = entry
        return id
    }
}

/// Stop a stream. When this returns no callback is running and none will
/// start: the caller may give the callback context up. Called from a
/// callback of the stream itself, no other callback starts, that one
/// finishes (the caller keeps the context alive until it has returned),
/// and the stream winds down off its queue.
@_cdecl("od_capture_stop")
public func od_capture_stop(_ id: Int64) {
    guard let entry = streams.with({ $0.live.removeValue(forKey: id) }) else { return }
    // Waits for an in-flight callback on another thread; none starts
    // afterwards.
    entry.output.stop()
    let windDown: @Sendable () -> Void = {
        let sem = DispatchSemaphore(value: 0)
        entry.stream.stopCapture { _ in sem.signal() }
        _ = sem.wait(timeout: .now() + 2)
        try? entry.stream.removeStreamOutput(entry.output, type: .screen)
    }
    if entry.output.onOwnQueue {
        // The callback that asked still occupies the queue.
        DispatchQueue.global(qos: .userInitiated).async(execute: windDown)
    } else {
        windDown()
    }
}

// MARK: - Screenshots

/// Capture a region (global points) as BGRA at the display's pixel density
/// (`scale` > 0 overrides). `windowId` 0: everything but the excluded
/// apps and this process; otherwise that window alone. Returns a malloc'd
/// buffer (`od_free`) with its geometry in `geom` (width, height, stride),
/// or nil with a JSON error in `err`.
@_cdecl("od_capture_screenshot")
public func od_capture_screenshot(
    _ displayId: UInt32, _ windowId: UInt32, _ x: Double, _ y: Double, _ w: Double, _ h: Double,
    _ scale: Double, _ exclude: UnsafePointer<CChar>?, _ geom: UnsafeMutablePointer<Int>?,
    _ covered: UnsafeMutablePointer<Double>?,
    _ err: UnsafeMutablePointer<UnsafeMutablePointer<UInt8>?>?, _ errLen: UnsafeMutablePointer<Int>?
) -> UnsafeMutablePointer<UInt8>? {
    func fail(_ m: String) -> UnsafeMutablePointer<UInt8>? {
        err?.pointee = odError(errorCode(m), m, errLen)
        return nil
    }
    let content: SCShareableContent
    switch shareableContent() {
    case .success(let c): content = c
    case .failure(let e): return fail(e.message)
    }
    // The display holding the region's center, unless one was named.
    var dispId = displayId
    if dispId == 0 && windowId == 0 {
        let c = CGPoint(x: x + w / 2, y: y + h / 2)
        dispId = content.displays.first(where: { $0.frame.contains(c) })?.displayID ?? 0
    }
    let filter: SCContentFilter, display: SCDisplay
    switch contentFilter(content, displayId: dispId, windowId: windowId, exclude: excludeSet(exclude)) {
    case .success(let f): (filter, display) = f
    case .failure(let e): return fail(e.message)
    }
    let local = CGRect(x: x - display.frame.minX, y: y - display.frame.minY, width: w, height: h)
        .intersection(CGRect(origin: .zero, size: display.frame.size))
    guard !local.isNull, local.width >= 1, local.height >= 1 else {
        return fail("the region is outside the display")
    }
    let s = scale > 0 ? scale : Double(filter.pointPixelScale)
    let cfg = SCStreamConfiguration()
    cfg.sourceRect = local
    cfg.width = max(1, Int((local.width * s).rounded()))
    cfg.height = max(1, Int((local.height * s).rounded()))
    cfg.pixelFormat = kCVPixelFormatType_32BGRA
    cfg.showsCursor = false
    cfg.captureResolution = .best

    let sem = DispatchSemaphore(value: 0)
    let result = Locked<(Unchecked<CMSampleBuffer>?, String?)>((nil, nil))
    SCScreenshotManager.captureSampleBuffer(contentFilter: filter, configuration: cfg) { sb, error in
        result.with { $0 = (sb.map { Unchecked($0) }, error?.localizedDescription) }
        sem.signal()
    }
    if sem.wait(timeout: .now() + 5) == .timedOut { return fail("timed out capturing the screen") }
    let (box, message) = result.with { $0 }
    guard let sb = box?.value, let pb = CMSampleBufferGetImageBuffer(sb) else {
        return fail(message ?? "the capture returned no image")
    }
    CVPixelBufferLockBaseAddress(pb, .readOnly)
    defer { CVPixelBufferUnlockBaseAddress(pb, .readOnly) }
    guard let base = CVPixelBufferGetBaseAddress(pb) else { return fail("no pixels") }
    let width = CVPixelBufferGetWidth(pb), height = CVPixelBufferGetHeight(pb)
    let stride = CVPixelBufferGetBytesPerRow(pb)
    guard let out = malloc(stride * height)?.assumingMemoryBound(to: UInt8.self) else {
        return fail("out of memory")
    }
    memcpy(out, base, stride * height)
    geom?[0] = width
    geom?[1] = height
    geom?[2] = stride
    // The region actually captured (clipped to the display), global points.
    covered?[0] = display.frame.minX + local.minX
    covered?[1] = display.frame.minY + local.minY
    covered?[2] = local.width
    covered?[3] = local.height
    return out
}

/// The region a screenshot of (x, y, w, h) actually covers once clipped to
/// its display, in global points; false if it misses every display.
@_cdecl("od_capture_clip_region")
public func od_capture_clip_region(_ r: UnsafeMutablePointer<Double>?, _ windowId: UInt32) -> Bool {
    guard let r else { return false }
    let want = CGRect(x: r[0], y: r[1], width: r[2], height: r[3])
    var ids = [CGDirectDisplayID](repeating: 0, count: 16)
    var n: UInt32 = 0
    guard CGGetActiveDisplayList(16, &ids, &n) == .success else { return false }
    let bounds = ids.prefix(Int(n)).map { CGDisplayBounds($0) }
    // The display a capture of the window uses (the one holding its
    // center), or else the one holding the region's center.
    var at = CGPoint(x: want.midX, y: want.midY)
    if windowId != 0 {
        guard let frame = windowFrame(windowId) else { return false }
        at = CGPoint(x: frame.midX, y: frame.midY)
    }
    guard let b = bounds.first(where: { $0.contains(at) }) else { return false }
    let clipped = want.intersection(b)
    guard !clipped.isNull, clipped.width >= 1, clipped.height >= 1 else { return false }
    r[0] = clipped.minX
    r[1] = clipped.minY
    r[2] = clipped.width
    r[3] = clipped.height
    return true
}

/// A window's frame in global points, from the window server.
private func windowFrame(_ id: UInt32) -> CGRect? {
    guard let info = (CGWindowListCopyWindowInfo(.optionIncludingWindow, CGWindowID(id))
            as? [[String: AnyObject]])?.first,
        let b = info[kCGWindowBounds as String] as? NSDictionary
    else { return nil }
    return CGRect(dictionaryRepresentation: b as CFDictionary)
}
