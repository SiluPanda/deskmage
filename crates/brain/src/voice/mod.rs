//! A voice session: the user talks with a live model while it operates the
//! computer.
//!
//! * **Audio.** The microphone goes to the model and to the endpointer.
//!   The model's voice goes through a playback ring the audio device
//!   renders, one item per reply.
//! * **Barge-in.** When the user starts speaking, the endpointer flushes
//!   the agent's speech on the capture thread itself (see `mic`). The
//!   session then tells the model how much of its reply the user heard,
//!   and stops the agent's running batch, so the user can steer. The
//!   stopped batch's result goes back into the model's context without a
//!   reply (`Scheduling::Silent`): the user's words decide what comes
//!   next. A single Esc ([`Hush`]) only silences speech.
//! * **Tools.** The model's `act` calls run one at a time, in order,
//!   through the engine and its firewall. Each result carries the steps'
//!   outcomes, a fresh snapshot and a masked screenshot. A call the model
//!   cancels is stopped, and its result is not sent.
//! * **Instant commands.** Each transcript update is matched against
//!   Tier 0 as it comes, and shapes the endpoint ([`pause_for`]): an
//!   unfinished sentence, or the start of a command ("go to"), waits
//!   longer. When the endpointer says the user stopped and the transcript
//!   has settled, a whole command ("scroll down", "next tab") runs at
//!   once, without waiting for the model. If the model then asks for the
//!   same actions, it is answered with that run instead of running them
//!   twice. Whichever comes first, an utterance's actions run once.
//!
//! Every time here is on the audio clock
//! ([`PlatformAudio::clock_ns`]),
//! so the barge-in and reply latencies are measured on the clock the
//! speaker runs on.

mod mic;
pub mod tools;

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use deskmage_core::action::{Action, Batch, ExecMode};
use deskmage_core::audio::{ItemPush, Playback, PlaybackWriter, playback};
use deskmage_core::endpoint::{Pause, Vad, WordTiming, looks_incomplete};
use deskmage_core::firewall::{Sending, is_token_sep, redact_secrets};
use deskmage_core::platform::{AudioConfig, AudioStream, PlatformAudio, PlatformError};
use deskmage_core::runner::{AsksFirst, BatchCancel, BatchResult, BatchStatus, Engine};
use deskmage_core::snapshot::Snapshot;
use deskmage_core::sovereignty::AbortCause;
use serde::Serialize;
use thiserror::Error;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::instant::{Partial, Route, Tier0};
use crate::live::{
    Attachment, ClientMsg, INPUT_RATE, LiveBackend, LiveError, LiveEvent, LiveSender, LiveSession,
    LiveSetup, OUTPUT_RATE, Scheduling, ToolCall, ToolResult,
};
use crate::planner::compact::OS;
use crate::planner::prompt::live_instructions;
use crate::unsent::{says_to_send, sending};

pub use mic::Hush;
use mic::{Mic, SharedPause, Signal};

/// How screenshots for the model are made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JpegOptions {
    /// Neither side exceeds this many pixels.
    pub max_side: u32,
    /// 1–100.
    pub quality: u8,
}

impl Default for JpegOptions {
    fn default() -> Self {
        JpegOptions {
            max_side: 1024,
            quality: 70,
        }
    }
}

/// Screen frames streamed to the model while the session runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VideoOptions {
    /// One frame this often (the provider client paces them further).
    pub every: Duration,
    pub jpeg: JpegOptions,
}

impl Default for VideoOptions {
    fn default() -> Self {
        VideoOptions {
            every: Duration::from_secs(1),
            jpeg: JpegOptions {
                max_side: 768,
                quality: 60,
            },
        }
    }
}

#[derive(Clone, Debug)]
pub struct VoiceConfig {
    /// How the agent's batches run: the model's and instant commands'.
    pub mode: ExecMode,
    /// The audio; its `sample_rate` must be [`INPUT_RATE`], the rate the
    /// endpointer and the model take.
    pub audio: AudioConfig,
    /// The user speaking stops the agent's running batch, so that they
    /// can steer it.
    pub speech_stops_actions: bool,
    /// Screenshots attached to tool results (`None`: none).
    pub screenshots: Option<JpegOptions>,
    /// Screen frames streamed to the model (`None`: none).
    pub video: Option<VideoOptions>,
    /// Appended to the model's instructions.
    pub instructions: Option<String>,
    /// A provider voice name; `None` for its default.
    pub voice: Option<String>,
    /// The playback ring, in samples at [`OUTPUT_RATE`].
    pub playback_capacity: usize,
    /// A shorter pause after a command no more words can change ("new
    /// tab"), when the recognizer gives word timings ([`Pause::Quick`]).
    /// Off for people who pause longer between short commands' words.
    pub quick_pause: bool,
}

impl Default for VoiceConfig {
    fn default() -> Self {
        VoiceConfig {
            mode: ExecMode::Drive,
            audio: AudioConfig::default(),
            speech_stops_actions: true,
            screenshots: Some(JpegOptions::default()),
            video: None,
            instructions: None,
            voice: None,
            playback_capacity: OUTPUT_RATE as usize * 2,
            quick_pause: true,
        }
    }
}

/// What a session runs on.
pub struct VoiceParts {
    pub engine: Arc<Engine>,
    pub audio: Arc<dyn PlatformAudio>,
    pub live: Arc<dyn LiveBackend>,
    pub tier0: Tier0,
    /// The endpointer: deskmage's acoustic one, or any [`Vad`] (such as a
    /// neural one).
    pub vad: Box<dyn Vad + Send>,
}

