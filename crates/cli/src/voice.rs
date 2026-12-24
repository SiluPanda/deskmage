//! `deskmage voice`: talk with the agent.
//!
//! A live model (Gemini Live or OpenAI Realtime) hears the microphone and
//! answers aloud, and the agent acts on its calls through the engine and
//! its firewall (`deskmage_brain::voice`). Speaking over the agent cuts it
//! off, a single Esc silences it, and instant commands ("scroll down") run
//! as soon as the user stops.
//!
//! Lines typed on stdin go to the model as text. The end of input, Ctrl-C
//! or SIGTERM ends the session. Every event prints as one JSON line on
//! stdout, and the session's numbers print on stderr when it ends.
//!
//! The model's API key comes from the environment or the keychain
//! ([`deskmage_core::secret`]). It is never printed, and it goes only into
//! the connection's header, over TLS (or to this machine).

use std::future::Future;
use std::io::Write;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use deskmage_bench::audio::room;
use deskmage_bench::rng::SplitMix64;
use deskmage_bench::sim::SimDesktop;
use deskmage_brain::live::LiveBackend;
use deskmage_brain::live::gemini::{GeminiConfig, GeminiLive};
use deskmage_brain::live::openai::{OpenAiConfig, OpenAiRealtime};
use deskmage_brain::voice::{VoiceEvent, VoiceSession, VoiceStats};
use deskmage_core::platform::PillMode;
use deskmage_core::secret::{KeySource, Provider, Secret, SecretStore, find_key};
use tokio::sync::mpsc;

/// The live model service.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    Gemini,
    OpenAi,
}

impl Backend {
    pub fn parse(s: &str) -> Result<Backend, String> {
        match s.to_ascii_lowercase().as_str() {
            "gemini" | "google" => Ok(Backend::Gemini),
            "openai" => Ok(Backend::OpenAi),
            _ => Err(format!("unknown backend {s:?} (expected gemini or openai)")),
        }
    }

    pub fn provider(self) -> Provider {
        match self {
            Backend::Gemini => Provider::Gemini,
            Backend::OpenAi => Provider::OpenAi,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Backend::Gemini => "Gemini",
            Backend::OpenAi => "OpenAI",
        }
    }
}

/// `backend`'s API key: from `env`, then from `store`. Without one, the
/// error says where to put it.
pub fn key_for(
    backend: Backend,
    env: impl Fn(&str) -> Option<String>,
    store: Option<&dyn SecretStore>,
) -> Result<(Secret, KeySource), String> {
    let p = backend.provider();
    match find_key(p, env, store) {
        Ok(Some(found)) => Ok(found),
        Ok(None) => Err(format!(
            "no {} API key: set {}, or store it in the keychain with `{}` \
             (it asks for the key, which keeps it out of your shell history)",
            backend.name(),
            p.env_vars().join(" or "),
            crate::store_key_command(p.id()),
        )),
        Err(e) => Err(e.to_string()),
    }
}

/// The model's side of the session: `url` and `model` override the
/// provider's defaults.
pub fn live_backend(
    backend: Backend,
    key: Secret,
    url: Option<&str>,
    model: Option<&str>,
) -> Result<Arc<dyn LiveBackend>, String> {
    match backend {
        Backend::Gemini => {
            let mut cfg = GeminiConfig::new(key);
            if let Some(u) = url {
                cfg.url = u.to_string();
            }
            if let Some(m) = model {
                // The service names models `models/<name>`.
                cfg.model = if m.starts_with("models/") {
                    m.to_string()
                } else {
                    format!("models/{m}")
                };
            }
            Ok(Arc::new(GeminiLive::new(cfg).map_err(|e| e.to_string())?))
        }
        Backend::OpenAi => {
            let mut cfg = OpenAiConfig::new(key);
            if let Some(u) = url {
                cfg.url = u.to_string();
            }
            if let Some(m) = model {
                cfg.model = m.to_string();
            }
            Ok(Arc::new(
                OpenAiRealtime::new(cfg).map_err(|e| e.to_string())?,
            ))
        }
    }
}

/// Lines typed on stdin. They are read on a thread of their own: a
/// blocking read cannot be cancelled, and must not hold up the runtime's
/// shutdown. The channel closes at the end of input.
pub fn stdin_lines() -> mpsc::UnboundedReceiver<String> {
    let (tx, rx) = mpsc::unbounded_channel();
    let _ = std::thread::Builder::new()
        .name("deskmage-stdin".into())
        .spawn(move || {
            for line in std::io::stdin().lines() {
                let Ok(line) = line else { return };
                if tx.send(line).is_err() {
                    return;
                }
            }
        });
    rx
}

