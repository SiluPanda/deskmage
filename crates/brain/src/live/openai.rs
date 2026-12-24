//! `gpt-realtime-2.1` over the OpenAI Realtime API (WebSocket, GA event
//! names).
//!
//! * **Audio.** The service takes 24 kHz PCM16. Microphone audio arrives
//!   at [`INPUT_RATE`](super::INPUT_RATE) and is resampled here, with no
//!   seams between chunks.
//! * **Turns.** By default the service's voice detection ends turns,
//!   starts replies, and cuts a reply short when the user speaks.
//!   [`TurnDetection::Client`] leaves that to deskmage's endpointer, as
//!   `ActivityStart` / `ActivityEnd`.
//! * **Seeing the screen.** The Realtime API has no video stream. The
//!   latest frame is kept, and when the user starts speaking (or types),
//!   it goes into the conversation as an image ahead of their words. That
//!   costs no round trip before the reply.
//! * **Barge-in.** An interrupt cancels the reply if it is still running,
//!   and truncates the spoken item to what the user actually heard
//!   (`played_ms`), so the model remembers only that. The rest of the
//!   reply's audio is dropped.
//! * **Tool results** go in as a `function_call_output`, followed by the
//!   post-action screenshots as an image message. Then comes the next
//!   reply: at once with [`Scheduling::Interrupt`], after the current
//!   reply with `WhenIdle`, never with `Silent`. Partial results
//!   (`will_continue`) wait for the final one: a call takes exactly one
//!   output.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use deskmage_core::audio::{Resampler, f32_to_pcm16le};
use deskmage_core::secret::Secret;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

use super::ws::{self, Incoming, Ws, close_of, close_ws, json_of};
use super::{
    Attachment, ClientMsg, EventTx, LiveBackend, LiveError, LiveEvent, LiveSession, LiveSetup,
    Scheduling, ToolCall, ToolResult, Usage, b64, pcm_samples, unb64,
};
use crate::planner::http::Redact;

pub const DEFAULT_URL: &str = "wss://api.openai.com/v1/realtime";
pub const DEFAULT_MODEL: &str = "gpt-realtime-2.1";
/// The audio rate the service takes and sends.
pub const WIRE_RATE: u32 = deskmage_core::audio::OPENAI_INPUT_RATE;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Eagerness {
    Low,
    Medium,
    High,
    Auto,
}

/// Who decides that the user finished speaking.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TurnDetection {
    /// The service's voice detection. `None` leaves a setting at the
    /// service's default.
    ServerVad {
        threshold: Option<f32>,
        prefix_padding_ms: Option<u32>,
        silence_ms: Option<u32>,
    },
    /// The service's semantic end-of-turn detection.
    SemanticVad { eagerness: Option<Eagerness> },
    /// The client: `ActivityEnd` commits the turn and asks for a reply.
    Client,
}