#[derive(Debug, Error)]
pub enum VoiceError {
    #[error("voice configuration: {0}")]
    Config(String),
    #[error(transparent)]
    Live(#[from] LiveError),
    #[error("starting the audio: {0}")]
    Audio(#[from] PlatformError),
}

/// What cutting the agent off did.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct BargeIn {
    /// The agent's speech that never played.
    pub dropped_ms: u64,
    /// How much of the interrupted reply the user heard, if one was
    /// playing.
    pub heard_ms: Option<u64>,
    /// The model's calls whose batches were stopped.
    pub stopped: Vec<String>,
}

/// What a session reports, for an overlay or a log (as JSON: tagged by
/// `event`, in snake case).
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum VoiceEvent {
    /// Connected and listening.
    Ready,
    /// The user started speaking; what it cut off, if anything.
    UserSpeaking {
        barge_in: Option<BargeIn>,
    },
    /// The utterance so far; `settled` once the recognizer is sure of all
    /// of it.
    UserSaid {
        text: String,
        settled: bool,
    },
    /// The endpointer decided the user stopped.
    UserDone,
    /// The first audio of a reply; `after_ms` from the end of the user's
    /// speech, including the output latency.
    AgentSpeaking {
        turn: u64,
        after_ms: Option<f64>,
    },
    AgentSaid {
        turn: u64,
        text: String,
    },
    /// A single Esc silenced the agent.
    Hushed,
    /// An instant command was carried out (or tried).
    Instant {
        rule: &'static str,
        status: BatchStatus,
    },
    /// Stop, pause or resume, by voice.
    Control(Route),
    /// A model call was accepted; it runs after any before it.
    Acting {
        call: String,
        actions: usize,
    },
    /// A model call ended. `answered`: its result went to the model.
    Acted {
        call: String,
        status: BatchStatus,
        answered: bool,
    },
    Error {
        message: String,
    },
    Closed {
        reason: String,
    },
}

/// Counters and the latest measurements.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct VoiceStats {
    pub utterances: u64,
    pub barge_ins: u64,
    /// The latest flush: from the request to the first silent sample at
    /// the speaker, on the device clock.
    pub last_flush_ms: Option<f64>,
    /// The latest barge-in: from the onset of the user's speech to the
    /// flush request (the endpointer's evidence).
    pub last_onset_ms: Option<f64>,
    /// The latest reply: from the end of the user's speech to its first
    /// audio leaving the speaker.
    pub last_reply_ms: Option<f64>,
    /// The latest endpoint: from the end of the user's speech to the
    /// endpointer's decision (its hangover: shorter after a whole instant
    /// command, longer while the transcript looks unfinished).
    pub last_endpoint_ms: Option<f64>,
    pub instant_runs: u64,
    pub model_calls: u64,
    /// Model calls answered with an instant command's run.
    pub deduplicated: u64,
    /// Microphone chunks the model's session could not take.
    pub mic_dropped: u64,
}

/// How long a pause ends the user's turn, given what they have said so
/// far, and where its last word ended (`heard_to_ms`) when the recognizer
/// gives word timings. The session and the benchmarks both use this rule.
///
/// It waits longer ([`Pause::Hold`]) when the words look unfinished
/// ("search for", "open the settings and"), or are the start of an
/// instant command that is not whole yet ("scroll", "go to", "type"). It
/// waits less ([`Pause::Quick`]) after a command no more words can change
/// ("new tab", "go back": [`Grammar::is_final`](crate::instant::Grammar::is_final)),
/// but only on a timed transcript, and the endpointer keeps to it only
/// while that transcript has caught up with the speech. Otherwise it waits
/// the usual pause ([`Pause::Normal`]).
///
/// Any other whole command gets no shorter wait. The acoustic endpointer
/// hears unvoiced consonants as silence: "search" (a whole command, which
/// opens the find bar) then "for" can leave a gap longer than a short
/// wait. And a transcript can lag the speech, showing a whole command
/// while the user is still talking. See `deskmage_core::endpoint`.
pub fn pause_for(tier0: &Tier0, said: &str, heard_to_ms: Option<u64>) -> Pause {
    let starts_a_command =
        !said.trim().is_empty() && tier0.grammar().parse_partial(said) == Partial::Prefix;
    if looks_incomplete(said) || starts_a_command {
        Pause::Hold
    } else if let Some(heard_to_ms) = heard_to_ms
        && tier0.grammar().is_final(said)
    {
        Pause::Quick { heard_to_ms }
    } else {
        Pause::Normal
    }
}

enum Cmd {
    Text(String),
    Close,
}

/// A running voice session. Dropping it ends the session.
pub struct VoiceSession {
    /// What happens, in order.
    pub events: mpsc::UnboundedReceiver<VoiceEvent>,
    cmds: mpsc::UnboundedSender<Cmd>,
    hush: Hush,
    stats: Arc<Mutex<VoiceStats>>,
    mic_dropped: Arc<AtomicU64>,
    playback: Playback,
    stream: Option<AudioStream>,
    task: JoinHandle<()>,
}