/// How a conversation ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ended {
    /// The end of input, or the caller's stop.
    ByUser(String),
    /// The model's service ended the session.
    ByModel(String),
}

/// Run `session` until the input ends, `stop` resolves or the model ends
/// the session; then close it. Each event goes to `on_event` and prints
/// to `out` as a JSON line; each nonblank line of `lines` goes to the
/// model as text.
pub async fn converse(
    mut session: VoiceSession,
    mut lines: mpsc::UnboundedReceiver<String>,
    stop: impl Future<Output = ()>,
    mut out: impl Write,
    mut on_event: impl FnMut(&VoiceEvent),
) -> (VoiceStats, Ended) {
    tokio::pin!(stop);
    let ended = loop {
        tokio::select! {
            e = session.events.recv() => match e {
                Some(e) => {
                    on_event(&e);
                    if let Ok(json) = serde_json::to_string(&e) {
                        let _ = writeln!(out, "{json}");
                        let _ = out.flush();
                    }
                    if let VoiceEvent::Closed { reason } = e {
                        break Ended::ByModel(reason);
                    }
                }
                None => break Ended::ByModel("the session ended".into()),
            },
            line = lines.recv() => match line {
                Some(l) if !l.trim().is_empty() => session.say(l.trim()),
                Some(_) => {}
                None => break Ended::ByUser("end of input".into()),
            },
            () = &mut stop => break Ended::ByUser("stopped".into()),
        }
    };
    (session.close().await, ended)
}

/// What the overlay's pill shows during a session: the user's words while
/// they speak, then the agent's.
#[derive(Debug, Default)]
pub struct Pill {
    turn: u64,
    said: String,
}

impl Pill {
    /// The pill for `e`, if it changes.
    pub fn on(&mut self, e: &VoiceEvent) -> Option<(PillMode, String)> {
        Some(match e {
            VoiceEvent::Ready | VoiceEvent::Hushed => (PillMode::Listening, "Listening".into()),
            VoiceEvent::UserSpeaking { .. } => (PillMode::Listening, "Listening…".into()),
            VoiceEvent::UserSaid { text, .. } if !text.trim().is_empty() => {
                (PillMode::Listening, text.trim().to_string())
            }
            VoiceEvent::UserDone => (PillMode::Thinking, "Thinking…".into()),
            VoiceEvent::Acting { actions, .. } => (
                PillMode::Act,
                format!(
                    "Working: {actions} step{}",
                    if *actions == 1 { "" } else { "s" }
                ),
            ),
            VoiceEvent::AgentSaid { turn, text } => {
                if *turn != self.turn {
                    self.turn = *turn;
                    self.said.clear();
                }
                self.said.push_str(text);
                (PillMode::Listening, last_chars(self.said.trim(), 120))
            }
            _ => return None,
        })
    }
}

/// The end of `s`, at most `n` characters, with an ellipsis if cut.
fn last_chars(s: &str, n: usize) -> String {
    let count = s.chars().count();
    if count <= n {
        return s.to_string();
    }
    let tail: String = s.chars().skip(count - (n - 1)).collect();
    format!("…{tail}")
}

/// One period of the simulated sound device: 10 ms at 16 kHz.
const PERIOD: usize = 160;

/// The simulated sound device, in real time: one 10 ms period each tick,
/// the microphone hearing `mic` and then a quiet room. Runs until
/// dropped.
pub async fn run_sim_device(sim: Arc<SimDesktop>, mic: Vec<f32>) {
    let mut tick = tokio::time::interval(Duration::from_millis(10));
    let mut rng = SplitMix64::new(0x6f70_656e);
    let mut at = 0;
    loop {
        tick.tick().await;
        let quiet;
        let chunk = if at < mic.len() {
            &mic[at..(at + PERIOD).min(mic.len())]
        } else {
            quiet = room(PERIOD, -62.0, &mut rng);
            &quiet[..]
        };
        // Until the session's stream starts, the file waits.
        if sim.audio_period(chunk) && at < mic.len() {
            at = (at + PERIOD).min(mic.len());
        }
    }
}

/// A WAV file of 16 kHz mono audio (16-bit PCM or 32-bit float), as
/// samples in [-1, 1].
pub fn read_wav(path: &Path) -> Result<Vec<f32>, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    parse_wav(&bytes).map_err(|e| format!("{}: {e}", path.display()))
}

