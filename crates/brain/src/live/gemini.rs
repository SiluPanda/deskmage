//! `gemini-4-live` over the Live API's `BidiGenerateContent` WebSocket
//! (`v1beta`).
//!
//! * **Setup.** Spoken replies only (`AUDIO`; text comes from the output
//!   transcription) and transcription of both sides. Thinking is
//!   `MINIMAL` by default; `LOW` is for background reasoning sessions.
//!   Tools are declared `NON_BLOCKING` when they may run while the model
//!   talks. Proactive video sees every frame
//!   (`TURN_INCLUDES_AUDIO_ACTIVITY_AND_ALL_VIDEO`). A sliding window
//!   compresses the context at 25k tokens, and resumption handles are
//!   requested.
//! * **Tool results** carry the post-action masked screenshots as inline
//!   `parts`, which the response object refers to by name. Frames pushed
//!   on the video stream during a call do not reliably reach the tool
//!   turn. A result for a call the model cancelled is never sent.
//!   `scheduling` goes only with `MINIMAL` thinking; above it, the model
//!   schedules results itself, and `interactionStatus` reports it.
//! * **Staying connected.** On `goAway` the session moves to a new
//!   connection with the latest resumption handle, between turns or when
//!   time runs short. A dropped connection resumes the same way. The
//!   service closes clients that are quiet for 120 s, so a session quiet
//!   for [`GeminiConfig::idle_close`] closes itself cleanly and resumes
//!   on the next input. Input is what goes on the wire: a frame too soon
//!   after the last, a result nobody waits for, or an interrupt the
//!   service detects for itself is none.
//! * **Barge-in.** The service's own voice detection interrupts a reply
//!   (`interrupted`). A local interrupt (the endpointer, or Esc)
//!   additionally drops the rest of the current reply. With client-side
//!   activity detection it is sent as `activityStart`.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use opendive_core::secret::Secret;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message;

use super::ws::{self, Incoming, Ws, close_of, close_ws, json_of};
use super::{
    ClientMsg, EventTx, InteractionStatus, LiveBackend, LiveError, LiveEvent, LiveSession,
    LiveSetup, Scheduling, ToolCall, ToolResult, Usage, b64, pcm_bytes, pcm_samples, unb64,
};
use crate::planner::http::Redact;

pub const DEFAULT_URL: &str = "wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent";
pub const DEFAULT_MODEL: &str = "models/gemini-4-live";

/// How far ahead of a `goAway` deadline the move happens even mid-turn.
const GO_AWAY_MARGIN: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ThinkingLevel {
    #[default]
    Minimal,
    Low,
    Medium,
    High,
}

impl ThinkingLevel {
    fn wire(self) -> &'static str {
        match self {
            ThinkingLevel::Minimal => "MINIMAL",
            ThinkingLevel::Low => "LOW",
            ThinkingLevel::Medium => "MEDIUM",
            ThinkingLevel::High => "HIGH",
        }
    }
}

/// What a user turn includes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TurnCoverage {
    OnlyActivity,
    AllInput,
    #[default]
    AudioActivityAndAllVideo,
}

impl TurnCoverage {
    fn wire(self) -> &'static str {
        match self {
            TurnCoverage::OnlyActivity => "TURN_INCLUDES_ONLY_ACTIVITY",
            TurnCoverage::AllInput => "TURN_INCLUDES_ALL_INPUT",
            TurnCoverage::AudioActivityAndAllVideo => "TURN_INCLUDES_AUDIO_ACTIVITY_AND_ALL_VIDEO",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sensitivity {
    Low,
    High,
}

/// Who detects the user's speech.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActivityDetection {
    /// The service, which also interrupts replies when the user speaks.
    /// `None` leaves a setting at the service's default.
    Server {
        start: Option<Sensitivity>,
        end: Option<Sensitivity>,
        prefix_padding_ms: Option<u32>,
        silence_ms: Option<u32>,
    },
    /// The client, with [`ClientMsg::ActivityStart`] / `ActivityEnd`.
    Client,
}

impl Default for ActivityDetection {
    fn default() -> Self {
        ActivityDetection::Server {
            start: None,
            end: None,
            prefix_padding_ms: None,
            silence_ms: None,
        }
    }
}

/// Sliding-window context compression.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Compression {
    /// Compress once the context reaches this many tokens.
    pub trigger_tokens: u64,
    /// Down to this many.
    pub target_tokens: u64,
}

