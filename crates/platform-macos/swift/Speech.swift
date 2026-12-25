// deskmage Swift bridge — speech.
//
// Hold-to-talk for the command bar: while the shortcut is held, what the
// microphone hears becomes text, on this Mac. macOS has two ways for that:
//
// - macOS 26 and later: `DictationTranscriber`. It sends no audio anywhere,
//   needs no permission but the microphone, and works while Siri and
//   Dictation are off. macOS keeps the models; the one for the user's
//   language is asked for when the user first speaks.
// - Before that, or if there is no such model: `SFSpeechRecognizer`, told to
//   keep the audio on the device (`requiresOnDeviceRecognition`). It refuses
//   while both Siri and Dictation are off.
//
// A Mac that can do neither for the user's language gets no hold-to-talk;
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

/// The words of one hold-to-talk, by when they were said. A result stands
/// for its part of the audio, and what was heard before and after it stays:
/// macOS need not say again what has become final, and the next result may
/// begin in the middle of an earlier one.
///
/// What it reaches into goes, however little that is. The first results are
/// rough: all their words in one piece, which begins with the recording. The
/// exact one begins where the first word does, after most of a piece that is
/// a long silence and a short "yes".
struct TimedWords {
    struct Word {
        /// With the space that belongs to it.
        var text: String
        let from: Double
        let to: Double
    }

    /// Two times this close are the same. No word is this short.
    private static let same = 0.01

    private var words: [(word: Word, result: Int)] = []
    private var results = 0

    /// A result: its words, for the audio between `from` and `to`.
    mutating func take(_ new: [Word], from: Double, to: Double) {
        results += 1
        let before = words.filter { $0.word.to <= from + Self.same }
        let after = words.filter { $0.word.from >= to - Self.same }
        words = before + new.map { ($0, results) } + after
    }

    var text: String {
        var text = "", last = 0
        for (word, result) in words {
            let apart = result == last || text.last?.isWhitespace != false || word.text.first?.isWhitespace != false
            text += apart ? word.text : " " + word.text
            last = result
        }
        return text.trimmingCharacters(in: .whitespacesAndNewlines)
    }
}

// MARK: - Making text of audio

/// What is said, as far as it is understood.
private enum Said: Sendable {
    /// All of it so far.
    case text(String)
    /// Nothing more comes. `why`: what went wrong, for the user to read.
    case over(why: String?)
}

private typealias Hear = @MainActor @Sendable (Said) -> Void

/// Makes text of the audio of one hold-to-talk.
@MainActor private protocol Scribe: AnyObject {
    /// More audio. Called on the microphone's thread.
    nonisolated func take(_ audio: AVAudioPCMBuffer)
    /// No more audio comes: work out the last words.
    func finish()
    func cancel()
}

private let turnOnDictation = "To speak, turn on Dictation in System Settings › Keyboard."

/// Where files are, as people say it.
private let places = [
    "in Documents", "in Downloads", "from Documents", "from Downloads", "to Documents", "to Downloads",
    "on the desktop", "in the Trash",
]

/// Those of `locales` that are in the language of `own`, the usual one first:
/// American English understands British. In Chinese it is not so: none.
private func near(_ own: Locale, _ locales: some Sequence<Locale>) -> [Locale] {
    let code = own.language.languageCode
    guard code != .chinese else { return [] }
    let usual = Locale.Language(identifier: Locale.Language(languageCode: code).maximalIdentifier).region
    let rank = { (l: Locale) in (l.region == usual ? 0 : 1, l.identifier) }
    return locales.filter { $0.language.languageCode == code }.sorted { rank($0) < rank($1) }
}

/// `SFSpeechRecognizer`, on this Mac alone.
private final class Recognition: Scribe {
    // `append` is made to be called from the microphone's thread.
    private nonisolated let request: Unchecked<SFSpeechAudioBufferRecognitionRequest>
    private let recognizer: SFSpeechRecognizer
    private var task: SFSpeechRecognitionTask?
    private var words = HeardWords()

