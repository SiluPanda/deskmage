//! Live speech-to-speech model sessions: the Tier 4 voice brain.
//!
//! A [`LiveBackend`] opens a [`LiveSession`]: a task that owns the
//! provider's WebSocket and speaks one provider-neutral language.
//!
//! * In ([`ClientMsg`]): microphone audio at [`INPUT_RATE`], screen frames
//!   (JPEG), typed text, tool results with masked screenshots attached,
//!   and barge-in.
//! * Out ([`LiveEvent`]): the model's voice at [`OUTPUT_RATE`],
//!   transcripts both ways, tool calls and their cancellations, turn
//!   boundaries and token usage.
//!
//! Reconnecting is the session's business. Gemini's session resumption
//! (on `goAway`, a dropped connection, or a long idle) never surfaces as
//! anything but a [`LiveEvent::Reconnected`].
//!
//! * [`gemini`]: `gemini-4-live` over `BidiGenerateContent` (`v1beta`).
//! * [`openai`]: `gpt-realtime-2.1` over the Realtime API.
//! * `mock` (tests and the `testkit` feature): local WebSocket servers
//!   that script both protocols, so every behavior here is tested
//!   without a key or a network.
//!
//! Keys travel only in request headers (flagged sensitive), never in a
//! URL, and plain `ws://` is refused unless the host is this machine.

use std::fmt;
use std::future::Future;
use std::pin::Pin;

use deskmage_core::endpoint::WordTiming;
use serde_json::Value;
use thiserror::Error;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::planner::http::Redact;

pub mod gemini;
#[cfg(any(test, feature = "testkit"))]
pub mod mock;
pub mod openai;
mod ws;

/// Microphone audio every session takes: 16 kHz mono PCM16 (a backend
/// that needs another rate resamples it).
pub const INPUT_RATE: u32 = deskmage_core::audio::VAD_RATE;
/// The models' voice: 24 kHz mono PCM16.
pub const OUTPUT_RATE: u32 = deskmage_core::audio::MODEL_OUTPUT_RATE;

/// A function the model may call.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    /// JSON Schema of the arguments.
    pub parameters: Value,
    /// The model keeps talking while the call runs (Gemini
    /// `NON_BLOCKING`); its result arrives later as a tool response.
    pub non_blocking: bool,
}

/// What a session is set up with.
#[derive(Clone, Debug, Default)]
pub struct LiveSetup {
    pub instructions: String,
    pub tools: Vec<ToolSpec>,
    /// A provider voice name; `None` for its default.
    pub voice: Option<String>,
}

/// A call the model made.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub args: Value,
}

/// When the model takes up a non-blocking call's result (Gemini, at the
/// `MINIMAL` thinking level; above it, the model decides).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Scheduling {
    /// Now, interrupting what it is saying.
    Interrupt,
    /// Once it is done speaking.
    #[default]
    WhenIdle,
    /// Into its context, without a reply.
    Silent,
}

/// An image sent along (a masked screenshot or screen frame).
#[derive(Clone, PartialEq)]
pub struct Attachment {
    /// Unique within a tool result; the result refers to it by this name.
    pub name: String,
    pub mime: String,
    pub data: Vec<u8>,
}

impl Attachment {
    pub fn jpeg(name: impl Into<String>, data: Vec<u8>) -> Self {
        Attachment {
            name: name.into(),
            mime: "image/jpeg".into(),
            data,
        }
    }
}

impl fmt::Debug for Attachment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Attachment({:?}, {}, {} bytes)",
            self.name,
            self.mime,
            self.data.len()
        )
    }
}

/// The answer to a [`ToolCall`].
#[derive(Clone, Debug, PartialEq)]
pub struct ToolResult {
    pub id: String,
    pub name: String,
    /// The outcome, and the post-action state the model should see (such
    /// as the accessibility snapshot).
    pub response: Value,
    /// Post-action masked screenshots.
    pub attachments: Vec<Attachment>,
    /// More results for this call will follow.
    pub will_continue: bool,
    pub scheduling: Scheduling,
}

/// From the client to the session.
#[derive(Clone, Debug, PartialEq)]
pub enum ClientMsg {
    /// Microphone samples at [`INPUT_RATE`].
    Audio(Vec<i16>),
    /// The microphone paused (no audio for a while).
    AudioEnd,
    /// A screen frame (JPEG). Sessions pace frames to what the provider
    /// takes and drop the rest.
    Video(Vec<u8>),
    /// A typed user message.
    Text(String),
    ToolResult(ToolResult),
    /// Barge-in: stop the current reply. `played_ms`: how much of it the
    /// user heard, so the model's memory of the reply can be cut there.
    Interrupt {
        played_ms: Option<u32>,
    },
    /// With client-side activity detection: the user started / stopped
    /// speaking.
    ActivityStart,
    ActivityEnd,
    /// End the session cleanly.
    Close,
}