impl VoiceSession {
    /// Connect the model, start the audio and listen.
    pub async fn start(parts: VoiceParts, cfg: VoiceConfig) -> Result<VoiceSession, VoiceError> {
        // The endpointer and the model take 16 kHz: audio at another rate
        // would be heard too fast or too slow.
        if cfg.audio.sample_rate != INPUT_RATE {
            return Err(VoiceError::Config(format!(
                "the microphone is taken at {INPUT_RATE} Hz, not {} Hz",
                cfg.audio.sample_rate
            )));
        }
        // A model cannot know what day "tomorrow" is, nor which shortcuts
        // apps have here.
        let mut extra = cfg.instructions.clone().unwrap_or_default();
        extra = format!("The computer runs {OS}.\n{extra}");
        if let Some(d) = parts.engine.today().await {
            extra = format!("Today is {d}.\n{extra}");
        }
        let setup = LiveSetup {
            instructions: live_instructions(Some(&extra)),
            tools: tools::specs(),
            voice: cfg.voice.clone(),
        };
        let live = parts.live.connect(&setup).await?;
        let (writer, reader, ctl) = playback(OUTPUT_RATE, cfg.playback_capacity.max(1024));
        let (sig_tx, sig_rx) = mpsc::unbounded_channel();
        let pause = SharedPause::default();
        let mic_dropped = Arc::new(AtomicU64::new(0));
        let mic = Mic {
            vad: parts.vad,
            live: live.tx.clone(),
            playback: ctl.clone(),
            audio: parts.audio.clone(),
            signals: sig_tx.clone(),
            pause: pause.clone(),
            dropped: mic_dropped.clone(),
            rate: cfg.audio.sample_rate,
        };
        let stream = parts
            .audio
            .start_duplex(cfg.audio, Some(mic.into_sink()), Some(reader))?;
        let output_latency_ns = stream.info.output_latency_ns;
        let (ui, events) = mpsc::unbounded_channel();
        let (cmd_tx, cmds) = mpsc::unbounded_channel();
        let stats = Arc::new(Mutex::new(VoiceStats::default()));
        let cut_turn = Arc::new(AtomicU64::new(0));
        let (speech, speech_rx) = mpsc::unbounded_channel();
        let feeder = tokio::spawn(feed(writer, speech_rx, cut_turn.clone()));
        let (work, work_rx) = mpsc::unbounded_channel();
        let (done_tx, done) = mpsc::unbounded_channel();
        let worker = tokio::spawn(work_loop(
            parts.engine.clone(),
            cfg.mode,
            cfg.screenshots,
            work_rx,
            done_tx,
        ));
        let video = cfg
            .video
            .map(|v| tokio::spawn(stream_video(parts.engine.clone(), live.tx.clone(), v)));
        let hush = Hush {
            playback: ctl.clone(),
            audio: parts.audio.clone(),
            signals: sig_tx,
        };
        let engine = parts.engine.clone();
        let last = LastWord {
            says: Sending::NotTold,
            has_acted: false,
        };
        let asks = engine.ask_before_sending(last.says);
        let session = Session {
            engine: parts.engine,
            audio: parts.audio,
            cfg,
            tx: live.tx.clone(),
            tier0: parts.tier0,
            playback: ctl.clone(),
            speech,
            cut_turn,
            pause,
            ui,
            stats: stats.clone(),
            output_latency_ns,
            turn: 0,
            reply_open: false,
            interrupted: 0,
            voiced: 0,
            utter: Utterance::default(),
            claims: Claims::default(),
            spoken: Spoken::default(),
            speaking: None,
            unreported: false,
            heard_end_ns: None,
            speech_end_ns: None,
            next_job: 0,
            jobs: HashMap::new(),
            calls: HashMap::new(),
            work,
            last,
            asks,
        };
        let mut worker = worker;
        let task = tokio::spawn(async move {
            // Ending, the session stops the agent's batches and drops the
            // worker's queue.
            session.run(live, sig_rx, cmds, done).await;
            feeder.abort();
            if let Some(v) = video {
                v.abort();
            }
            // The worker finishes the batch it is in, which was stopped,
            // so that the runner releases what it holds: a batch dropped
            // mid-drag would leave the button down.
            if tokio::time::timeout(Duration::from_secs(10), &mut worker)
                .await
                .is_err()
            {
                worker.abort();
                engine.input().release_held();
            }
        });
        Ok(VoiceSession {
            events,
            cmds: cmd_tx,
            hush,
            stats,
            mic_dropped,
            playback: ctl,
            stream: Some(stream),
            task,
        })
    }

    /// A handle that silences the agent from any thread (a single Esc).
    pub fn hush_handle(&self) -> Hush {
        self.hush.clone()
    }

    /// Silence the agent now.
    pub fn hush(&self) {
        self.hush.hush();
    }

    /// A typed message to the model.
    pub fn say(&self, text: impl Into<String>) {
        let _ = self.cmds.send(Cmd::Text(text.into()));
    }

    pub fn stats(&self) -> VoiceStats {
        let mut s = self.stats.lock().unwrap_or_else(|e| e.into_inner()).clone();
        s.mic_dropped = self.mic_dropped.load(Ordering::Relaxed);
        s.last_flush_ms = self
            .playback
            .stats()
            .last_flush_ns
            .map(|ns| ns as f64 / 1e6);
        s
    }

    /// Stop listening, stop the agent's batches, close the model's
    /// session, and wait for all of it (bounded).
    pub async fn close(mut self) -> VoiceStats {
        drop(self.stream.take());
        let _ = self.cmds.send(Cmd::Close);
        let _ = tokio::time::timeout(Duration::from_secs(20), &mut self.task).await;
        self.stats()
    }
}

/// Dropped, the session closes itself in the background the same way:
/// never by cutting a batch off mid-step.
impl Drop for VoiceSession {
    fn drop(&mut self) {
        let _ = self.cmds.send(Cmd::Close);
    }
}

/// Feeds the model's voice into the playback ring, one item per reply.
/// Replies up to `cut_turn` were cut off (barge-in), and so is the rest of
/// any item a flush cut: neither plays.
async fn feed(
    mut writer: PlaybackWriter,
    mut speech: mpsc::UnboundedReceiver<(u64, Vec<i16>)>,
    cut_turn: Arc<AtomicU64>,
) {
    let mut item: Option<u64> = None;
    let mut cut = false;
    let mut buf: Vec<f32> = Vec::new();
    while let Some((turn, pcm)) = speech.recv().await {
        if turn <= cut_turn.load(Ordering::Acquire) {
            continue;
        }
        if item != Some(turn) {
            writer.begin_item(turn);
            item = Some(turn);
            cut = false;
        }
        if cut {
            continue;
        }
        buf.clear();
        buf.extend(pcm.iter().map(|&s| f32::from(s) / 32768.0));
        if writer.push_item(&buf).await == ItemPush::Cut {
            cut = true;
        }
    }
    writer.close();
}