impl Default for Compression {
    /// Every turn re-bills the whole context: compressing at 25k instead
    /// of 40k cut a 14-step task from 212k to 132k input tokens with the
    /// same quality (PLAN.md §1.4).
    fn default() -> Self {
        Compression {
            trigger_tokens: 25_000,
            target_tokens: 12_500,
        }
    }
}

#[derive(Clone, Debug)]
pub struct GeminiConfig {
    pub url: String,
    pub model: String,
    pub key: Secret,
    pub thinking: ThinkingLevel,
    pub activity: ActivityDetection,
    pub turn_coverage: TurnCoverage,
    pub proactive_video: bool,
    pub compression: Option<Compression>,
    /// Close a connection the client has been quiet on for this long (the
    /// service drops quiet clients at 120 s); the next input resumes.
    pub idle_close: Duration,
    pub connect_timeout: Duration,
    /// Frames closer together than this are dropped (1 fps).
    pub min_frame_interval: Duration,
    /// Reconnection attempts before the session gives up.
    pub max_reconnects: u32,
}

impl GeminiConfig {
    pub fn new(key: Secret) -> Self {
        GeminiConfig {
            url: DEFAULT_URL.into(),
            model: DEFAULT_MODEL.into(),
            key,
            thinking: ThinkingLevel::Minimal,
            activity: ActivityDetection::default(),
            turn_coverage: TurnCoverage::default(),
            proactive_video: true,
            compression: Some(Compression::default()),
            idle_close: Duration::from_secs(100),
            connect_timeout: Duration::from_secs(10),
            min_frame_interval: Duration::from_secs(1),
            max_reconnects: 3,
        }
    }

    fn validate(&self) -> Result<(), LiveError> {
        if self.proactive_video && self.turn_coverage == TurnCoverage::OnlyActivity {
            return Err(LiveError::Config(
                "proactive video needs turns that include all video \
                 (TURN_INCLUDES_AUDIO_ACTIVITY_AND_ALL_VIDEO or TURN_INCLUDES_ALL_INPUT)"
                    .into(),
            ));
        }
        if let Some(c) = self.compression
            && c.target_tokens >= c.trigger_tokens
        {
            return Err(LiveError::Config(
                "context compression must target fewer tokens than trigger it".into(),
            ));
        }
        if self.idle_close >= Duration::from_secs(120) {
            return Err(LiveError::Config(
                "the idle close must come before the service's 120 s limit".into(),
            ));
        }
        // TLS, or this machine, and no key in the URL: checked now, before
        // anything is set up.
        ws::checked_url(&self.url)?;
        Ok(())
    }
}

/// The `gemini-4-live` backend.
pub struct GeminiLive {
    cfg: Arc<GeminiConfig>,
}

impl GeminiLive {
    pub fn new(cfg: GeminiConfig) -> Result<Self, LiveError> {
        cfg.validate()?;
        Ok(GeminiLive { cfg: Arc::new(cfg) })
    }
}

impl LiveBackend for GeminiLive {
    fn name(&self) -> &'static str {
        "gemini-live"
    }

    fn connect<'a>(
        &'a self,
        setup: &'a LiveSetup,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<LiveSession, LiveError>> + Send + 'a>,
    > {
        Box::pin(async move {
            let setup = Arc::new(setup.clone());
            let (ws, early) = open(&self.cfg, &setup, None).await?;
            let cfg = self.cfg.clone();
            let redact = Redact::new(Some(&cfg.key));
            Ok(LiveSession::spawn(redact, move |cmds, ev| {
                Box::pin(Actor::new(cfg, setup, ev).run(ws, early, cmds))
            }))
        })
    }
}