pub fn parse_wav(b: &[u8]) -> Result<Vec<f32>, String> {
    if b.len() < 12 || &b[..4] != b"RIFF" || &b[8..12] != b"WAVE" {
        return Err("not a WAV file".into());
    }
    let u16_at = |i: usize| u16::from_le_bytes([b[i], b[i + 1]]);
    let u32_at = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
    let mut fmt = None;
    let mut at = 12;
    while at + 8 <= b.len() {
        let id = &b[at..at + 4];
        let len = u32_at(at + 4) as usize;
        let body = at + 8;
        let end = body.checked_add(len).filter(|e| *e <= b.len());
        match id {
            b"fmt " => {
                let end = end.ok_or("a truncated fmt chunk")?;
                if end - body < 16 {
                    return Err("a short fmt chunk".into());
                }
                let mut format = u16_at(body);
                if format == 0xFFFE && end - body >= 26 {
                    // WAVE_FORMAT_EXTENSIBLE: the subformat's first two bytes.
                    format = u16_at(body + 24);
                }
                fmt = Some((
                    format,
                    u16_at(body + 2),
                    u32_at(body + 4),
                    u16_at(body + 14),
                ));
            }
            b"data" => {
                let (format, channels, rate, bits) =
                    fmt.ok_or("the data chunk comes before the fmt chunk")?;
                if channels != 1 || rate != 16_000 {
                    return Err(format!(
                        "the microphone file must be 16 kHz mono; this one is {rate} Hz with \
                         {channels} channels"
                    ));
                }
                // A data chunk cut short (a recording that was stopped)
                // still plays what it has.
                let data = &b[body..end.unwrap_or(b.len())];
                return match (format, bits) {
                    (1, 16) => Ok(data
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|s| f32::from(i16::from_le_bytes(*s)) / 32768.0)
                        .collect()),
                    (3, 32) => Ok(data
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .map(|s| f32::from_le_bytes(*s).clamp(-1.0, 1.0))
                        .collect()),
                    _ => Err(format!(
                        "unsupported sample format {format} with {bits} bits (expected 16-bit \
                         PCM or 32-bit float)"
                    )),
                };
            }
            _ => {}
        }
        // Chunks are padded to an even length.
        at = body.saturating_add(len).saturating_add(len & 1);
    }
    Err("no data chunk".into())
}

/// 16 kHz mono 16-bit PCM as a WAV file.
pub fn wav_bytes(samples: &[f32]) -> Vec<u8> {
    let data_len = (samples.len() * 2) as u32;
    let mut b = Vec::with_capacity(44 + samples.len() * 2);
    b.extend_from_slice(b"RIFF");
    b.extend_from_slice(&(36 + data_len).to_le_bytes());
    b.extend_from_slice(b"WAVEfmt ");
    b.extend_from_slice(&16u32.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&16_000u32.to_le_bytes());
    b.extend_from_slice(&32_000u32.to_le_bytes());
    b.extend_from_slice(&2u16.to_le_bytes());
    b.extend_from_slice(&16u16.to_le_bytes());
    b.extend_from_slice(b"data");
    b.extend_from_slice(&data_len.to_le_bytes());
    for s in samples {
        let v = (s.clamp(-1.0, 1.0) * 32767.0).round() as i16;
        b.extend_from_slice(&v.to_le_bytes());
    }
    b
}

#[cfg(test)]
mod tests {
    use super::*;
    use deskmage_core::platform::PlatformResult;
    use deskmage_core::runner::BatchStatus;

    #[test]
    fn a_missing_key_says_where_to_put_one_and_a_found_one_says_where_from() {
        let e = key_for(Backend::Gemini, |_| None, None).unwrap_err();
        assert!(e.contains("GEMINI_API_KEY or GOOGLE_API_KEY"), "{e}");
        assert!(e.contains(&crate::store_key_command("gemini")), "{e}");
        #[cfg(target_os = "macos")]
        assert!(
            e.contains("security add-generic-password -s dev.deskmage.app -a gemini -T "),
            "{e}"
        );
        let env = |v: &str| (v == "OPENAI_API_KEY").then(|| "sk-test-1".to_string());
        let (k, from) = key_for(Backend::OpenAi, env, None).unwrap();
        assert_eq!(
            (k.expose(), from),
            ("sk-test-1", KeySource::Env("OPENAI_API_KEY"))
        );

        // A keychain that wants approval is reported, not taken as "none".
        struct Locked;
        impl SecretStore for Locked {
            fn find(&self, _: &str, _: &str) -> PlatformResult<Option<Secret>> {
                Err(deskmage_core::platform::PlatformError::PermissionDenied(
                    "needs your approval".into(),
                ))
            }
        }
        let e = key_for(Backend::Gemini, |_| None, Some(&Locked)).unwrap_err();
        assert!(e.contains("needs your approval"), "{e}");
    }