/// Work for the worker, which runs it in order.
enum Work {
    Act {
        job: u64,
        actions: Vec<Action>,
        cancel: BatchCancel,
        look: bool,
    },
    /// A snapshot and a screenshot (for `observe`, and for a call
    /// answered with an instant command's run).
    Look { job: u64 },
}

struct Done {
    job: u64,
    result: Option<BatchResult>,
    screen: Option<Arc<Snapshot>>,
    jpeg: Option<Vec<u8>>,
    error: Option<String>,
}

async fn work_loop(
    engine: Arc<Engine>,
    mode: ExecMode,
    shots: Option<JpegOptions>,
    mut work: mpsc::UnboundedReceiver<Work>,
    done: mpsc::UnboundedSender<Done>,
) {
    while let Some(w) = work.recv().await {
        let d = match w {
            Work::Act {
                job,
                actions,
                cancel,
                look: want,
            } => {
                let batch = Batch {
                    id: Some(format!("voice-{job}")),
                    mode,
                    actions,
                };
                let result = engine.run_batch_with(batch, None, None, cancel).await;
                let (screen, jpeg, error) = if want {
                    look(&engine, shots, result.observation.clone()).await
                } else {
                    (None, None, None)
                };
                Done {
                    job,
                    result: Some(result),
                    screen,
                    jpeg,
                    error,
                }
            }
            Work::Look { job } => {
                let (screen, jpeg, error) = look(&engine, shots, None).await;
                Done {
                    job,
                    result: None,
                    screen,
                    jpeg,
                    error,
                }
            }
        };
        if done.send(d).is_err() {
            return;
        }
    }
}

/// The screen now: a snapshot (`fresh` if the batch observed already) and
/// a masked screenshot.
async fn look(
    engine: &Engine,
    shots: Option<JpegOptions>,
    fresh: Option<Arc<Snapshot>>,
) -> (Option<Arc<Snapshot>>, Option<Vec<u8>>, Option<String>) {
    let (screen, error) = match fresh {
        Some(s) => (Some(s), None),
        None => match engine.observe().await {
            Ok(s) => (Some(s), None),
            Err(e) => (None, Some(e.to_string())),
        },
    };
    let jpeg = match shots {
        Some(o) => match engine.masked_screenshot(engine.config().screen).await {
            Ok(frame) => tokio::task::spawn_blocking(move || frame.to_jpeg(o.max_side, o.quality))
                .await
                .ok()
                .and_then(Result::ok),
            Err(_) => None,
        },
        None => None,
    };
    (screen, jpeg, error)
}

/// Streams masked frames to the model.
async fn stream_video(engine: Arc<Engine>, tx: LiveSender, v: VideoOptions) {
    let mut every = tokio::time::interval(v.every);
    every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        every.tick().await;
        let Ok(frame) = engine.masked_screenshot(engine.config().screen).await else {
            continue;
        };
        let jpeg =
            tokio::task::spawn_blocking(move || frame.to_jpeg(v.jpeg.max_side, v.jpeg.quality))
                .await;
        if let Ok(Ok(jpeg)) = jpeg {
            let _ = tx.try_send(ClientMsg::Video(jpeg));
        }
    }
}

/// What the user is saying.
#[derive(Debug, Default)]
struct Utterance {
    /// What the recognizer is sure of, and its guess at what follows.
    settled: String,
    guess: String,
    /// Where the settled words and the guess end, by the recognizer's
    /// word timings.
    settled_to: Option<u64>,
    guess_to: Option<u64>,
    /// Words came without timings: where the transcript ends is unknown.
    settled_untimed: bool,
    guess_untimed: bool,
    /// The endpointer decided the user stopped.
    ended: bool,
    /// An instant command or a control word took it.
    handled: bool,
    /// The model called `act` since the user started.
    model_acted: bool,
}

/// Instant commands' runs, each waiting to answer the model's call for the
/// same actions (the model heard the words too) instead of their running
/// again. They outlive the utterance: the model's call for one can come
/// after the user started saying something else. One answers one call:
/// another call for the same actions runs them again, and so does a call
/// after [`CLAIM_FOR_NS`], a new request.
#[derive(Debug, Default)]
struct Claims(VecDeque<Claim>);

#[derive(Debug)]
struct Claim {
    job: u64,
    actions: Vec<Action>,
    /// The run's result, once it is done.
    result: Option<BatchResult>,
    /// When it started, on the sound device's clock.
    at_ns: u64,
}

/// The most runs waiting for the model's call.
const MAX_CLAIMS: usize = 8;
/// How long a run waits for the model's call: the model calls within
/// seconds of the words.
const CLAIM_FOR_NS: u64 = 10_000_000_000;

impl Claims {
    fn add(&mut self, job: u64, actions: Vec<Action>, now_ns: u64) {
        self.lapse(now_ns);
        if self.0.len() == MAX_CLAIMS {
            self.0.pop_front();
        }
        self.0.push_back(Claim {
            job,
            actions,
            result: None,
            at_ns: now_ns,
        });
    }

    /// The oldest run of `actions` still waiting, which no other call
    /// gets.
    fn take(&mut self, actions: &[Action], now_ns: u64) -> Option<Claim> {
        self.lapse(now_ns);
        let i = self.0.iter().position(|c| c.actions == actions)?;
        self.0.remove(i)
    }

    /// The run of `job` is done.
    fn done(&mut self, job: u64, result: &BatchResult) {
        if let Some(c) = self.0.iter_mut().find(|c| c.job == job) {
            c.result = Some(result.clone());
        }
    }

    fn lapse(&mut self, now_ns: u64) {
        self.0
            .retain(|c| now_ns.saturating_sub(c.at_ns) < CLAIM_FOR_NS);
    }
}

/// What the agent says, shown with any secret taken out, a whole token at
/// a time (up to a space or punctuation, or any character keys are not
/// written in): a key it reads out comes in many pieces, and is only seen
/// whole once its token ends.
#[derive(Debug, Default)]
struct Spoken {
    turn: u64,
    /// The turn's text since the last token that ended.
    rest: String,
}