/// The `setup` message.
fn setup_message(cfg: &GeminiConfig, setup: &LiveSetup, handle: Option<&str>) -> Value {
    let mut generation = json!({
        "responseModalities": ["AUDIO"],
        "thinkingConfig": { "thinkingLevel": cfg.thinking.wire() },
    });
    if let Some(v) = &setup.voice {
        generation["speechConfig"] =
            json!({ "voiceConfig": { "prebuiltVoiceConfig": { "voiceName": v } } });
    }
    let detection = match cfg.activity {
        ActivityDetection::Client => json!({ "disabled": true }),
        ActivityDetection::Server {
            start,
            end,
            prefix_padding_ms,
            silence_ms,
        } => {
            let mut d = json!({ "disabled": false });
            if let Some(s) = start {
                d["startOfSpeechSensitivity"] = json!(match s {
                    Sensitivity::Low => "START_SENSITIVITY_LOW",
                    Sensitivity::High => "START_SENSITIVITY_HIGH",
                });
            }
            if let Some(s) = end {
                d["endOfSpeechSensitivity"] = json!(match s {
                    Sensitivity::Low => "END_SENSITIVITY_LOW",
                    Sensitivity::High => "END_SENSITIVITY_HIGH",
                });
            }
            if let Some(ms) = prefix_padding_ms {
                d["prefixPaddingMs"] = json!(ms);
            }
            if let Some(ms) = silence_ms {
                d["silenceDurationMs"] = json!(ms);
            }
            d
        }
    };
    let mut s = json!({
        "model": cfg.model,
        "generationConfig": generation,
        "systemInstruction": { "parts": [{ "text": setup.instructions }] },
        "realtimeInputConfig": {
            "automaticActivityDetection": detection,
            "activityHandling": "START_OF_ACTIVITY_INTERRUPTS",
            "turnCoverage": cfg.turn_coverage.wire(),
        },
        "sessionResumption": match handle {
            Some(h) => json!({ "handle": h }),
            None => json!({}),
        },
        "inputAudioTranscription": {},
        "outputAudioTranscription": {},
    });
    if !setup.tools.is_empty() {
        let decls: Vec<Value> = setup
            .tools
            .iter()
            .map(|t| {
                let mut d = json!({
                    "name": t.name,
                    "description": t.description,
                    "parameters": t.parameters,
                });
                if t.non_blocking {
                    d["behavior"] = json!("NON_BLOCKING");
                }
                d
            })
            .collect();
        s["tools"] = json!([{ "functionDeclarations": decls }]);
    }
    if let Some(c) = cfg.compression {
        // int64 fields travel as strings.
        s["contextWindowCompression"] = json!({
            "triggerTokens": c.trigger_tokens.to_string(),
            "slidingWindow": { "targetTokens": c.target_tokens.to_string() },
        });
    }
    if cfg.proactive_video {
        // Proactive audio is always on (and may not be set).
        s["proactivity"] = json!({ "proactiveVideo": true });
    }
    json!({ "setup": s })
}

/// A `toolResponse` for one result.
fn tool_response(r: &ToolResult, scheduled: bool) -> Value {
    let mut response = match &r.response {
        Value::Object(_) => r.response.clone(),
        other => json!({ "result": other }),
    };
    match r.attachments.as_slice() {
        [] => {}
        [one] => response["image"] = json!({ "$ref": one.name }),
        many => {
            response["images"] = many.iter().map(|a| json!({ "$ref": a.name })).collect();
        }
    }
    let mut fr = json!({ "id": r.id, "name": r.name, "response": response });
    if !r.attachments.is_empty() {
        fr["parts"] = r
            .attachments
            .iter()
            .map(|a| {
                json!({ "inlineData": {
                    "mimeType": a.mime, "data": b64(&a.data), "displayName": a.name,
                } })
            })
            .collect();
    }
    if r.will_continue {
        fr["willContinue"] = json!(true);
    }
    if scheduled {
        fr["scheduling"] = json!(match r.scheduling {
            Scheduling::Interrupt => "INTERRUPT",
            Scheduling::WhenIdle => "WHEN_IDLE",
            Scheduling::Silent => "SILENT",
        });
    }
    json!({ "toolResponse": { "functionResponses": [fr] } })
}