    init(_ recognizer: SFSpeechRecognizer, _ names: [String], _ hear: @escaping Hear) {
        let request = SFSpeechAudioBufferRecognitionRequest()
        request.requiresOnDeviceRecognition = true
        request.shouldReportPartialResults = true
        request.addsPunctuation = false
        request.contextualStrings = names
        (self.recognizer, self.request) = (recognizer, Unchecked(request))
        task = Self.recognize(recognizer, request) { [weak self] text, ended, done, why in
            guard let self else { return }
            if let text {
                self.words.take(text, ended: ended)
                hear(.text(self.words.text))
            }
            if done { hear(.over(why: why)) }
        }
    }

    nonisolated func take(_ audio: AVAudioPCMBuffer) { request.value.append(audio) }

    func finish() { request.value.endAudio() }

    func cancel() { task?.cancel() }

    /// The recognizer for the user's language. If the Mac cannot do that one
    /// by itself, but the same language as others speak it, that.
    static func recognizer() -> SFSpeechRecognizer? {
        let own = SFSpeechRecognizer()
        guard own?.supportsOnDeviceRecognition != true else { return own }
        for locale in near(own?.locale ?? Locale.current, SFSpeechRecognizer.supportedLocales()) {
            if let near = SFSpeechRecognizer(locale: locale), near.supportsOnDeviceRecognition { return near }
        }
        return own
    }

    private nonisolated static func recognize(
        _ recognizer: SFSpeechRecognizer, _ request: SFSpeechAudioBufferRecognitionRequest,
        _ heard: @escaping @MainActor @Sendable (_ text: String?, _ ended: Bool, _ done: Bool, _ why: String?) -> Void
    ) -> SFSpeechRecognitionTask {
        recognizer.recognitionTask(with: request) { result, error in
            let text = result?.bestTranscription.formattedString
            let ended = result?.speechRecognitionMetadata != nil
            let done = error != nil || result?.isFinal == true
            let why = error.flatMap(why)
            DispatchQueue.main.async {
                MainActor.assumeIsolated { heard(text, ended, done, why) }
            }
        }
    }

    /// What an error means for the user. nil: that there were no words.
    private nonisolated static func why(_ error: any Error) -> String? {
        let error = error as NSError
        switch (error.domain, error.code) {
        // "Siri and Dictation are disabled", "Assets are not installed".
        case ("kLSRErrorDomain", 201), ("kLSRErrorDomain", 102): return turnOnDictation
        // "No speech detected", and that it was cancelled.
        case ("kAFAssistantErrorDomain", 203), ("kAFAssistantErrorDomain", 216),
            ("kAFAssistantErrorDomain", 1110), ("kLSRErrorDomain", 301):
            return nil
        default: return "macOS did not turn it into text: \(error.localizedDescription)"
        }
    }
}

/// `DictationTranscriber`: what Dictation uses too, without being it.
@available(macOS 26, *)
private final class Dictation: Scribe {
    private nonisolated let audio: AsyncStream<Unchecked<AVAudioPCMBuffer>>.Continuation
    private var work: Task<Void, Never>?

    init(_ names: [String], _ hear: @escaping Hear) {
        // What is said while the model loads waits in here.
        let (heard, audio) = AsyncStream.makeStream(of: Unchecked<AVAudioPCMBuffer>.self)
        self.audio = audio
        work = Task.detached(priority: .userInitiated) {
            var why: String?
            do {
                if let language = await SpeechModel.get() {
                    try await Self.write(heard, language, names, hear)
                } else {
                    why = "macOS could not get its speech model. Hold the shortcut again."
                }
            } catch {
                why = "macOS did not turn it into text: \(error.localizedDescription)"
            }
            await hear(.over(why: why))
        }
    }

    nonisolated func take(_ audio: AVAudioPCMBuffer) { self.audio.yield(Unchecked(audio)) }