impl Spoken {
    /// `text` said in `turn`: what can be shown now, by turn (a new turn
    /// lets go of the last one's rest first).
    fn add(&mut self, turn: u64, text: &str) -> Vec<(u64, String)> {
        let mut out = Vec::new();
        if turn != self.turn {
            out.extend(self.rest());
            self.turn = turn;
        }
        self.rest.push_str(text);
        if let Some((i, c)) = self.rest.char_indices().rfind(|&(_, c)| is_token_sep(c)) {
            let whole: String = self.rest.drain(..i + c.len_utf8()).collect();
            out.push((self.turn, redact_secrets(&whole).0));
        }
        out
    }

    /// The rest of the turn, once it ends.
    fn rest(&mut self) -> Option<(u64, String)> {
        (!self.rest.is_empty())
            .then(|| (self.turn, redact_secrets(&std::mem::take(&mut self.rest)).0))
    }
}

/// How late the provider's voice detection can report speech the
/// endpointer heard, after its end: it reports a start once it has heard
/// enough of the speech, and the report crosses the network.
const LATE_REPORT_NS: u64 = 1_500_000_000;

impl Utterance {
    fn text(&self) -> String {
        let all = format!("{}{}", self.settled, self.guess);
        all.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    /// What the recognizer said: settled text follows the settled text
    /// before it, and a guess replaces the last guess.
    fn hear(&mut self, text: String, interim: bool, words: &[WordTiming]) {
        let to = words.iter().map(|w| w.end_ms).max();
        let untimed = !text.trim().is_empty() && to.is_none();
        if interim {
            self.guess = text;
            self.guess_to = to;
            self.guess_untimed = untimed;
        } else {
            self.settled.push_str(&text);
            self.settled_to = self.settled_to.max(to);
            self.settled_untimed |= untimed;
            self.guess.clear();
            self.guess_to = None;
            self.guess_untimed = false;
        }
    }

    /// Where the transcript's last word ends, when all its words came with
    /// times.
    fn heard_to_ms(&self) -> Option<u64> {
        if self.settled_untimed || self.guess_untimed {
            return None;
        }
        self.settled_to.max(self.guess_to)
    }
}

/// Which voice detection is following the user's speech.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ear {
    /// deskmage's endpointer.
    Local,
    /// The provider's, when the endpointer missed the start.
    Provider,
}

#[derive(Debug)]
enum Origin {
    Model {
        id: String,
        name: String,
    },
    Instant {
        rule: &'static str,
        actions: Vec<Action>,
    },
    /// A model call answered with an instant command's run.
    Echo {
        id: String,
        name: String,
        result: Box<BatchResult>,
    },
}

struct Job {
    origin: Origin,
    cancel: BatchCancel,
    /// Running or queued `act` (not a look).
    acting: bool,
    /// Model calls with the same actions, answered with this run.
    echoes: Vec<(String, String)>,
    /// The model cancelled the call: its result is not wanted.
    dropped: bool,
    /// Why the session stopped it.
    stopped: Option<AbortCause>,
}

struct Session {
    engine: Arc<Engine>,
    audio: Arc<dyn PlatformAudio>,
    cfg: VoiceConfig,
    tx: LiveSender,
    tier0: Tier0,
    playback: Playback,
    speech: mpsc::UnboundedSender<(u64, Vec<i16>)>,
    cut_turn: Arc<AtomicU64>,
    pause: SharedPause,
    ui: mpsc::UnboundedSender<VoiceEvent>,
    stats: Arc<Mutex<VoiceStats>>,
    output_latency_ns: u64,
    /// The model's latest reply, and whether it is still coming.
    turn: u64,
    reply_open: bool,
    /// The latest reply the model was told was interrupted.
    interrupted: u64,
    /// The latest reply whose audio began.
    voiced: u64,
    utter: Utterance,
    /// Instant commands' runs, for the model's calls.
    claims: Claims,
    /// The agent's words, until each is whole.
    spoken: Spoken,
    /// Who is hearing the user speak right now, if anyone.
    speaking: Option<Ear>,
    /// The endpointer heard the user start, and the provider's voice
    /// detection has not said so yet.
    unreported: bool,
    /// Where the speech the endpointer last heard ended (sound device
    /// clock).
    heard_end_ns: Option<u64>,
    /// When the user's latest utterance ended, until a reply starts.
    speech_end_ns: Option<u64>,
    next_job: u64,
    jobs: HashMap<u64, Job>,
    /// Model call ids → their jobs.
    calls: HashMap<String, u64>,
    work: mpsc::UnboundedSender<Work>,
    last: LastWord,
    asks: AsksFirst,
}

/// The user's last word on sending something.
struct LastWord {
    says: Sending,
    /// Something was done since.
    has_acted: bool,
}

impl LastWord {
    /// Whether it changes with what the user says now, which may not be all of
    /// it if it is not `settled`. A "don't" holds until a plain order. An order
    /// holds until something was done and the user goes on: that may be about
    /// something else.
    fn hear(&mut self, said: &str, settled: bool) -> bool {
        let says = sending(said);
        let is_plain = || self.says < Sending::ToldNotTo || says_to_send(said);
        let counts = match says {
            Sending::Told => settled && is_plain(),
            Sending::NotTold => settled && self.says == Sending::Told && self.has_acted,
            Sending::ToldNotTo => true,
        };
        if !counts {
            return false;
        }
        self.has_acted = false;
        says != std::mem::replace(&mut self.says, says)
    }
}