/// One thing a server message says.
#[derive(Debug, PartialEq)]
enum Inbound {
    SetupComplete,
    Audio(Vec<i16>),
    InputTranscript {
        text: String,
        interim: bool,
    },
    OutputTranscript(String),
    Interrupted,
    GenerationComplete,
    TurnComplete,
    Status(InteractionStatus),
    ToolCalls(Vec<ToolCall>),
    ToolCancel(Vec<String>),
    GoAway(Duration),
    Resumption {
        handle: Option<String>,
        resumable: bool,
    },
    Usage(Usage),
}

/// `"50s"`, `"1.5s"`: a protobuf Duration.
fn duration(s: &str) -> Option<Duration> {
    let secs: f64 = s.strip_suffix('s')?.parse().ok()?;
    (secs.is_finite() && secs >= 0.0).then(|| Duration::from_secs_f64(secs))
}

/// What a server message says, in order.
fn parse(v: &Value) -> Result<Vec<Inbound>, LiveError> {
    let mut out = Vec::new();
    if v.get("setupComplete").is_some() {
        out.push(Inbound::SetupComplete);
    }
    if let Some(c) = v.get("serverContent") {
        if let Some(t) = c["inputTranscription"]["text"].as_str() {
            out.push(Inbound::InputTranscript {
                text: t.to_string(),
                interim: false,
            });
        }
        if let Some(t) = c["interimInputTranscription"]["text"].as_str() {
            out.push(Inbound::InputTranscript {
                text: t.to_string(),
                interim: true,
            });
        }
        for part in c["modelTurn"]["parts"].as_array().into_iter().flatten() {
            let data = &part["inlineData"];
            if data["mimeType"]
                .as_str()
                .is_some_and(|m| m.starts_with("audio/pcm"))
                && let Some(b) = data["data"].as_str()
            {
                out.push(Inbound::Audio(pcm_samples(&unb64(b)?)));
            }
        }
        if let Some(t) = c["outputTranscription"]["text"].as_str() {
            out.push(Inbound::OutputTranscript(t.to_string()));
        }
        match c["interactionStatus"].as_str() {
            Some("IN_PROGRESS") => out.push(Inbound::Status(InteractionStatus::InProgress)),
            Some("IDLE") => out.push(Inbound::Status(InteractionStatus::Idle)),
            _ => {}
        }
        if c["interrupted"] == true {
            out.push(Inbound::Interrupted);
        }
        if c["generationComplete"] == true {
            out.push(Inbound::GenerationComplete);
        }
        if c["turnComplete"] == true {
            out.push(Inbound::TurnComplete);
        }
    }
    if let Some(calls) = v["toolCall"]["functionCalls"].as_array() {
        let calls = calls
            .iter()
            .map(|c| {
                Ok(ToolCall {
                    id: c["id"]
                        .as_str()
                        .ok_or_else(|| LiveError::Protocol("a function call without an id".into()))?
                        .to_string(),
                    name: c["name"].as_str().unwrap_or_default().to_string(),
                    args: c.get("args").cloned().unwrap_or_else(|| json!({})),
                })
            })
            .collect::<Result<Vec<_>, LiveError>>()?;
        out.push(Inbound::ToolCalls(calls));
    }
    if let Some(ids) = v["toolCallCancellation"]["ids"].as_array() {
        out.push(Inbound::ToolCancel(
            ids.iter()
                .filter_map(|i| i.as_str().map(str::to_string))
                .collect(),
        ));
    }
    if let Some(g) = v.get("goAway") {
        let left = g["timeLeft"]
            .as_str()
            .and_then(duration)
            .unwrap_or_default();
        out.push(Inbound::GoAway(left));
    }
    if let Some(u) = v.get("sessionResumptionUpdate") {
        out.push(Inbound::Resumption {
            handle: u["newHandle"]
                .as_str()
                .filter(|h| !h.is_empty())
                .map(str::to_string),
            resumable: u["resumable"] == true,
        });
    }
    if let Some(u) = v.get("usageMetadata") {
        let n = |k: &str| u[k].as_u64().unwrap_or(0);
        out.push(Inbound::Usage(Usage {
            input_tokens: n("promptTokenCount"),
            output_tokens: n("responseTokenCount"),
            cached_tokens: n("cachedContentTokenCount"),
            total_tokens: n("totalTokenCount"),
        }));
    }
    Ok(out)
}

