// deskmage Swift bridge — speech.
//
// Hold-to-talk for the command bar: while the shortcut is held, what the
// microphone hears becomes text, on this Mac. The recognizer is Apple's,
// told to keep the audio on the device (`requiresOnDeviceRecognition`). A
// Mac that cannot do that for the user's language gets no hold-to-talk;
// the audio never goes to a server instead.

import AVFoundation
import AppKit
import Foundation
import Speech

// MARK: - The words so far

/// The words of one hold-to-talk. After a pause the recognizer may start
/// its text over; what it had by then is kept here.
struct HeardWords {
    private var before: [String] = []
    private var now = ""
    private var closed = false

    /// The recognizer's text as it now stands. `ended`: it took a pause for
    /// the end, so words that do not go on from these are new ones.
    mutating func take(_ text: String, ended: Bool) {
        let text = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty else { return }
        let split = { (s: String) in s.lowercased().split(separator: " ") }
        let old = split(now), new = split(text), all = split(before.joined(separator: " "))
        let goesOn = new.first == old.first && new.count >= old.count
        let fresh = new.count == 1 && old.count >= 3
        if !all.isEmpty && new.starts(with: all) {
            before = []  // everything again, as the last result may be
        } else if !old.isEmpty && !goesOn && (closed || fresh) {
            before.append(now)
        }
        now = text
        closed = ended
    }

    var text: String { (before + [now]).filter { !$0.isEmpty }.joined(separator: " ") }
}

// MARK: - Listening

@MainActor final class Hearing {
    /// A new one for each run. An engine stays with the microphone that it
    /// first met, and ends the process if another (AirPods, say) with
    /// another format has taken its place.
    private var engine = AVAudioEngine()
    private var recognizer: SFSpeechRecognizer?
    private var request: SFSpeechAudioBufferRecognitionRequest?
    private var task: SFSpeechRecognitionTask?
    private var report: ((_ text: String, _ done: Bool) -> Void)?
    private var words = HeardWords()
    /// The user let go: the next end is the end.
    private var released = false
    /// The recognizer has nothing more to say.
    private var over = false
    /// Counts the runs, so that nothing of an earlier one is taken for this
    /// one's.
    private var run = 0

    /// The last words may take the recognizer a moment. After this long,
    /// what there is counts.
    private static let patience: TimeInterval = 1.5

    var isOn: Bool { request != nil }

    /// Listen until `finish`. `report` gets the words as they come, and once
    /// more, as done, when they are final. Returns what stands in the way,
    /// in words for the user; nil if it listens.
    func start(_ report: @escaping (_ text: String, _ done: Bool) -> Void) -> String? {
        cancel()
        if let missing = Self.missing() { return missing }
        guard let recognizer = Self.recognizer() else {
            return "This Mac has no speech recognition for your language."
        }
        guard recognizer.supportsOnDeviceRecognition else {
            return "Turn on Dictation in System Settings › Keyboard to speak to Deskmage."
        }
        engine = AVAudioEngine()
        let input = engine.inputNode
        let format = input.outputFormat(forBus: 0)
        guard format.sampleRate > 0, format.channelCount > 0 else { return "There is no microphone." }
        let request = SFSpeechAudioBufferRecognitionRequest()
        request.requiresOnDeviceRecognition = true
        request.shouldReportPartialResults = true
        request.addsPunctuation = false
        // App names are not everyday words.
        request.contextualStrings =
            ["Deskmage"]
            + NSWorkspace.shared.runningApplications.filter { $0.activationPolicy == .regular }
            .compactMap(\.localizedName).prefix(60)
        let this = run
        (self.recognizer, self.request, self.report) = (recognizer, request, report)
        (words, released, over) = (HeardWords(), false, false)
        task = Self.recognize(recognizer, request) { [weak self] text, ended, done in
            guard let self, self.run == this else { return }
            if let text { self.words.take(text, ended: ended) }
            self.over = done
            if done && self.released { self.end() } else { self.report?(self.words.text, false) }
        }
        Self.tap(input, format, request)
        engine.prepare()
        do { try engine.start() } catch {
            cancel()
            return "The microphone did not start: \(error.localizedDescription)"
        }
        return nil
    }

    /// The user let go: work out the last words, then report them as done.
    func finish() {
        guard let request, !released else { return }
        released = true
        silence()
        request.endAudio()
        if over { return end() }
        let this = run
        DispatchQueue.main.asyncAfter(deadline: .now() + Self.patience) { [weak self] in
            MainActor.assumeIsolated {
                if let self, self.run == this { self.end() }
            }
        }
    }