impl Session {
    async fn run(
        mut self,
        mut live: LiveSession,
        mut signals: mpsc::UnboundedReceiver<Signal>,
        mut cmds: mpsc::UnboundedReceiver<Cmd>,
        mut done: mpsc::UnboundedReceiver<Done>,
    ) {
        self.emit(VoiceEvent::Ready);
        let reason = loop {
            tokio::select! {
                biased;
                Some(s) = signals.recv() => self.on_signal(s).await,
                c = cmds.recv() => match c {
                    Some(Cmd::Text(t)) => {
                        self.heed(&t, true);
                        let _ = self.tx.send(ClientMsg::Text(t)).await;
                    }
                    Some(Cmd::Close) | None => break "closed".to_string(),
                },
                Some(d) = done.recv() => self.on_done(d).await,
                e = live.events.recv() => match e {
                    Some(LiveEvent::Closed { code, reason }) => {
                        break match code {
                            Some(c) => format!("the model closed the session ({c}): {reason}"),
                            None => format!("the model closed the session: {reason}"),
                        };
                    }
                    Some(e) => self.on_live(e).await,
                    None => break "the model's session ended".to_string(),
                },
            }
        };
        for job in self.jobs.values() {
            job.cancel.cancel(AbortCause::Shutdown);
        }
        live.close().await;
        self.emit(VoiceEvent::Closed { reason });
    }

    fn emit(&self, e: VoiceEvent) {
        let _ = self.ui.send(e);
    }

    fn stat(&self, f: impl FnOnce(&mut VoiceStats)) {
        f(&mut self.stats.lock().unwrap_or_else(|e| e.into_inner()));
    }

    async fn on_signal(&mut self, s: Signal) {
        match s {
            Signal::SpeechStart {
                onset_ns,
                at_ns,
                flush,
            } => {
                self.stat(|st| {
                    st.last_onset_ms = Some(at_ns.saturating_sub(onset_ns) as f64 / 1e6)
                });
                // The endpointer caught up with speech the provider heard
                // first: the same utterance.
                if self.speaking.replace(Ear::Local) != Some(Ear::Provider) {
                    self.unreported = true;
                    self.user_started(flush.dropped).await;
                }
            }
            Signal::Endpoint {
                at_ns,
                speech_end_ns,
            } => {
                self.stat(|st| {
                    st.last_endpoint_ms = Some(at_ns.saturating_sub(speech_end_ns) as f64 / 1e6);
                });
                self.speaking = None;
                self.heard_end_ns = Some(speech_end_ns);
                self.user_stopped(Some(speech_end_ns)).await;
            }
            Signal::Hush { flush } => {
                self.cut_reply(flush.dropped).await;
                self.emit(VoiceEvent::Hushed);
            }
        }
    }

    /// Nothing is sent without asking unless the user says to.
    fn heed(&mut self, said: &str, settled: bool) {
        if self.last.hear(said, settled) {
            self.asks = self.engine.ask_before_sending(self.last.says);
        }
    }

    /// The user started speaking (the agent's speech is flushed already).
    async fn user_started(&mut self, dropped: u64) {
        self.utter = Utterance::default();
        self.pause.set(Pause::Normal);
        self.speech_end_ns = None;
        self.stat(|st| st.utterances += 1);
        let heard_ms = self.cut_reply(dropped).await;
        let stopped = if self.cfg.speech_stops_actions {
            self.stop_jobs(AbortCause::BargeIn)
        } else {
            Vec::new()
        };
        let cut_something = dropped > 0 || heard_ms.is_some() || !stopped.is_empty();
        let barge_in = cut_something.then(|| BargeIn {
            dropped_ms: dropped * 1000 / u64::from(OUTPUT_RATE),
            heard_ms,
            stopped,
        });
        if barge_in.is_some() {
            self.stat(|st| st.barge_ins += 1);
        }
        self.emit(VoiceEvent::UserSpeaking { barge_in });
    }

    /// Cut the model's reply off, after a flush that dropped `dropped`
    /// samples: nothing more of it plays, and the model hears how much of
    /// it the user heard. Returns that, if a reply was still coming or
    /// still playing.
    async fn cut_reply(&mut self, dropped: u64) -> Option<u64> {
        let turn = self.turn;
        if turn == 0 || !(self.reply_open || dropped > 0) {
            return None;
        }
        self.reply_open = false;
        self.cut_turn.fetch_max(turn, Ordering::AcqRel);
        let heard = self.playback.played_ms(turn);
        if turn > self.interrupted {
            self.interrupted = turn;
            let played_ms = heard.map(|ms| ms.min(u64::from(u32::MAX)) as u32);
            let _ = self.tx.send(ClientMsg::Interrupt { played_ms }).await;
        }
        Some(heard.unwrap_or(0))
    }

    /// Stop every running or queued `act`; the stopped model calls.
    fn stop_jobs(&mut self, cause: AbortCause) -> Vec<String> {
        let mut stopped = Vec::new();
        for job in self.jobs.values_mut().filter(|j| j.acting) {
            if job.stopped.is_none() {
                job.stopped = Some(cause);
                job.cancel.cancel(cause);
                if let Origin::Model { id, .. } = &job.origin {
                    stopped.push(id.clone());
                }
            }
        }
        stopped.sort();
        stopped
    }

    async fn user_stopped(&mut self, speech_end_ns: Option<u64>) {
        self.utter.ended = true;
        self.speech_end_ns = speech_end_ns;
        self.emit(VoiceEvent::UserDone);
        self.maybe_instant().await;
    }