/// Close codes after which reconnecting cannot help: a bad request or
/// payload, or a policy refusal (a bad key, quota).
fn is_fatal(code: u16) -> bool {
    matches!(code, 1003 | 1007 | 1008)
}

/// The most messages, and bytes, taken before `setupComplete`.
const MAX_EARLY: usize = 64;
const MAX_EARLY_BYTES: usize = 16 << 20;

/// Connect, set up (resuming `handle` if given) and wait for
/// `setupComplete`. Messages that came before it, and its own, are
/// returned. The key is taken out of every error.
async fn open(
    cfg: &GeminiConfig,
    setup: &LiveSetup,
    handle: Option<&str>,
) -> Result<(Ws, Vec<Value>), LiveError> {
    let redact = Redact::new(Some(&cfg.key));
    open_as(cfg, setup, handle, &redact)
        .await
        .map_err(|e| redact.live(e))
}

async fn open_as(
    cfg: &GeminiConfig,
    setup: &LiveSetup,
    handle: Option<&str>,
    redact: &Redact,
) -> Result<(Ws, Vec<Value>), LiveError> {
    let key = ws::secret_header("", &cfg.key)?;
    let mut ws = ws::connect(
        &cfg.url,
        vec![("x-goog-api-key", key)],
        cfg.connect_timeout,
        redact,
    )
    .await?;
    ws.send(Message::text(setup_message(cfg, setup, handle).to_string()))
        .await
        .map_err(|e| LiveError::Connect(e.to_string()))?;
    let mut early = Vec::new();
    let mut early_bytes = 0;
    let wait = async {
        loop {
            match ws.next().await {
                Some(Ok(Message::Close(f))) => {
                    let (code, reason) = close_of(f);
                    return Err(LiveError::Closed { code, reason });
                }
                Some(Ok(m)) => match json_of(&m) {
                    // Kept for what else the message carries (its usage,
                    // say), which the session reads like any other.
                    Some(Ok(v)) if v.get("setupComplete").is_some() => {
                        early.push(v);
                        return Ok(());
                    }
                    Some(Ok(v)) => {
                        early_bytes += m.len();
                        if early.len() == MAX_EARLY || early_bytes > MAX_EARLY_BYTES {
                            return Err(LiveError::Protocol(format!(
                                "more than {MAX_EARLY} messages or {MAX_EARLY_BYTES} bytes before \
                                 the setup completed"
                            )));
                        }
                        early.push(v);
                    }
                    Some(Err(e)) => return Err(e),
                    None => {}
                },
                Some(Err(e)) => return Err(LiveError::Connect(e.to_string())),
                None => {
                    return Err(LiveError::Closed {
                        code: 1006,
                        reason: "closed during setup".into(),
                    });
                }
            }
        }
    };
    tokio::time::timeout(cfg.connect_timeout, wait)
        .await
        .map_err(|_| LiveError::Timeout("waiting for the live session setup"))??;
    Ok((ws, early))
}