    func finish() { audio.finish() }

    func cancel() {
        audio.finish()
        work?.cancel()
    }

    static nonisolated func transcriber(_ language: Locale) -> DictationTranscriber {
        DictationTranscriber(
            locale: language, contentHints: [.shortForm], transcriptionOptions: [],
            reportingOptions: [.volatileResults], attributeOptions: [.audioTimeRange])
    }

    private nonisolated static func write(
        _ audio: AsyncStream<Unchecked<AVAudioPCMBuffer>>, _ language: Locale, _ names: [String],
        _ hear: @escaping Hear
    ) async throws {
        let transcriber = transcriber(language)
        guard let format = await SpeechAnalyzer.bestAvailableAudioFormat(compatibleWith: [transcriber]) else {
            return await hear(.over(why: "macOS has no speech model for your language."))
        }
        let analyzer = SpeechAnalyzer(
            modules: [transcriber], options: .init(priority: .userInitiated, modelRetention: .lingering))
        let context = AnalysisContext()
        context.contextualStrings = [.general: names]
        try await analyzer.setContext(context)
        async let written: Void = {
            var heard = TimedWords()
            for try await result in transcriber.results {
                heard.take(words(result), from: result.range.start.seconds, to: result.range.end.seconds)
                await hear(.text(heard.text))
            }
        }()
        let fitting = Unchecked(Fitting(format))
        let input = audio.compactMap { fitting.value.fit($0.value).map { AnalyzerInput(buffer: $0) } }
        if let end = try await analyzer.analyzeSequence(input) {
            try await analyzer.finalizeAndFinish(through: end)
        } else {
            await analyzer.cancelAndFinishNow()
        }
        try await written
    }

    private nonisolated static func words(_ result: DictationTranscriber.Result) -> [TimedWords.Word] {
        var words: [TimedWords.Word] = []
        for run in result.text.runs {
            let text = String(result.text[run.range].characters)
            if let at = run.audioTimeRange ?? (words.isEmpty ? result.range : nil) {
                words.append(.init(text: text, from: at.start.seconds, to: at.end.seconds))
            } else {
                words[words.count - 1].text += text
            }
        }
        return words
    }
}

/// The model of `DictationTranscriber` for the user's language.
@available(macOS 26, *)
@MainActor private enum SpeechModel {
    enum State { case unknown, coming, here(Locale), none }
    private(set) static var state = State.unknown
    private static var getting: Task<Locale?, Never>?

    /// How long macOS may take to fetch it, before the next try goes the
    /// older way.
    private static let patience: TimeInterval = 120

    /// See whether it is here, or cannot be had. Fetches nothing.
    static func look() {
        switch state {
        case .coming, .here: return
        case .unknown, .none:
            Task {
                if let language = await here() {
                    state = .here(language)
                } else if await languages().isEmpty {
                    state = .none
                }
            }
        }
    }

    /// The language that it is for, once it is here. macOS fetches it if it
    /// has to, also after whoever asked has gone. nil: it cannot be had.
    static func get() async -> Locale? {
        if case .here(let language) = state { return language }
        if let getting { return await getting.value }
        state = .coming
        let work = Task.detached { () -> Locale? in
            if let language = await here() { return language }
            guard let own = await languages().first else { return nil }
            let request = try? await AssetInventory.assetInstallationRequest(supporting: [Dictation.transcriber(own)])
            do { try await request?.downloadAndInstall() } catch { return nil }
            return own
        }
        getting = work
        DispatchQueue.main.asyncAfter(deadline: .now() + patience) {
            MainActor.assumeIsolated { if case .coming = state { state = .none } }
        }
        let language = await work.value
        (state, getting) = (language.map(State.here) ?? .none, nil)
        return language
    }

    private nonisolated static func here() async -> Locale? {
        for language in await languages()
        where await AssetInventory.status(forModules: [Dictation.transcriber(language)]) == .installed {
            return language
        }
        return nil
    }