    /// Once the user stopped and the transcript settled, run a whole
    /// instant command (or a control word) at once.
    async fn maybe_instant(&mut self) {
        let u = &self.utter;
        if !u.ended || u.handled || u.model_acted || !u.guess.trim().is_empty() {
            return;
        }
        let text = u.text();
        if text.is_empty() {
            return;
        }
        let route = self.tier0.route(&text);
        if route == Route::Planner {
            return;
        }
        self.utter.handled = true;
        match route {
            Route::Run { rule, actions } => {
                let job = self.add_job(Origin::Instant {
                    rule,
                    actions: actions.clone(),
                });
                self.claims.add(job, actions.clone(), self.audio.clock_ns());
                self.stat(|st| st.instant_runs += 1);
                let cancel = self.jobs[&job].cancel.clone();
                let _ = self.work.send(Work::Act {
                    job,
                    actions,
                    cancel,
                    look: false,
                });
            }
            Route::Stop => {
                self.stop_jobs(AbortCause::ClientRequest);
                let flush = self.playback.flush(self.audio.clock_ns());
                self.cut_reply(flush.dropped).await;
                self.emit(VoiceEvent::Control(Route::Stop));
            }
            Route::Pause => {
                self.engine.yield_control().request_yield();
                self.emit(VoiceEvent::Control(Route::Pause));
            }
            Route::Resume => {
                // A latched stop (Esc Esc) is re-armed only from the menu
                // bar, never by voice.
                self.engine.yield_control().resume();
                self.emit(VoiceEvent::Control(Route::Resume));
            }
            Route::Planner => {}
        }
    }

    fn add_job(&mut self, origin: Origin) -> u64 {
        self.next_job += 1;
        let job = self.next_job;
        let acting = !matches!(origin, Origin::Echo { .. });
        self.jobs.insert(
            job,
            Job {
                origin,
                cancel: BatchCancel::new(),
                acting,
                echoes: Vec::new(),
                dropped: false,
                stopped: None,
            },
        );
        job
    }

    async fn on_live(&mut self, e: LiveEvent) {
        match e {
            LiveEvent::Audio { turn, pcm } => {
                if turn > self.turn {
                    self.turn = turn;
                    self.reply_open = true;
                }
                if turn <= self.cut_turn.load(Ordering::Acquire) {
                    return;
                }
                if turn > self.voiced {
                    self.voiced = turn;
                    let after_ms = self.speech_end_ns.take().map(|end| {
                        (self.audio.clock_ns() + self.output_latency_ns).saturating_sub(end) as f64
                            / 1e6
                    });
                    if after_ms.is_some() {
                        self.stat(|st| st.last_reply_ms = after_ms);
                    }
                    self.emit(VoiceEvent::AgentSpeaking { turn, after_ms });
                }
                let _ = self.speech.send((turn, pcm));
            }
            LiveEvent::OutputTranscript { turn, text } => {
                if turn > self.cut_turn.load(Ordering::Acquire) {
                    for (turn, text) in self.spoken.add(turn, &text) {
                        self.emit(VoiceEvent::AgentSaid { turn, text });
                    }
                }
            }
            LiveEvent::InputTranscript {
                text,
                interim,
                words,
            } => {
                self.utter.hear(text, interim, &words);
                let said = self.utter.text();
                // Without the quick pause, the timings earn it nothing.
                let heard_to_ms = self.utter.heard_to_ms().filter(|_| self.cfg.quick_pause);
                self.pause.set(pause_for(&self.tier0, &said, heard_to_ms));
                // Shown with any secret taken out; routed as heard.
                self.emit(VoiceEvent::UserSaid {
                    text: redact_secrets(&said).0,
                    settled: self.utter.guess.trim().is_empty(),
                });
                self.heed(&said, self.utter.guess.trim().is_empty());
                self.maybe_instant().await;
            }
            LiveEvent::ToolCall(call) => self.on_call(call).await,
            LiveEvent::ToolCancelled { ids } => {
                for id in ids {
                    if let Some(job) = self.calls.get(&id).and_then(|j| self.jobs.get_mut(j)) {
                        job.dropped = true;
                        job.cancel.cancel(AbortCause::ClientRequest);
                    }
                }
            }
            LiveEvent::SpeechStarted => {
                // Speech the endpointer heard, and heard end, reported
                // late: the same utterance, over already (its stop, too,
                // is the provider's late report).
                let owed = std::mem::take(&mut self.unreported);
                let now = self.audio.clock_ns();
                let late = owed
                    && self
                        .heard_end_ns
                        .is_some_and(|end| now.saturating_sub(end) < LATE_REPORT_NS);
                // The provider heard speech the endpointer did not (yet).
                if self.speaking.is_none() && !late {
                    self.speaking = Some(Ear::Provider);
                    let flush = self.playback.flush(self.audio.clock_ns());
                    self.user_started(flush.dropped).await;
                }
            }
            LiveEvent::SpeechStopped => {
                if self.speaking == Some(Ear::Provider) {
                    self.speaking = None;
                    self.user_stopped(None).await;
                }
            }
            LiveEvent::Interrupted => {
                // The provider cut its reply short. Whatever of it is
                // queued must not play, and the model hears how much of it
                // the user heard.
                let flush = self.playback.flush(self.audio.clock_ns());
                self.cut_reply(flush.dropped).await;
            }
            LiveEvent::Reconnected { resumed } => {
                // Whatever was coming of the reply is not coming now (what
                // came still plays, and a barge-in still cuts it).
                self.reply_open = false;
                if !resumed {
                    // A new conversation, which never made the calls in
                    // progress (as if it cancelled them: their results go
                    // nowhere), and will never ask for an instant
                    // command's run. The user's own commands run on.
                    for job in self.jobs.values_mut() {
                        job.echoes.clear();
                        if !matches!(job.origin, Origin::Instant { .. }) {
                            job.dropped = true;
                            job.stopped.get_or_insert(AbortCause::ClientRequest);
                            job.cancel.cancel(AbortCause::ClientRequest);
                        }
                    }
                    self.calls.clear();
                    self.claims = Claims::default();
                }
            }
            LiveEvent::Dormant => self.reply_open = false,
            LiveEvent::TurnComplete => {
                self.reply_open = false;
                if let Some((turn, text)) = self.spoken.rest() {
                    self.emit(VoiceEvent::AgentSaid { turn, text });
                }
            }
            LiveEvent::Error { message } => self.emit(VoiceEvent::Error { message }),
            LiveEvent::Ready
            | LiveEvent::GenerationComplete
            | LiveEvent::Status(_)
            | LiveEvent::Usage(_)
            | LiveEvent::Closed { .. } => {}
        }
    }