async fn recv(conn: &mut Option<Ws>) -> Incoming {
    match conn {
        Some(ws) => ws::recv(ws).await,
        None => std::future::pending().await,
    }
}

struct Actor {
    cfg: Arc<GeminiConfig>,
    setup: Arc<LiveSetup>,
    ev: EventTx,
    /// The latest resumable session handle.
    handle: Option<String>,
    /// Calls awaiting a result.
    pending: HashSet<String>,
    /// The model's replies so far, and whether one is under way.
    turn: u64,
    in_turn: bool,
    /// Drop the rest of the current reply (a local interrupt).
    hushed: bool,
    /// Move to a new connection by then (`goAway`).
    go_away: Option<Instant>,
    last_input: Instant,
    last_frame: Option<Instant>,
}

impl Actor {
    fn new(cfg: Arc<GeminiConfig>, setup: Arc<LiveSetup>, ev: EventTx) -> Self {
        Actor {
            cfg,
            setup,
            ev,
            handle: None,
            pending: HashSet::new(),
            turn: 0,
            in_turn: false,
            hushed: false,
            go_away: None,
            last_input: Instant::now(),
            last_frame: None,
        }
    }

    async fn emit(&self, e: LiveEvent) {
        let _ = self.ev.send(e).await;
    }

    async fn run(mut self, ws: Ws, early: Vec<Value>, mut cmds: mpsc::Receiver<ClientMsg>) {
        let mut conn = Some(ws);
        self.emit(LiveEvent::Ready).await;
        for v in early {
            self.on_message(v).await;
        }
        loop {
            if let Some(by) = self.go_away
                && (!self.in_turn || Instant::now() + GO_AWAY_MARGIN >= by)
            {
                conn = self
                    .reconnect(conn.take(), "the service asked to move")
                    .await;
                if conn.is_none() {
                    return;
                }
            }
            let idle_at = self.last_input + self.cfg.idle_close;
            let can_idle = conn.is_some() && !self.in_turn;
            let move_at = self
                .go_away
                .map(|t| t.checked_sub(GO_AWAY_MARGIN).unwrap_or(t));
            tokio::select! {
                cmd = cmds.recv() => {
                    let cmd = match cmd {
                        None | Some(ClientMsg::Close) => {
                            let why = if cmd.is_none() { "the client went away" } else { "closed by the client" };
                            if let Some(mut ws) = conn.take() {
                                close_ws(&mut ws, why).await;
                            }
                            self.emit(LiveEvent::Closed { code: Some(1000), reason: why.into() }).await;
                            return;
                        }
                        Some(c) => c,
                    };
                    // Only what goes on the wire is input: what never
                    // does neither keeps a connection open (the service
                    // would still find it quiet) nor wakes one closed.
                    let now = Instant::now();
                    if self.sends(&cmd, now) {
                        self.last_input = now;
                        if conn.is_none() {
                            conn = self.reconnect(None, "input after an idle close").await;
                            if conn.is_none() {
                                return;
                            }
                        }
                    }
                    if let Some(msg) = self.encode(cmd, now) {
                        let m = Message::text(msg.to_string());
                        let sent = match conn.as_mut() {
                            Some(ws) => ws.send(m.clone()).await.is_ok(),
                            None => false,
                        };
                        if !sent {
                            // Once more, on a new connection.
                            conn = self.reconnect(conn.take(), "sending failed").await;
                            let Some(ws) = conn.as_mut() else { return };
                            let _ = ws.send(m).await;
                        }
                    }
                }
                inc = recv(&mut conn), if conn.is_some() => match inc {
                    Incoming::Msg(v) => self.on_message(v).await,
                    Incoming::Bad(e) => self.emit(LiveEvent::Error { message: e.to_string() }).await,
                    Incoming::Closed(code, reason) => {
                        drop(conn.take());
                        if is_fatal(code) {
                            self.emit(LiveEvent::Closed { code: Some(code), reason }).await;
                            return;
                        }
                        conn = self.reconnect(None, &format!("the connection closed ({code}) {reason}")).await;
                        if conn.is_none() {
                            return;
                        }
                    }
                },
                _ = tokio::time::sleep_until(move_at.unwrap_or(idle_at)), if move_at.is_some() => {}
                _ = tokio::time::sleep_until(idle_at), if can_idle && move_at.is_none() => {
                    if let Some(mut ws) = conn.take() {
                        close_ws(&mut ws, "idle").await;
                    }
                    self.emit(LiveEvent::Dormant).await;
                }
            }
        }
    }