impl Default for TurnDetection {
    fn default() -> Self {
        TurnDetection::ServerVad {
            threshold: None,
            prefix_padding_ms: None,
            silence_ms: None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct OpenAiConfig {
    pub url: String,
    pub model: String,
    pub key: Secret,
    pub turn_detection: TurnDetection,
    /// The model that transcribes the user (`None`: no transcript).
    pub transcription_model: Option<String>,
    /// The voice is already echo-cancelled and denoised on the device
    /// (VoiceProcessingIO), so the service's own noise reduction is off by
    /// default.
    pub noise_reduction: Option<&'static str>,
    pub max_output_tokens: Option<u32>,
    pub connect_timeout: Duration,
}

impl OpenAiConfig {
    pub fn new(key: Secret) -> Self {
        OpenAiConfig {
            url: DEFAULT_URL.into(),
            model: DEFAULT_MODEL.into(),
            key,
            turn_detection: TurnDetection::default(),
            transcription_model: Some("gpt-4o-transcribe".into()),
            noise_reduction: None,
            max_output_tokens: None,
            connect_timeout: Duration::from_secs(10),
        }
    }
}

/// The `gpt-realtime-2.1` backend.
pub struct OpenAiRealtime {
    cfg: Arc<OpenAiConfig>,
}

impl OpenAiRealtime {
    pub fn new(cfg: OpenAiConfig) -> Result<Self, LiveError> {
        if let Some(n) = cfg.noise_reduction
            && !matches!(n, "near_field" | "far_field")
        {
            return Err(LiveError::Config(format!(
                "noise reduction is near_field or far_field, not {n}"
            )));
        }
        // TLS, or this machine, and no key in the URL: checked now, before
        // anything is set up.
        ws::checked_url(&cfg.url)?;
        Ok(OpenAiRealtime { cfg: Arc::new(cfg) })
    }
}

impl LiveBackend for OpenAiRealtime {
    fn name(&self) -> &'static str {
        "openai-realtime"
    }

    fn connect<'a>(
        &'a self,
        setup: &'a LiveSetup,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<LiveSession, LiveError>> + Send + 'a>,
    > {
        Box::pin(async move {
            let redact = Redact::new(Some(&self.cfg.key));
            let ws = open(&self.cfg, setup, &redact)
                .await
                .map_err(|e| redact.live(e))?;
            let actor = Actor::new(self.cfg.clone());
            Ok(LiveSession::spawn(redact, move |cmds, ev| {
                Box::pin(actor.run(ws, cmds, ev))
            }))
        })
    }
}

fn session_update(cfg: &OpenAiConfig, setup: &LiveSetup) -> Value {
    let turn_detection = match cfg.turn_detection {
        TurnDetection::Client => Value::Null,
        TurnDetection::ServerVad {
            threshold,
            prefix_padding_ms,
            silence_ms,
        } => {
            let mut t = json!({ "type": "server_vad", "create_response": true, "interrupt_response": true });
            if let Some(v) = threshold {
                t["threshold"] = json!(v);
            }
            if let Some(v) = prefix_padding_ms {
                t["prefix_padding_ms"] = json!(v);
            }
            if let Some(v) = silence_ms {
                t["silence_duration_ms"] = json!(v);
            }
            t
        }
        TurnDetection::SemanticVad { eagerness } => {
            let mut t = json!({ "type": "semantic_vad", "create_response": true, "interrupt_response": true });
            if let Some(e) = eagerness {
                t["eagerness"] = json!(match e {
                    Eagerness::Low => "low",
                    Eagerness::Medium => "medium",
                    Eagerness::High => "high",
                    Eagerness::Auto => "auto",
                });
            }
            t
        }
    };
    let format = json!({ "type": "audio/pcm", "rate": WIRE_RATE });
    let mut input = json!({
        "format": format,
        "turn_detection": turn_detection,
        "noise_reduction": cfg.noise_reduction.map(|t| json!({ "type": t })),
    });
    if let Some(m) = &cfg.transcription_model {
        input["transcription"] = json!({ "model": m });
    }
    let mut output = json!({ "format": format });
    if let Some(v) = &setup.voice {
        output["voice"] = json!(v);
    }
    let mut s = json!({
        "type": "realtime",
        "instructions": setup.instructions,
        "output_modalities": ["audio"],
        "audio": { "input": input, "output": output },
    });
    if !setup.tools.is_empty() {
        s["tools"] = setup
            .tools
            .iter()
            .map(|t| {
                json!({ "type": "function", "name": t.name, "description": t.description,
                        "parameters": t.parameters })
            })
            .collect();
        s["tool_choice"] = json!("auto");
    }
    if let Some(n) = cfg.max_output_tokens {
        s["max_output_tokens"] = json!(n);
    }
    json!({ "type": "session.update", "session": s })
}

fn data_url(a: &Attachment) -> String {
    format!("data:{};base64,{}", a.mime, b64(&a.data))
}

fn image_item(images: &[&Attachment], caption: Option<String>) -> Value {
    let mut content: Vec<Value> = caption
        .into_iter()
        .map(|t| json!({ "type": "input_text", "text": t }))
        .collect();
    content.extend(
        images
            .iter()
            .map(|a| json!({ "type": "input_image", "image_url": data_url(a) })),
    );
    json!({ "type": "conversation.item.create",
            "item": { "type": "message", "role": "user", "content": content } })
}

/// Connect, wait for `session.created`, configure, and wait for
/// `session.updated`.
async fn open(cfg: &OpenAiConfig, setup: &LiveSetup, redact: &Redact) -> Result<Ws, LiveError> {
    let auth = ws::secret_header("Bearer ", &cfg.key)?;
    // The model is the URL's only query ([`ws::checked_url`]).
    let mut url =
        reqwest::Url::parse(&cfg.url).map_err(|e| LiveError::Config(format!("bad URL: {e}")))?;
    url.query_pairs_mut().append_pair("model", &cfg.model);
    let mut ws = ws::connect(
        url.as_str(),
        vec![("authorization", auth)],
        cfg.connect_timeout,
        redact,
    )
    .await?;
    let mut updated = false;
    let wait = async {
        loop {
            match ws.next().await {
                Some(Ok(Message::Close(f))) => {
                    let (code, reason) = close_of(f);
                    return Err(LiveError::Closed { code, reason });
                }
                Some(Ok(m)) => {
                    let Some(v) = json_of(&m) else { continue };
                    let v = v?;
                    match v["type"].as_str() {
                        Some("session.created") if !updated => {
                            updated = true;
                            ws.send(Message::text(session_update(cfg, setup).to_string()))
                                .await
                                .map_err(|e| LiveError::Connect(e.to_string()))?;
                        }
                        Some("session.updated") => return Ok(()),
                        Some("error") => {
                            return Err(LiveError::Setup(error_text(&v)));
                        }
                        _ => {}
                    }
                }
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
        .map_err(|_| LiveError::Timeout("waiting for the realtime session"))??;
    Ok(ws)
}

fn error_text(v: &Value) -> String {
    let e = &v["error"];
    match (e["code"].as_str(), e["message"].as_str()) {
        (Some(c), Some(m)) => format!("{c}: {m}"),
        (None, Some(m)) => m.to_string(),
        _ => e.to_string(),
    }
}

struct Actor {
    cfg: Arc<OpenAiConfig>,
    resampler: Resampler,
    scratch_in: Vec<f32>,
    scratch_out: Vec<f32>,
    /// The reply being generated, if any, and the item its audio is in.
    response: Option<String>,
    audio_item: Option<String>,
    /// Replies so far.
    turn: u64,
    /// Drop audio of this (interrupted) reply.
    hushed: Option<String>,
    /// Ask for the next reply once the current one is done.
    reply_after: bool,
    /// Calls awaiting their (one) output.
    pending: HashSet<String>,
    /// The newest screen frame, and whether it went in already.
    frame: Option<Vec<u8>>,
    frame_sent: bool,
    /// The user's utterance being transcribed: its item and the text so
    /// far (the service sends pieces; sessions report the whole guess).
    heard: Option<(String, String)>,
}

impl Actor {
    fn new(cfg: Arc<OpenAiConfig>) -> Self {
        Actor {
            cfg,
            resampler: Resampler::new(super::INPUT_RATE, WIRE_RATE),
            scratch_in: Vec::new(),
            scratch_out: Vec::new(),
            response: None,
            audio_item: None,
            turn: 0,
            hushed: None,
            reply_after: false,
            pending: HashSet::new(),
            frame: None,
            frame_sent: true,
            heard: None,
        }
    }

    async fn run(mut self, mut ws: Ws, mut cmds: mpsc::Receiver<ClientMsg>, ev: EventTx) {
        let _ = ev.send(LiveEvent::Ready).await;
        loop {
            let (out, events, end) = tokio::select! {
                cmd = cmds.recv() => match cmd {
                    None | Some(ClientMsg::Close) => {
                        let why = if cmd.is_none() { "the client went away" } else { "closed by the client" };
                        close_ws(&mut ws, why).await;
                        let _ = ev.send(LiveEvent::Closed { code: Some(1000), reason: why.into() }).await;
                        return;
                    }
                    Some(c) => (self.encode(c), Vec::new(), None),
                },
                inc = ws::recv(&mut ws) => match inc {
                    Incoming::Msg(v) => {
                        let (out, events) = self.on_event(&v);
                        (out, events, None)
                    }
                    Incoming::Bad(e) => (Vec::new(), vec![LiveEvent::Error { message: e.to_string() }], None),
                    Incoming::Closed(code, reason) => (Vec::new(), Vec::new(), Some((code, reason))),
                },
            };
            for e in events {
                let _ = ev.send(e).await;
            }
            if let Some((code, reason)) = end {
                let _ = ev
                    .send(LiveEvent::Closed {
                        code: Some(code),
                        reason,
                    })
                    .await;
                return;
            }
            for m in out {
                if ws.send(Message::text(m.to_string())).await.is_err() {
                    let _ = ev
                        .send(LiveEvent::Closed {
                            code: None,
                            reason: "the connection dropped".into(),
                        })
                        .await;
                    return;
                }
            }
        }
    }

    /// The newest frame as an image message, once.
    fn fresh_frame(&mut self) -> Option<Value> {
        if self.frame_sent {
            return None;
        }
        self.frame_sent = true;
        let a = Attachment::jpeg("screen.jpg", self.frame.clone()?);
        Some(image_item(&[&a], None))
    }

    /// Ask for a reply now, or once the current one is done.
    fn reply(&mut self, out: &mut Vec<Value>) {
        if self.response.is_some() {
            self.reply_after = true;
        } else {
            out.push(json!({ "type": "response.create" }));
        }
    }

    fn encode(&mut self, cmd: ClientMsg) -> Vec<Value> {
        let mut out = Vec::new();
        match cmd {
            ClientMsg::Audio(s) => {
                self.scratch_in.clear();
                self.scratch_in
                    .extend(s.iter().map(|&x| f32::from(x) / 32768.0));
                self.scratch_out.clear();
                self.resampler
                    .process(&self.scratch_in, &mut self.scratch_out);
                if !self.scratch_out.is_empty() {
                    let mut bytes = Vec::new();
                    f32_to_pcm16le(&self.scratch_out, &mut bytes);
                    out.push(json!({ "type": "input_audio_buffer.append", "audio": b64(&bytes) }));
                }
            }
            ClientMsg::AudioEnd => {}
            ClientMsg::Video(jpeg) => {
                self.frame = Some(jpeg);
                self.frame_sent = false;
            }
            ClientMsg::Text(t) => {
                out.extend(self.fresh_frame());
                out.push(json!({ "type": "conversation.item.create", "item": {
                    "type": "message", "role": "user",
                    "content": [{ "type": "input_text", "text": t }] } }));
                self.reply(&mut out);
            }
            ClientMsg::ToolResult(r) => self.tool_result(r, &mut out),
            ClientMsg::Interrupt { played_ms } => self.interrupt(played_ms, &mut out),
            ClientMsg::ActivityStart => {
                if self.cfg.turn_detection == TurnDetection::Client {
                    self.interrupt(None, &mut out);
                    out.push(json!({ "type": "input_audio_buffer.clear" }));
                    out.extend(self.fresh_frame());
                }
            }
            ClientMsg::ActivityEnd => {
                if self.cfg.turn_detection == TurnDetection::Client {
                    out.push(json!({ "type": "input_audio_buffer.commit" }));
                    self.reply(&mut out);
                }
            }
            ClientMsg::Close => {}
        }
        out
    }

    fn interrupt(&mut self, played_ms: Option<u32>, out: &mut Vec<Value>) {
        if let Some(id) = self.response.clone() {
            out.push(json!({ "type": "response.cancel", "response_id": id }));
            self.hushed = Some(id);
        }
        if let (Some(item), Some(ms)) = (self.audio_item.take(), played_ms) {
            out.push(
                json!({ "type": "conversation.item.truncate", "item_id": item,
                             "content_index": 0, "audio_end_ms": ms }),
            );
        }
        self.reply_after = false;
    }

    fn tool_result(&mut self, r: ToolResult, out: &mut Vec<Value>) {
        // One output per call: partial results wait for the final one.
        if r.will_continue || !self.pending.remove(&r.id) {
            return;
        }
        out.push(json!({ "type": "conversation.item.create", "item": {
            "type": "function_call_output", "call_id": r.id, "output": r.response.to_string() } }));
        if !r.attachments.is_empty() {
            let images: Vec<&Attachment> = r.attachments.iter().collect();
            out.push(image_item(
                &images,
                Some(format!("Screen after {} ({}):", r.name, r.id)),
            ));
        }
        match r.scheduling {
            Scheduling::Silent => {}
            Scheduling::WhenIdle => self.reply(out),
            Scheduling::Interrupt => {
                self.interrupt(None, out);
                out.push(json!({ "type": "response.create" }));
            }
        }
    }

    fn on_event(&mut self, v: &Value) -> (Vec<Value>, Vec<LiveEvent>) {
        let mut out = Vec::new();
        let mut events = Vec::new();
        match v["type"].as_str().unwrap_or_default() {
            "response.created" => {
                self.response = v["response"]["id"].as_str().map(str::to_string);
                self.audio_item = None;
                self.turn += 1;
            }
            "response.output_audio.delta" => {
                let rid = v["response_id"].as_str();
                if rid.is_some() && rid == self.hushed.as_deref() {
                    return (out, events);
                }
                if let Some(item) = v["item_id"].as_str() {
                    self.audio_item = Some(item.to_string());
                }
                match v["delta"].as_str().map(unb64) {
                    Some(Ok(b)) => events.push(LiveEvent::Audio {
                        turn: self.turn,
                        pcm: pcm_samples(&b),
                    }),
                    Some(Err(e)) => events.push(LiveEvent::Error {
                        message: e.to_string(),
                    }),
                    None => {}
                }
            }
            "response.output_audio_transcript.delta" => {
                let rid = v["response_id"].as_str();
                if rid.is_none() || rid != self.hushed.as_deref() {
                    events.push(LiveEvent::OutputTranscript {
                        turn: self.turn,
                        text: v["delta"].as_str().unwrap_or_default().to_string(),
                    });
                }
            }
            "response.function_call_arguments.done" => {
                let id = v["call_id"].as_str().unwrap_or_default().to_string();
                let raw = v["arguments"].as_str().unwrap_or("{}");
                match serde_json::from_str::<Value>(raw) {
                    Ok(args) => {
                        self.pending.insert(id.clone());
                        events.push(LiveEvent::ToolCall(ToolCall {
                            id,
                            name: v["name"].as_str().unwrap_or_default().to_string(),
                            args,
                        }));
                    }
                    Err(e) => events.push(LiveEvent::Error {
                        message: format!("the model's arguments for {id} are not JSON: {e}"),
                    }),
                }
            }
            "response.done" => {
                let r = &v["response"];
                self.response = None;
                self.hushed = None;
                if let Some(u) = r.get("usage").filter(|u| u.is_object()) {
                    let n = |x: &Value| x.as_u64().unwrap_or(0);
                    events.push(LiveEvent::Usage(Usage {
                        input_tokens: n(&u["input_tokens"]),
                        output_tokens: n(&u["output_tokens"]),
                        cached_tokens: n(&u["input_token_details"]["cached_tokens"]),
                        total_tokens: n(&u["total_tokens"]),
                    }));
                }
                events.insert(0, LiveEvent::TurnComplete);
                if std::mem::take(&mut self.reply_after) {
                    out.push(json!({ "type": "response.create" }));
                }
            }
            "input_audio_buffer.speech_started" => {
                events.push(LiveEvent::SpeechStarted);
                out.extend(self.fresh_frame());
            }
            "input_audio_buffer.speech_stopped" => events.push(LiveEvent::SpeechStopped),
            "conversation.item.input_audio_transcription.delta" => {
                let item = v["item_id"].as_str().unwrap_or_default();
                let heard = match &mut self.heard {
                    Some((id, text)) if id == item => text,
                    _ => &mut self.heard.insert((item.to_string(), String::new())).1,
                };
                heard.push_str(v["delta"].as_str().unwrap_or_default());
                events.push(LiveEvent::InputTranscript {
                    text: new_word(heard),
                    interim: true,
                    words: Vec::new(),
                });
            }
            "conversation.item.input_audio_transcription.completed" => {
                if self
                    .heard
                    .as_ref()
                    .is_some_and(|(id, _)| v["item_id"] == id.as_str())
                {
                    self.heard = None;
                }
                events.push(LiveEvent::InputTranscript {
                    text: new_word(v["transcript"].as_str().unwrap_or_default()),
                    interim: false,
                    words: Vec::new(),
                });
            }
            "error" => {
                // Cancelling a reply that just finished is a benign race.
                if v["error"]["code"] != "response_cancel_not_active" {
                    events.push(LiveEvent::Error {
                        message: error_text(v),
                    });
                }
            }
            _ => {}
        }
        (out, events)
    }
}

/// A stretch of speech's transcript, which starts a new word: pieces join
/// as given (see [`LiveEvent::InputTranscript`]), and two stretches the
/// voice detection split ("open", then "Safari") are two words.
fn new_word(text: &str) -> String {
    if text.is_empty() || text.starts_with(char::is_whitespace) {
        text.to_string()
    } else {
        format!(" {text}")
    }
}

#[cfg(test)]
mod tests;