    async fn answer(&self, id: String, name: String, response: serde_json::Value) {
        let _ = self
            .tx
            .send(ClientMsg::ToolResult(ToolResult {
                id,
                name,
                response,
                attachments: Vec::new(),
                will_continue: false,
                scheduling: Scheduling::WhenIdle,
            }))
            .await;
    }

    async fn on_call(&mut self, call: ToolCall) {
        self.stat(|st| st.model_calls += 1);
        let ToolCall { id, name, args } = call;
        match name.as_str() {
            tools::ACT => {
                let actions = match tools::parse_act(&args) {
                    Ok(a) => a,
                    Err(why) => return self.answer(id, name, tools::rejected(&why)).await,
                };
                // The same actions an instant command ran (or runs) for the
                // user's words: the model's call for them is answered with
                // that run.
                if let Some(claim) = self.claims.take(&actions, self.audio.clock_ns()) {
                    if let Some(result) = claim.result {
                        self.stat(|st| st.deduplicated += 1);
                        self.echo(id, name, result);
                        return;
                    }
                    if let Some(j) = self.jobs.get_mut(&claim.job) {
                        j.echoes.push((id, name));
                        self.stat(|st| st.deduplicated += 1);
                        return;
                    }
                }
                self.utter.model_acted = true;
                let n = actions.len();
                let job = self.add_job(Origin::Model {
                    id: id.clone(),
                    name,
                });
                self.calls.insert(id.clone(), job);
                let cancel = self.jobs[&job].cancel.clone();
                let _ = self.work.send(Work::Act {
                    job,
                    actions,
                    cancel,
                    look: true,
                });
                self.emit(VoiceEvent::Acting {
                    call: id,
                    actions: n,
                });
            }
            tools::OBSERVE => {
                let job = self.add_job(Origin::Model {
                    id: id.clone(),
                    name,
                });
                if let Some(j) = self.jobs.get_mut(&job) {
                    j.acting = false;
                }
                self.calls.insert(id, job);
                let _ = self.work.send(Work::Look { job });
            }
            other => {
                let why = format!("there is no tool {other:?}");
                self.answer(id, name, tools::rejected(&why)).await;
            }
        }
    }

    /// Answer a model call with an instant command's run, after a look.
    fn echo(&mut self, id: String, name: String, result: BatchResult) {
        let job = self.add_job(Origin::Echo {
            id: id.clone(),
            name,
            result: Box::new(result),
        });
        self.calls.insert(id, job);
        let _ = self.work.send(Work::Look { job });
    }

    async fn on_done(&mut self, d: Done) {
        let Some(job) = self.jobs.remove(&d.job) else {
            return;
        };
        self.last.has_acted |= d.result.as_ref().is_some_and(BatchResult::is_completed);
        let attachments =
            |shot: Option<Vec<u8>>, screen: Option<&Arc<Snapshot>>| -> Vec<Attachment> {
                shot.map(|j| {
                    let generation = screen.map_or(0, |s| s.generation);
                    vec![Attachment::jpeg(format!("screen-{generation}.jpg"), j)]
                })
                .unwrap_or_default()
            };
        match job.origin {
            Origin::Model { id, name } => {
                self.calls.remove(&id);
                let (response, status) = match &d.result {
                    Some(r) => (
                        tools::batch_response(r, d.screen.as_deref(), None),
                        r.status.clone(),
                    ),
                    None => (
                        tools::observe_response(d.screen.as_deref(), d.error.as_deref()),
                        BatchStatus::Completed,
                    ),
                };
                let scheduling = scheduling(&status, job.stopped);
                let answered = !job.dropped;
                if answered {
                    let result = ToolResult {
                        id: id.clone(),
                        name,
                        response,
                        attachments: attachments(d.jpeg, d.screen.as_ref()),
                        will_continue: false,
                        scheduling,
                    };
                    let _ = self.tx.send(ClientMsg::ToolResult(result)).await;
                }
                if d.result.is_some() {
                    self.emit(VoiceEvent::Acted {
                        call: id,
                        status,
                        answered,
                    });
                }
            }
            Origin::Echo { id, name, result } => {
                self.calls.remove(&id);
                if !job.dropped {
                    let note = "deskmage ran this as an instant command when the user finished \
                                speaking (the status says how it went); it did not run again";
                    let result = ToolResult {
                        id,
                        name,
                        response: tools::batch_response(&result, d.screen.as_deref(), Some(note)),
                        attachments: attachments(d.jpeg, d.screen.as_ref()),
                        will_continue: false,
                        scheduling: Scheduling::WhenIdle,
                    };
                    let _ = self.tx.send(ClientMsg::ToolResult(result)).await;
                }
            }
            Origin::Instant { rule, actions } => {
                let Some(result) = d.result else { return };
                if result.is_completed() {
                    self.tier0.remember(&actions);
                }
                self.claims.done(d.job, &result);
                for (id, name) in job.echoes {
                    self.echo(id, name, result.clone());
                }
                self.emit(VoiceEvent::Instant {
                    rule,
                    status: result.status,
                });
            }
        }
    }
}

/// When the model takes up a batch's result. One the user stopped (by
/// speaking, or by taking over) goes into its context without a reply:
/// the user is about to say, or already said, what comes next.
fn scheduling(status: &BatchStatus, stopped: Option<AbortCause>) -> Scheduling {
    let human = matches!(
        status,
        BatchStatus::Aborted {
            cause: AbortCause::BargeIn
                | AbortCause::DoubleEscape
                | AbortCause::PanicHotkey
                | AbortCause::UserTookControl
        }
    );
    if human || stopped == Some(AbortCause::BargeIn) {
        Scheduling::Silent
    } else {
        Scheduling::WhenIdle
    }
}

#[cfg(test)]
mod tests;