    #[test]
    fn backends_parse_and_refuse_a_cleartext_url_to_another_machine() {
        assert_eq!(Backend::parse("Gemini"), Ok(Backend::Gemini));
        assert_eq!(Backend::parse("openai"), Ok(Backend::OpenAi));
        assert!(Backend::parse("claude").is_err());
        let key = || Secret::new("k").unwrap();
        assert!(live_backend(Backend::Gemini, key(), None, Some("gemini-4-live")).is_ok());
        for b in [Backend::Gemini, Backend::OpenAi] {
            let e = live_backend(b, key(), Some("ws://example.com/live"), None)
                .err()
                .expect("refused");
            assert!(e.contains("wss://"), "{e}");
            assert!(live_backend(b, key(), Some("ws://127.0.0.1:9/live"), None).is_ok());
        }
    }

    #[test]
    fn events_print_as_tagged_json() {
        let line = |e: &VoiceEvent| serde_json::to_value(e).unwrap();
        assert_eq!(
            line(&VoiceEvent::UserSaid {
                text: "scroll down".into(),
                settled: true
            }),
            serde_json::json!({"event": "user_said", "text": "scroll down", "settled": true})
        );
        assert_eq!(
            line(&VoiceEvent::UserDone),
            serde_json::json!({"event": "user_done"})
        );
        assert_eq!(
            line(&VoiceEvent::Control(deskmage_brain::instant::Route::Stop)),
            serde_json::json!({"event": "control", "route": "stop"})
        );
        let acted = line(&VoiceEvent::Acted {
            call: "c1".into(),
            status: BatchStatus::Completed,
            answered: true,
        });
        assert_eq!(acted["event"], "acted");
        assert_eq!(acted["status"]["status"], "completed");
    }

    #[test]
    fn the_pill_follows_the_user_then_the_agent() {
        let mut p = Pill::default();
        assert_eq!(
            p.on(&VoiceEvent::UserSaid {
                text: " open notes ".into(),
                settled: false
            }),
            Some((PillMode::Listening, "open notes".into()))
        );
        assert_eq!(
            p.on(&VoiceEvent::UserDone).map(|p| p.0),
            Some(PillMode::Thinking)
        );
        let said = |turn, text: &str| VoiceEvent::AgentSaid {
            turn,
            text: text.into(),
        };
        assert_eq!(p.on(&said(1, "Opening ")).unwrap().1, "Opening");
        assert_eq!(p.on(&said(1, "Notes.")).unwrap().1, "Opening Notes.");
        assert_eq!(p.on(&said(2, "Done.")).unwrap().1, "Done.", "a new turn");
        let long = "x".repeat(300);
        let shown = p.on(&said(3, &long)).unwrap().1;
        assert_eq!(shown.chars().count(), 120);
        assert!(shown.starts_with('…'));
        assert_eq!(p.on(&VoiceEvent::Closed { reason: "x".into() }), None);
    }

    #[test]
    fn a_wav_file_reads_back_and_a_wrong_one_is_refused_with_why() {
        let tone: Vec<f32> = (0..1600).map(|i| ((i as f32) * 0.05).sin() * 0.5).collect();
        let back = parse_wav(&wav_bytes(&tone)).unwrap();
        assert_eq!(back.len(), tone.len());
        assert!(back.iter().zip(&tone).all(|(a, b)| (a - b).abs() < 1e-4));

        let mut wrong_rate = wav_bytes(&tone);
        wrong_rate[24..28].copy_from_slice(&44_100u32.to_le_bytes());
        let e = parse_wav(&wrong_rate).unwrap_err();
        assert!(e.contains("16 kHz mono") && e.contains("44100"), "{e}");
        assert_eq!(parse_wav(b"hello").unwrap_err(), "not a WAV file");

        // An odd-length chunk before the audio is skipped with its pad
        // byte; a data chunk cut short still plays what it has.
        let mut b = wav_bytes(&tone);
        let list = [b"LIST".as_slice(), &3u32.to_le_bytes(), b"abc\0"].concat();
        b.splice(36..36, list);
        let cut = b.len() - 100;
        assert_eq!(parse_wav(&b[..cut]).unwrap().len(), tone.len() - 50);
    }
}