/// The model's activity (Gemini `interactionStatus`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InteractionStatus {
    InProgress,
    Idle,
}

/// Tokens used, as the provider reports them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// Input tokens served from the provider's prefix cache.
    pub cached_tokens: u64,
    pub total_tokens: u64,
}

/// From the session to the client.
#[derive(Clone, Debug, PartialEq)]
pub enum LiveEvent {
    /// Set up and listening.
    Ready,
    /// The model's voice at [`OUTPUT_RATE`]. `turn` numbers the model's
    /// replies (for playback bookkeeping and barge-in).
    Audio {
        turn: u64,
        pcm: Vec<i16>,
    },
    /// What the user said. Settled text (`interim: false`) follows the
    /// settled text before it. Interim text is the current guess at the
    /// words after that, and replaces the previous guess. `words` are the
    /// words of `text` with their times, from a recognizer that gives them
    /// (on the clock of [`WordTiming`]), and empty otherwise: the live
    /// speech-to-speech APIs give none.
    ///
    /// Pieces join as given, so a piece that starts a new word starts with
    /// a space: Gemini's carry their own, even within a word (`" Ho"`,
    /// `"w"`), and a transcript of a whole stretch of speech (OpenAI's) is
    /// given one.
    InputTranscript {
        text: String,
        interim: bool,
        words: Vec<WordTiming>,
    },
    /// What the model is saying.
    OutputTranscript {
        turn: u64,
        text: String,
    },
    ToolCall(ToolCall),
    /// Calls the model gave up on (the user spoke over it): their actions
    /// should stop, and their results are not wanted.
    ToolCancelled {
        ids: Vec<String>,
    },
    /// The provider's voice detection heard the user start / stop.
    SpeechStarted,
    SpeechStopped,
    /// The provider cut its reply short (the user spoke).
    Interrupted,
    /// The model finished generating this turn (audio may still arrive).
    GenerationComplete,
    TurnComplete,
    Status(InteractionStatus),
    Usage(Usage),
    /// A new connection took over; `resumed`: with the conversation so far.
    Reconnected {
        resumed: bool,
    },
    /// Closed while idle (to stay under the provider's idle limit); the
    /// next input reconnects.
    Dormant,
    /// A provider error the session survives.
    Error {
        message: String,
    },
    /// The session ended.
    Closed {
        code: Option<u16>,
        reason: String,
    },
}

/// Why a session could not start or went on.
#[derive(Debug, Error)]
pub enum LiveError {
    #[error("live configuration: {0}")]
    Config(String),
    #[error("connecting to the model: {0}")]
    Connect(String),
    #[error("the model service refused the connection (HTTP {status}): {body}")]
    Rejected { status: u16, body: String },
    #[error("timed out {0}")]
    Timeout(&'static str),
    #[error("the live session setup failed: {0}")]
    Setup(String),
    #[error("the live connection closed ({code}): {reason}")]
    Closed { code: u16, reason: String },
    #[error("unexpected message from the model service: {0}")]
    Protocol(String),
    #[error("the live session has ended")]
    Ended,
}

/// Sends to a session. Cheap to clone.
#[derive(Clone, Debug)]
pub struct LiveSender(mpsc::Sender<ClientMsg>);

impl LiveSender {
    pub async fn send(&self, m: ClientMsg) -> Result<(), LiveError> {
        self.0.send(m).await.map_err(|_| LiveError::Ended)
    }

    /// Without waiting: `false` if the session is gone or backed up (for
    /// audio from a capture thread, which must not block).
    pub fn try_send(&self, m: ClientMsg) -> bool {
        self.0.try_send(m).is_ok()
    }
}

/// Where a session's events go. What a server said in an event (an error,
/// a close reason) has the key taken out first: a server may quote it,
/// and events reach the session's user and logs.
#[derive(Clone)]
pub(crate) struct EventTx {
    tx: mpsc::Sender<LiveEvent>,
    redact: Redact,
}

impl EventTx {
    pub(crate) async fn send(&self, e: LiveEvent) -> Result<(), mpsc::error::SendError<LiveEvent>> {
        self.tx.send(self.redact.event(e)).await
    }
}

impl Redact {
    /// `e`, with the key taken out of what a server said in it.
    pub(crate) fn event(&self, e: LiveEvent) -> LiveEvent {
        match e {
            LiveEvent::Error { message } => LiveEvent::Error {
                message: self.text(message),
            },
            LiveEvent::Closed { code, reason } => LiveEvent::Closed {
                code,
                reason: self.text(reason),
            },
            e => e,
        }
    }