    /// Stop at once; nothing more is reported.
    func cancel() {
        run += 1
        silence()
        task?.cancel()
        (task, request, recognizer, report) = (nil, nil, nil, nil)
    }

    private func end() {
        let (text, report) = (words.text, report)
        cancel()
        report?(text, true)
    }

    /// The microphone is on only while the shortcut is held.
    private func silence() {
        guard engine.isRunning || request != nil else { return }
        engine.inputNode.removeTap(onBus: 0)
        engine.stop()
    }

    /// The recognizer for the user's language. If the Mac cannot do that one
    /// by itself, but the same language as others speak it, that: American
    /// English understands British. (Not so in Chinese.)
    static func recognizer() -> SFSpeechRecognizer? {
        let own = SFSpeechRecognizer()
        let language = (own?.locale ?? Locale.current).language.languageCode
        guard own?.supportsOnDeviceRecognition != true, language != .chinese else { return own }
        let others = SFSpeechRecognizer.supportedLocales().filter { $0.language.languageCode == language }
        for locale in others.sorted(by: { $0.identifier > $1.identifier }) {
            if let near = SFSpeechRecognizer(locale: locale), near.supportsOnDeviceRecognition { return near }
        }
        return own
    }

    /// Asks for what macOS has not been asked for yet. Without its reasons in
    /// the Info.plist, asking would end the process: only the app has them.
    private static func missing() -> String? {
        let reasons = ["NSSpeechRecognitionUsageDescription", "NSMicrophoneUsageDescription"]
        guard reasons.allSatisfy({ Bundle.main.object(forInfoDictionaryKey: $0) != nil }) else {
            return "To speak, open Deskmage as an app, not from a terminal."
        }
        let again = "Allow it, then hold the shortcut again."
        let pane = "Allow Deskmage in System Settings › Privacy & Security › "
        switch SFSpeechRecognizer.authorizationStatus() {
        case .authorized: break
        case .notDetermined:
            askForSpeech()
            return again
        default: return pane + "Speech Recognition."
        }
        switch AVCaptureDevice.authorizationStatus(for: .audio) {
        case .authorized: break
        case .notDetermined:
            askForMicrophone()
            return again
        default: return pane + "Microphone."
        }
        return nil
    }

    // Their closures run on threads of the system's choosing, so they are
    // made outside the main actor.

    private nonisolated static func askForSpeech() {
        SFSpeechRecognizer.requestAuthorization { status in
            if status == .authorized { askForMicrophone() }
        }
    }

    private nonisolated static func askForMicrophone() {
        AVCaptureDevice.requestAccess(for: .audio) { _ in }
    }

    private nonisolated static func tap(
        _ input: AVAudioInputNode, _ format: AVAudioFormat, _ request: SFSpeechAudioBufferRecognitionRequest
    ) {
        // `append` is made to be called from the tap's thread.
        let request = Unchecked(request)
        input.installTap(onBus: 0, bufferSize: 1024, format: format) { buffer, _ in
            request.value.append(buffer)
        }
    }

    private nonisolated static func recognize(
        _ recognizer: SFSpeechRecognizer, _ request: SFSpeechAudioBufferRecognitionRequest,
        _ heard: @escaping @MainActor @Sendable (_ text: String?, _ ended: Bool, _ done: Bool) -> Void
    ) -> SFSpeechRecognitionTask {
        recognizer.recognitionTask(with: request) { result, error in
            let text = result?.bestTranscription.formattedString
            let ended = result?.speechRecognitionMetadata != nil
            let done = error != nil || result?.isFinal == true
            DispatchQueue.main.async {
                MainActor.assumeIsolated { heard(text, ended, done) }
            }
        }
    }
}

// MARK: - C entry points

/// Whether macOS lets deskmage recognize speech, read without prompting:
/// 0 not determined, 1 denied, 2 restricted, 3 granted.
@_cdecl("od_speech_status")
public func od_speech_status() -> Int32 {
    Int32(clamping: SFSpeechRecognizer.authorizationStatus().rawValue)
}

/// Test support: the words that a run of results adds up to. One result per
/// line; a line that starts with "|" ended an utterance.
@_cdecl("od_speech_test_words")
public func od_speech_test_words(_ lines: UnsafePointer<CChar>?, _ len: UnsafeMutablePointer<Int>?) -> UnsafeMutablePointer<UInt8>? {
    guard let lines else { return nil }
    var words = HeardWords()
    for line in odString(lines).split(separator: "\n") {
        words.take(String(line.drop(while: { $0 == "|" })), ended: line.first == "|")
    }
    return odBuffer(words.text, len)
}