    /// The user's language, then the same one as others speak it.
    private nonisolated static func languages() async -> [Locale] {
        let own = SFSpeechRecognizer()?.locale ?? Locale(identifier: Locale.preferredLanguages.first ?? "en-US")
        let known = await DictationTranscriber.supportedLocale(equivalentTo: own)
        let others = near(own, await DictationTranscriber.supportedLocales)
        return [known].compactMap { $0 } + others.filter { $0.identifier != known?.identifier }
    }
}

/// Makes one channel, in the format that the analyzer takes, of what the
/// microphone gives.
private final class Fitting {
    private let format: AVAudioFormat
    private var converter: AVAudioConverter?

    init(_ format: AVAudioFormat) { self.format = format }

    func fit(_ audio: AVAudioPCMBuffer) -> AVAudioPCMBuffer? {
        guard let one = Self.oneChannel(audio) else { return nil }
        if converter?.inputFormat != one.format {
            converter = AVAudioConverter(from: one.format, to: format)
            // Nothing is held back, so nothing is missing at the end.
            converter?.primeMethod = .none
        }
        let length = (Double(one.frameLength) * format.sampleRate / one.format.sampleRate).rounded(.up)
        guard let converter,
            let fit = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: AVAudioFrameCount(length) + 16)
        else { return nil }
        // Asked for on this thread, until it says that there is no more.
        let rest = Locked<Unchecked<AVAudioPCMBuffer>?>(Unchecked(one))
        converter.convert(to: fit, error: nil) { _, status in
            let next = rest.with { rest in
                defer { rest = nil }
                return rest
            }
            status.pointee = next == nil ? .noDataNow : .haveData
            return next?.value
        }
        return fit.frameLength > 0 ? fit : nil
    }

    /// All channels as one: the voice may be on any of them.
    private static func oneChannel(_ audio: AVAudioPCMBuffer) -> AVAudioPCMBuffer? {
        guard let from = audio.floatChannelData,
            let format = AVAudioFormat(standardFormatWithSampleRate: audio.format.sampleRate, channels: 1),
            let one = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: audio.frameLength),
            let to = one.floatChannelData?[0]
        else { return nil }
        one.frameLength = audio.frameLength
        let channels = Int(audio.format.channelCount)
        for i in 0..<Int(audio.frameLength) {
            var sum: Float = 0
            for channel in 0..<channels { sum += from[channel][i * audio.stride] }
            to[i] = sum / Float(channels)
        }
        return one
    }
}

// MARK: - Listening

@MainActor final class Hearing {
    enum News {
        /// The words so far.
        case words(String)
        /// It takes longer. Why, for the user to read.
        case slow(String)
        /// All the words.
        case end(String)
        /// There are none. Why, for the user to read.
        case nothing(String)
    }

    /// Why it does not listen, for the user to read.
    private struct Not: Error { let why: String }

    /// A new one for each run. An engine stays with the microphone that it
    /// first met, and ends the process if another (AirPods, say) with
    /// another format has taken its place.
    private var engine = AVAudioEngine()
    private var scribe: (any Scribe)?
    private var report: ((News) -> Void)?
    private var text = ""
    /// How loud it got.
    private var loudest = Locked<Float>(0)
    /// The user let go: the next end is the end.
    private var released = false
    /// Nothing more is understood, and why.
    private var over = false
    private var trouble: String?
    /// Counts the runs, so that nothing of an earlier one is taken for this
    /// one's.
    private var run = 0

    /// The last words may take a moment. After this long, what there is
    /// counts.
    private static let moment: TimeInterval = 1.5
    /// The first time, macOS may have to fetch and load its model. What was
    /// said waits for it, but not longer than this.
    private static let patience: TimeInterval = 30

    /// The microphone is on.
    var isListening: Bool { scribe != nil && !released }