    /// The wire message for a client message, or `None` to send nothing.
    /// Whether `cmd` goes on the wire at `now`: a frame sooner than
    /// [`GeminiConfig::min_frame_interval`] after the last, a result for a
    /// call the model no longer waits for (cancelled, or made in a
    /// conversation that ended), and an interrupt the service detects for
    /// itself do not.
    fn sends(&self, cmd: &ClientMsg, now: Instant) -> bool {
        match cmd {
            ClientMsg::Video(_) => self
                .last_frame
                .is_none_or(|t| now.duration_since(t) >= self.cfg.min_frame_interval),
            ClientMsg::ToolResult(r) => self.pending.contains(&r.id),
            ClientMsg::Interrupt { .. } => {
                matches!(self.cfg.activity, ActivityDetection::Client)
            }
            ClientMsg::Close => false,
            ClientMsg::Audio(_)
            | ClientMsg::AudioEnd
            | ClientMsg::Text(_)
            | ClientMsg::ActivityStart
            | ClientMsg::ActivityEnd => true,
        }
    }

    /// The message for `cmd`, if it [`sends`](Self::sends) one at `now`.
    fn encode(&mut self, cmd: ClientMsg, now: Instant) -> Option<Value> {
        if let ClientMsg::Interrupt { .. } = cmd {
            // The rest of the turn is not wanted, whoever detects speech.
            self.hushed = self.in_turn;
        }
        if !self.sends(&cmd, now) {
            return None;
        }
        let input = |v: Value| Some(json!({ "realtimeInput": v }));
        match cmd {
            ClientMsg::Audio(s) => input(json!({ "audio": {
                "data": b64(&pcm_bytes(&s)),
                "mimeType": format!("audio/pcm;rate={}", super::INPUT_RATE),
            } })),
            ClientMsg::AudioEnd => input(json!({ "audioStreamEnd": true })),
            ClientMsg::Video(jpeg) => {
                self.last_frame = Some(now);
                input(json!({ "video": { "data": b64(&jpeg), "mimeType": "image/jpeg" } }))
            }
            ClientMsg::Text(t) => input(json!({ "text": t })),
            ClientMsg::ToolResult(r) => {
                if !r.will_continue {
                    self.pending.remove(&r.id);
                }
                let non_blocking = self
                    .setup
                    .tools
                    .iter()
                    .any(|t| t.name == r.name && t.non_blocking);
                let scheduled = non_blocking && self.cfg.thinking == ThinkingLevel::Minimal;
                Some(tool_response(&r, scheduled))
            }
            ClientMsg::Interrupt { .. } | ClientMsg::ActivityStart => {
                input(json!({ "activityStart": {} }))
            }
            ClientMsg::ActivityEnd => input(json!({ "activityEnd": {} })),
            ClientMsg::Close => None,
        }
    }

    fn start_turn(&mut self) {
        if !self.in_turn {
            self.in_turn = true;
            self.turn += 1;
        }
    }