    /// `e`, with the key taken out of its message.
    pub(crate) fn live(&self, e: LiveError) -> LiveError {
        match e {
            LiveError::Config(m) => LiveError::Config(self.text(m)),
            LiveError::Connect(m) => LiveError::Connect(self.text(m)),
            LiveError::Rejected { status, body } => LiveError::Rejected {
                status,
                body: self.text(body),
            },
            LiveError::Setup(m) => LiveError::Setup(self.text(m)),
            LiveError::Closed { code, reason } => LiveError::Closed {
                code,
                reason: self.text(reason),
            },
            LiveError::Protocol(m) => LiveError::Protocol(self.text(m)),
            e @ (LiveError::Timeout(_) | LiveError::Ended) => e,
        }
    }
}

/// A running session. Dropping it ends the session.
pub struct LiveSession {
    pub tx: LiveSender,
    pub events: mpsc::Receiver<LiveEvent>,
    task: JoinHandle<()>,
}

impl LiveSession {
    /// The session's task, sending its events through `redact`.
    fn spawn(
        redact: Redact,
        run: impl FnOnce(mpsc::Receiver<ClientMsg>, EventTx) -> SessionTask,
    ) -> LiveSession {
        let (tx, cmds) = mpsc::channel(256);
        let (ev, events) = mpsc::channel(1024);
        let task = tokio::spawn(run(cmds, EventTx { tx: ev, redact }));
        LiveSession {
            tx: LiveSender(tx),
            events,
            task,
        }
    }

    /// End cleanly: close the connection and wait for the session to wind
    /// down (bounded).
    pub async fn close(mut self) {
        let _ = self.tx.send(ClientMsg::Close).await;
        let task = &mut self.task;
        let _ = tokio::time::timeout(std::time::Duration::from_secs(5), task).await;
    }
}

impl Drop for LiveSession {
    fn drop(&mut self) {
        self.task.abort();
    }
}

type SessionTask = Pin<Box<dyn Future<Output = ()> + Send>>;

/// A live model provider.
pub trait LiveBackend: Send + Sync {
    fn name(&self) -> &'static str;

    /// Connect and set up a session; resolves once the model is ready.
    fn connect<'a>(
        &'a self,
        setup: &'a LiveSetup,
    ) -> Pin<Box<dyn Future<Output = Result<LiveSession, LiveError>> + Send + 'a>>;
}

/// Little-endian PCM16 bytes, for the wire.
pub(crate) fn pcm_bytes(samples: &[i16]) -> Vec<u8> {
    samples.iter().flat_map(|s| s.to_le_bytes()).collect()
}

/// Samples from little-endian PCM16 bytes (a trailing odd byte is
/// dropped).
pub(crate) fn pcm_samples(bytes: &[u8]) -> Vec<i16> {
    let (pairs, _) = bytes.as_chunks::<2>();
    pairs.iter().map(|b| i16::from_le_bytes(*b)).collect()
}

pub(crate) fn b64(data: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(data)
}

pub(crate) fn unb64(s: &str) -> Result<Vec<u8>, LiveError> {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD
        .decode(s)
        .map_err(|e| LiveError::Protocol(format!("bad base64: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pcm_round_trips_little_endian() {
        let s = [0i16, 1, -1, i16::MAX, i16::MIN, 0x1234];
        let b = pcm_bytes(&s);
        assert_eq!(&b[10..], &[0x34, 0x12]);
        assert_eq!(pcm_samples(&b), s);
        assert_eq!(pcm_samples(&[1, 0, 9]), [1], "a stray byte is dropped");
        assert_eq!(unb64(&b64(&b)).unwrap(), b);
    }

    #[test]
    fn attachments_print_their_size_not_their_bytes() {
        let a = Attachment::jpeg("screen.jpg", vec![0xFF; 2048]);
        assert_eq!(
            format!("{a:?}"),
            "Attachment(\"screen.jpg\", image/jpeg, 2048 bytes)"
        );
    }
}