    /// See what this Mac has, before it is needed. Asks for nothing.
    static func prepare() {
        if #available(macOS 26, *) { SpeechModel.look() }
    }

    /// Listen until `finish`. `report` gets the words as they come, and what
    /// came of it in the end. Returns what stands in the way, for the user
    /// to read; nil if it listens.
    func start(_ report: @escaping (News) -> Void) -> String? {
        cancel()
        let this = run
        let hear: Hear = { [weak self] said in
            guard let self, self.run == this else { return }
            self.take(said)
        }
        do {
            let scribe = try Self.scribe(hear)
            engine = AVAudioEngine()
            let input = engine.inputNode
            let format = input.outputFormat(forBus: 0)
            guard format.sampleRate > 0, format.channelCount > 0 else {
                scribe.cancel()
                return "There is no microphone."
            }
            (self.scribe, self.report, loudest) = (scribe, report, Locked(0))
            (text, released, over, trouble) = ("", false, false, nil)
            Self.tap(input, format, scribe, loudest)
            engine.prepare()
            try engine.start()
        } catch let not as Not {
            return not.why
        } catch {
            cancel()
            return "The microphone did not start: \(error.localizedDescription)"
        }
        return nil
    }

    /// The user let go: work out the last words, then report them.
    func finish() {
        guard let scribe, !released else { return }
        released = true
        silence()
        scribe.finish()
        if over { return end() }
        after(Self.moment) { hearing in
            guard hearing.text.isEmpty else { return hearing.end() }
            hearing.report?(.slow("macOS is loading its speech model…"))
        }
        after(Self.patience) { $0.end() }
    }

    /// Do `then` after `time`, if this is still the same run.
    private func after(_ time: TimeInterval, _ then: @escaping @MainActor (Hearing) -> Void) {
        let this = run
        DispatchQueue.main.asyncAfter(deadline: .now() + time) { [weak self] in
            MainActor.assumeIsolated {
                if let self, self.run == this { then(self) }
            }
        }
    }

    /// Stop at once; nothing more is reported.
    func cancel() {
        run += 1
        silence()
        scribe?.cancel()
        (scribe, report) = (nil, nil)
    }

    private func take(_ said: Said) {
        switch said {
        case .text(let text):
            self.text = text
            report?(.words(text))
        case .over(let why):
            (over, trouble) = (true, trouble ?? why)
            // What cannot work is told at once, and not after a long speech.
            if released || (text.isEmpty && trouble != nil) { end() }
        }
    }

    private func end() {
        let (text, report, why) = (text, report, whyNothing())
        cancel()
        report?(text.isEmpty ? .nothing(why) : .end(text))
    }

    private func whyNothing() -> String {
        if !over { return "macOS is getting its speech model. Try again in a minute." }
        if let trouble { return trouble }
        if loudest.with({ $0 }) < 0.0001 {
            return "Your microphone gives no sound. See System Settings › Sound."
        }
        return "I heard no words. Hold ⌃⌥Space while you speak."
    }

    /// The microphone is on only while the shortcut is held.
    private func silence() {
        guard engine.isRunning || scribe != nil else { return }
        engine.inputNode.removeTap(onBus: 0)
        engine.stop()
    }