    async fn on_message(&mut self, v: Value) {
        let items = match parse(&v) {
            Ok(i) => i,
            Err(e) => {
                self.emit(LiveEvent::Error {
                    message: e.to_string(),
                })
                .await;
                return;
            }
        };
        for item in items {
            match item {
                Inbound::SetupComplete => {}
                Inbound::Audio(pcm) => {
                    self.start_turn();
                    if !self.hushed && !pcm.is_empty() {
                        self.emit(LiveEvent::Audio {
                            turn: self.turn,
                            pcm,
                        })
                        .await;
                    }
                }
                Inbound::OutputTranscript(text) => {
                    self.start_turn();
                    if !self.hushed {
                        self.emit(LiveEvent::OutputTranscript {
                            turn: self.turn,
                            text,
                        })
                        .await;
                    }
                }
                Inbound::InputTranscript { text, interim } => {
                    self.emit(LiveEvent::InputTranscript {
                        text,
                        interim,
                        words: Vec::new(),
                    })
                    .await;
                }
                Inbound::Interrupted => {
                    self.in_turn = false;
                    self.hushed = false;
                    self.emit(LiveEvent::Interrupted).await;
                }
                Inbound::GenerationComplete => self.emit(LiveEvent::GenerationComplete).await,
                Inbound::TurnComplete => {
                    self.in_turn = false;
                    self.hushed = false;
                    self.emit(LiveEvent::TurnComplete).await;
                }
                Inbound::Status(s) => self.emit(LiveEvent::Status(s)).await,
                Inbound::ToolCalls(calls) => {
                    for c in calls {
                        self.pending.insert(c.id.clone());
                        self.emit(LiveEvent::ToolCall(c)).await;
                    }
                }
                Inbound::ToolCancel(ids) => {
                    for id in &ids {
                        self.pending.remove(id);
                    }
                    self.emit(LiveEvent::ToolCancelled { ids }).await;
                }
                Inbound::GoAway(left) => self.go_away = Some(Instant::now() + left),
                Inbound::Resumption { handle, resumable } => {
                    if resumable && let Some(h) = handle {
                        self.handle = Some(h);
                    }
                }
                Inbound::Usage(u) => self.emit(LiveEvent::Usage(u)).await,
            }
        }
    }

    /// Move to a new connection, resuming the conversation if there is a
    /// handle. `None` (after a `Closed` event) if it cannot.
    async fn reconnect(&mut self, old: Option<Ws>, why: &str) -> Option<Ws> {
        if let Some(mut ws) = old {
            close_ws(&mut ws, "moving to a new connection").await;
        }
        self.go_away = None;
        let mut attempt = 0;
        loop {
            match open(&self.cfg, &self.setup, self.handle.as_deref()).await {
                Ok((ws, early)) => {
                    let resumed = self.handle.is_some();
                    if !resumed {
                        // A new conversation: nothing in flight survives.
                        self.pending.clear();
                    }
                    self.in_turn = false;
                    self.hushed = false;
                    self.emit(LiveEvent::Reconnected { resumed }).await;
                    for v in early {
                        self.on_message(v).await;
                    }
                    return Some(ws);
                }
                Err(e) => {
                    attempt += 1;
                    let refused = match &e {
                        LiveError::Closed { code, .. } => is_fatal(*code),
                        // Client errors, except a timeout or rate limit.
                        LiveError::Rejected { status, .. } => {
                            (400..500).contains(status) && !matches!(status, 408 | 429)
                        }
                        LiveError::Config(_) => true,
                        _ => false,
                    };
                    if refused && self.handle.is_some() {
                        // The handle may have expired: start afresh next.
                        self.handle = None;
                    } else if refused || attempt > self.cfg.max_reconnects {
                        let reason = format!("{why}; reconnecting failed: {e}");
                        let code = match e {
                            LiveError::Closed { code, .. } => Some(code),
                            _ => None,
                        };
                        self.emit(LiveEvent::Closed { code, reason }).await;
                        return None;
                    }
                    let backoff = Duration::from_millis(250 << attempt.min(4));
                    tokio::time::sleep_until(Instant::now() + backoff).await;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