    /// What makes text of the audio, on this macOS and in this language.
    private static func scribe(_ hear: @escaping Hear) throws(Not) -> any Scribe {
        // Names of apps are not everyday words. And without the places,
        // "Trip in Documents" is easily heard as "tripping documents".
        let english = Locale.preferredLanguages.first?.hasPrefix("en") == true
        let names =
            ["Deskmage"] + (english ? places : [])
            + NSWorkspace.shared.runningApplications.filter { $0.activationPolicy == .regular }
            .compactMap(\.localizedName).prefix(60)
        if #available(macOS 26, *) {
            if case .none = SpeechModel.state {} else {
                // The user wants to speak: macOS can get the model while it
                // asks for the microphone.
                Task { _ = await SpeechModel.get() }
                try allow(speech: false)
                return Dictation(names, hear)
            }
        }
        guard let recognizer = Recognition.recognizer() else {
            throw Not(why: "This Mac has no speech recognition for your language.")
        }
        guard recognizer.supportsOnDeviceRecognition else { throw Not(why: turnOnDictation) }
        try allow(speech: true)
        return Recognition(recognizer, names, hear)
    }

    /// Asks for what macOS has not been asked for yet. Without its reasons in
    /// the Info.plist, asking would end the process: only the app has them.
    private static func allow(speech: Bool) throws(Not) {
        let reasons = ["NSSpeechRecognitionUsageDescription", "NSMicrophoneUsageDescription"]
        guard reasons.allSatisfy({ Bundle.main.object(forInfoDictionaryKey: $0) != nil }) else {
            throw Not(why: "To speak, open Deskmage as an app, not from a terminal.")
        }
        let again = "Allow it, then hold the shortcut again."
        let pane = "Allow Deskmage in System Settings › Privacy & Security › "
        if speech {
            switch SFSpeechRecognizer.authorizationStatus() {
            case .authorized: break
            case .notDetermined:
                askForSpeech()
                throw Not(why: again)
            default: throw Not(why: pane + "Speech Recognition.")
            }
        }
        switch AVCaptureDevice.authorizationStatus(for: .audio) {
        case .authorized: break
        case .notDetermined:
            askForMicrophone()
            throw Not(why: again)
        default: throw Not(why: pane + "Microphone.")
        }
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
        _ input: AVAudioInputNode, _ format: AVAudioFormat, _ scribe: any Scribe, _ loudest: Locked<Float>
    ) {
        input.installTap(onBus: 0, bufferSize: 1024, format: format) { audio, _ in
            scribe.take(audio)
            guard let samples = audio.floatChannelData else { return }
            var peak: Float = 0
            for channel in 0..<Int(audio.format.channelCount) {
                for i in 0..<Int(audio.frameLength) { peak = max(peak, abs(samples[channel][i * audio.stride])) }
            }
            loudest.with { $0 = max($0, peak) }
        }
    }
}

// MARK: - C entry points

/// Whether macOS lets deskmage recognize speech, read without prompting:
/// 0 not determined, 1 denied, 2 restricted, 3 granted, 4 not needed (macOS
/// 26 and later can do without).
@_cdecl("od_speech_status")
public func od_speech_status() -> Int32 {
    if #available(macOS 26, *) { return 4 }
    return Int32(clamping: SFSpeechRecognizer.authorizationStatus().rawValue)
}

/// Test support: the words that a run of results adds up to. One result per
/// line; a line that starts with "|" ended an utterance. `timed`: a line is
/// "FROM TO|FROM TO WORD|FROM TO WORD…", first the result's times, then each
/// word with its own.
@_cdecl("od_speech_test_words")
public func od_speech_test_words(
    _ results: UnsafePointer<CChar>?, _ timed: Bool, _ len: UnsafeMutablePointer<Int>?
) -> UnsafeMutablePointer<UInt8>? {
    guard let results else { return nil }
    let lines = odString(results).split(separator: "\n").map(String.init)
    var words = HeardWords()
    var timedWords = TimedWords()
    for line in lines {
        guard timed else {
            words.take(String(line.drop(while: { $0 == "|" })), ended: line.first == "|")
            continue
        }
        let parts = line.split(separator: "|").map { part -> TimedWords.Word in
            let p = part.split(separator: " ", maxSplits: 2, omittingEmptySubsequences: false).map(String.init)
            return .init(text: p.count > 2 ? p[2] : "", from: Double(p[0]) ?? 0, to: Double(p[1]) ?? 0)
        }
        timedWords.take(Array(parts.dropFirst()), from: parts[0].from, to: parts[0].to)
    }
    return odBuffer(timed ? timedWords.text : words.text, len)
}
