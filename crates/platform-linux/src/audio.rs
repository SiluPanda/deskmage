//! Voice audio on Linux, through the PulseAudio tools (`pactl`, `parec`,
//! `pacat`), which PipeWire's pulse server speaks too: no C library is
//! linked. To mute the sound, PipeWire's own `wpctl` does as well: Ubuntu's
//! desktop comes without PulseAudio's.
//!
//! Echo cancellation is the sound server's own `module-echo-cancel` (the
//! WebRTC canceller). For a voice stream deskmage loads it with a source
//! and a sink of its own, records from that source and plays into that
//! sink, so the canceller hears exactly what is played and the user can
//! talk over the agent. The module is unloaded when the stream stops.
//! Nothing else is rerouted: the defaults stay as they were. Where the
//! module cannot be loaded, the stream runs without it and says so.
//!
//! Playback is paced by the clock: deskmage renders at most a little more
//! than the server's buffer ahead of the speaker, so a flush (Esc, the
//! user talking) is heard within that.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use deskmage_core::audio::PlaybackReader;
use deskmage_core::platform::{
    AudioConfig, AudioSink, AudioStream, AudioStreamInfo, MicAccess, PlatformAudio, PlatformError,
    PlatformResult, StreamHandle,
};

use crate::clock;

/// The tools, by path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tools {
    pub pactl: PathBuf,
    pub parec: PathBuf,
    pub pacat: PathBuf,
}

impl Tools {
    /// Found on `PATH`.
    pub fn from_path() -> Option<Tools> {
        Some(Tools {
            pactl: on_path("pactl")?,
            parec: on_path("parec")?,
            pacat: on_path("pacat")?,
        })
    }
}

fn on_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let there = std::env::split_paths(&path).map(|d| d.join(name));
    { there }.find(|p| p.is_file())
}

/// What tells whether the sound is muted, and mutes it.
#[derive(Clone, Debug)]
enum Mixer {
    Pactl(PathBuf),
    Wpctl(PathBuf),
}

impl Mixer {
    fn from_path() -> Option<Mixer> {
        let pactl = on_path("pactl").map(Mixer::Pactl);
        pactl.or_else(|| on_path("wpctl").map(Mixer::Wpctl))
    }

    fn muted(&self) -> PlatformResult<bool> {
        let muted = match self {
            Mixer::Pactl(tool) => {
                let out = run(tool, &["get-sink-mute".into(), "@DEFAULT_SINK@".into()])?;
                parse_mute(&out)
            }
            Mixer::Wpctl(tool) => {
                let out = run(tool, &["get-volume".into(), "@DEFAULT_AUDIO_SINK@".into()])?;
                parse_volume(&out)
            }
        };
        muted.ok_or_else(|| PlatformError::Backend("this computer has no sound output".into()))
    }

    fn mute(&self, muted: bool) -> PlatformResult<()> {
        let (tool, set, sink) = match self {
            Mixer::Pactl(tool) => (tool, "set-sink-mute", "@DEFAULT_SINK@"),
            Mixer::Wpctl(tool) => (tool, "set-mute", "@DEFAULT_AUDIO_SINK@"),
        };
        let on = if muted { "1" } else { "0" };
        run(tool, &[set, sink, on].map(String::from)).map(drop)
    }
}

/// The server's buffer for `frames` at `rate` (0: a voice-friendly
/// default), in milliseconds.
pub fn latency_ms(frames: u32, rate: u32) -> u32 {
    if frames == 0 || rate == 0 {
        return 20;
    }
    (frames.saturating_mul(1000) / rate).clamp(10, 200)
}

/// The echo canceller's devices, named for this process.
pub fn echo_cancel_names(pid: u32) -> (String, String) {
    (
        format!("deskmage_ec_source_{pid}"),
        format!("deskmage_ec_sink_{pid}"),
    )
}

/// `pactl load-module` arguments for the canceller: with the WebRTC
/// settings first, then (for servers that refuse them) the names alone.
pub fn echo_cancel_args(pid: u32, full: bool) -> Vec<String> {
    let (source, sink) = echo_cancel_names(pid);
    let mut a = vec![
        "load-module".to_string(),
        "module-echo-cancel".into(),
        format!("source_name={source}"),
        format!("sink_name={sink}"),
    ];
    if full {
        a.push("aec_method=webrtc".into());
        a.push("use_master_format=1".into());
        a.push("aec_args=analog_gain_control=0 digital_gain_control=1".into());
    }
    a
}

fn stream_args(kind: &str, device: Option<&str>, rate: u32, latency: u32) -> Vec<String> {
    let mut a = vec![
        kind.to_string(),
        "--raw".into(),
        "--format=float32le".into(),
        format!("--rate={rate}"),
        "--channels=1".into(),
        format!("--latency-msec={latency}"),
        "--client-name=deskmage".into(),
    ];
    if let Some(d) = device {
        a.push(format!("--device={d}"));
    }
    a
}

pub fn parec_args(device: Option<&str>, rate: u32, latency: u32) -> Vec<String> {
    stream_args("--record", device, rate, latency)
}

pub fn pacat_args(device: Option<&str>, rate: u32, latency: u32) -> Vec<String> {
    stream_args("--playback", device, rate, latency)
}

/// `pactl get-sink-mute`'s answer (`Mute: yes`).
pub fn parse_mute(out: &str) -> Option<bool> {
    match out.trim().strip_prefix("Mute:")?.trim() {
        "yes" => Some(true),
        "no" => Some(false),
        _ => None,
    }
}

/// `wpctl get-volume`'s answer (`Volume: 0.40 [MUTED]`).
pub fn parse_volume(out: &str) -> Option<bool> {
    let volume = out.trim().strip_prefix("Volume:")?;
    Some(volume.ends_with("[MUTED]"))
}

/// Little-endian `f32`s from `bytes`; a partial sample stays in `rest`.
pub fn samples(rest: &mut Vec<u8>, bytes: &[u8]) -> Vec<f32> {
    rest.extend_from_slice(bytes);
    let whole = rest.len() / 4 * 4;
    let out = rest[..whole]
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| f32::from_le_bytes(*b))
        .collect();
    rest.drain(..whole);
    out
}

fn run(tool: &Path, args: &[String]) -> PlatformResult<String> {
    let out = Command::new(tool)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| PlatformError::Backend(format!("{}: {e}", tool.display())))?;
    if !out.status.success() {
        return Err(PlatformError::Backend(format!(
            "{} {}: {}",
            tool.display(),
            args.first().map(String::as_str).unwrap_or(""),
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The sound server, through its command-line tools.
#[derive(Clone, Debug)]
pub struct PulseAudio {
    tools: Option<Tools>,
    mixer: Option<Mixer>,
}

impl PulseAudio {
    /// The tools on `PATH` (none: every stream is unsupported).
    pub fn new() -> Self {
        PulseAudio {
            tools: Tools::from_path(),
            mixer: Mixer::from_path(),
        }
    }

    /// These tools (tests: fakes).
    pub fn with_tools(tools: Tools) -> Self {
        PulseAudio {
            mixer: Some(Mixer::Pactl(tools.pactl.clone())),
            tools: Some(tools),
        }
    }

    fn mixer(&self) -> PlatformResult<&Mixer> {
        self.mixer.as_ref().ok_or_else(|| {
            PlatformError::Unsupported(
                "to mute the sound takes pactl or wpctl, and neither is installed: install \
                 pulseaudio-utils or wireplumber"
                    .into(),
            )
        })
    }

    fn tools(&self) -> PlatformResult<&Tools> {
        self.tools.as_ref().ok_or_else(|| {
            PlatformError::Unsupported(
                "the PulseAudio tools (pactl, parec, pacat) are not installed: install \
                 pulseaudio-utils (it works with PipeWire too)"
                    .into(),
            )
        })
    }
}

impl Default for PulseAudio {
    fn default() -> Self {
        Self::new()
    }
}

/// Set once, when a stream stops; the speaker's clock waits on it.
#[derive(Clone, Default)]
struct Stop(Arc<(Mutex<bool>, Condvar)>);

impl Stop {
    fn set(&self) {
        *self.0.0.lock().unwrap_or_else(|e| e.into_inner()) = true;
        self.0.1.notify_all();
    }

    /// Wait at most `timeout` for the stop: has it come?
    fn wait(&self, timeout: Duration) -> bool {
        let stopped = self.0.0.lock().unwrap_or_else(|e| e.into_inner());
        let (stopped, _) = self
            .0
            .1
            .wait_timeout_while(stopped, timeout, |s| !*s)
            .unwrap_or_else(|e| e.into_inner());
        *stopped
    }

    fn is_set(&self) -> bool {
        *self.0.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// A running stream's parts, stopped in order: children killed (their
/// pipes close, so the threads end), threads joined, canceller unloaded.
struct Running {
    stop: Stop,
    children: Vec<Child>,
    threads: Vec<std::thread::JoinHandle<()>>,
    module: Option<(PathBuf, String)>,
}

impl Running {
    fn stop(mut self) {
        self.stop.set();
        for c in &mut self.children {
            let _ = c.kill();
            let _ = c.wait();
        }
        for t in self.threads.drain(..) {
            if t.thread().id() != std::thread::current().id() {
                let _ = t.join();
            }
        }
        if let Some((pactl, index)) = self.module.take() {
            let _ = run(&pactl, &["unload-module".into(), index]);
        }
    }
}

fn spawn(tool: &Path, args: &[String], stdin: Stdio, stdout: Stdio) -> PlatformResult<Child> {
    Command::new(tool)
        .args(args)
        .stdin(stdin)
        .stdout(stdout)
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| PlatformError::Backend(format!("{}: {e}", tool.display())))
}

fn capture_thread(
    mut out: impl Read + Send + 'static,
    mut sink: AudioSink,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name("deskmage-mic".into())
        .spawn(move || {
            let mut buf = [0u8; 4096];
            let mut rest = Vec::new();
            loop {
                match out.read(&mut buf) {
                    Ok(0) | Err(_) => return,
                    Ok(n) => {
                        let s = samples(&mut rest, &buf[..n]);
                        if !s.is_empty() {
                            sink(&s);
                        }
                    }
                }
            }
        })
}

fn playback_thread(
    mut input: impl Write + Send + 'static,
    mut reader: PlaybackReader,
    latency: Duration,
    stop: Stop,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name("deskmage-speaker".into())
        .spawn(move || {
            let rate = reader.rate().max(1);
            // 10 ms a chunk; at most the buffer and one chunk ahead.
            let chunk = (rate / 100).max(1) as usize;
            let lead = latency + Duration::from_millis(10);
            let mut buf = vec![0f32; chunk];
            let mut bytes = Vec::with_capacity(chunk * 4);
            let start = Instant::now();
            let mut written = 0u64;
            while !stop.is_set() {
                let queued = Duration::from_nanos(written * 1_000_000_000 / u64::from(rate));
                let ahead = queued.saturating_sub(start.elapsed());
                if ahead > lead {
                    // The audio clock: until the speaker catches up, or
                    // the stream stops.
                    if stop.wait(ahead - lead) {
                        return;
                    }
                    continue;
                }
                let presentation = clock::now_ns() + (ahead + latency).as_nanos() as u64;
                reader.render(&mut buf, presentation);
                bytes.clear();
                for s in &buf {
                    bytes.extend_from_slice(&s.to_le_bytes());
                }
                if input.write_all(&bytes).is_err() {
                    return;
                }
                written += chunk as u64;
            }
        })
}

impl PlatformAudio for PulseAudio {
    fn start_duplex(
        &self,
        cfg: AudioConfig,
        capture: Option<AudioSink>,
        playback: Option<PlaybackReader>,
    ) -> PlatformResult<AudioStream> {
        let tools = self.tools()?.clone();
        let latency = latency_ms(cfg.io_buffer_frames, cfg.sample_rate);
        let mut running = Running {
            stop: Stop::default(),
            children: Vec::new(),
            threads: Vec::new(),
            module: None,
        };
        let pid = std::process::id();
        if cfg.voice_processing {
            let index = run(&tools.pactl, &echo_cancel_args(pid, true))
                .or_else(|_| run(&tools.pactl, &echo_cancel_args(pid, false)));
            if let Ok(index) = index {
                running.module = Some((tools.pactl.clone(), index.trim().to_string()));
            }
        }
        let (source, sink) = echo_cancel_names(pid);
        let echo_cancel = running.module.is_some();
        let io = |e: std::io::Error| PlatformError::Backend(format!("audio thread: {e}"));
        let mut info = AudioStreamInfo {
            input_rate: 0,
            input_channels: 0,
            output_rate: 0,
            voice_processing: echo_cancel,
            output_latency_ns: u64::from(latency) * 1_000_000,
        };
        let started = (|| {
            if let Some(capture) = capture {
                let device = echo_cancel.then_some(source.as_str());
                let mut child = spawn(
                    &tools.parec,
                    &parec_args(device, cfg.sample_rate, latency),
                    Stdio::null(),
                    Stdio::piped(),
                )?;
                let out = child.stdout.take();
                running.children.push(child);
                let out =
                    out.ok_or_else(|| PlatformError::Backend("parec has no output".into()))?;
                running
                    .threads
                    .push(capture_thread(out, capture).map_err(io)?);
                info.input_rate = cfg.sample_rate;
                info.input_channels = 1;
            }
            if let Some(reader) = playback {
                let device = echo_cancel.then_some(sink.as_str());
                let rate = reader.rate();
                let mut child = spawn(
                    &tools.pacat,
                    &pacat_args(device, rate, latency),
                    Stdio::piped(),
                    Stdio::null(),
                )?;
                let input = child.stdin.take();
                running.children.push(child);
                let input =
                    input.ok_or_else(|| PlatformError::Backend("pacat has no input".into()))?;
                running.threads.push(
                    playback_thread(
                        input,
                        reader,
                        Duration::from_millis(u64::from(latency)),
                        running.stop.clone(),
                    )
                    .map_err(io)?,
                );
                info.output_rate = rate;
            }
            PlatformResult::Ok(())
        })();
        if let Err(e) = started {
            running.stop();
            return Err(e);
        }
        Ok(AudioStream {
            info,
            handle: StreamHandle::new(move || running.stop()),
        })
    }

    fn clock_ns(&self) -> u64 {
        clock::now_ns()
    }

    /// Linux has no microphone permission outside sandboxes: a running
    /// sound server is access.
    fn microphone_access(&self) -> MicAccess {
        match self.tools() {
            Ok(t) if run(&t.pactl, &["info".into()]).is_ok() => MicAccess::Granted,
            _ => MicAccess::Unknown,
        }
    }

    fn output_muted(&self) -> PlatformResult<bool> {
        self.mixer()?.muted()
    }

    fn set_output_muted(&self, muted: bool) -> PlatformResult<bool> {
        let mixer = self.mixer()?;
        if mixer.muted()? == muted {
            return Ok(false);
        }
        mixer.mute(muted)?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use deskmage_core::audio::playback;

    use super::*;

    /// Fake tools in a fresh directory: each logs its arguments; `parec`
    /// plays back `samples`, `pacat` keeps what it is given.
    struct Fake {
        dir: PathBuf,
        tools: Tools,
        wpctl: PathBuf,
    }

    impl Fake {
        fn new(name: &str, load_fails: bool, muted: bool) -> Fake {
            let dir =
                std::env::temp_dir().join(format!("deskmage-audio-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let log = dir.join("log");
            let script = |name: &str, body: String| {
                let p = dir.join(name);
                std::fs::write(
                    &p,
                    format!(
                        "#!/bin/sh\necho \"{name} $*\" >> '{}'\n{body}\n",
                        log.display()
                    ),
                )
                .unwrap();
                std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
                p
            };
            let load = if load_fails { "exit 1" } else { "echo 42" };
            let mute = if muted { "yes" } else { "no" };
            let pactl = script(
                "pactl",
                format!(
                    "case \"$1\" in\n  load-module) {load} ;;\n  get-sink-mute) echo 'Mute: {mute}' ;;\n  info) echo 'Server Name: fake' ;;\nesac"
                ),
            );
            // (Nothing is said where there is no sound output.)
            let muted = if muted { " [MUTED]" } else { "" };
            let wpctl = script(
                "wpctl",
                format!("case \"$1\" in get-volume) echo 'Volume: 0.40{muted}' ;; esac"),
            );
            let parec = script("parec", format!("exec cat '{}'", dir.join("mic").display()));
            let pacat = script(
                "pacat",
                format!("exec cat > '{}'", dir.join("speaker").display()),
            );
            Fake {
                tools: Tools {
                    pactl,
                    parec,
                    pacat,
                },
                wpctl,
                dir,
            }
        }

        fn log(&self) -> Vec<String> {
            std::fs::read_to_string(self.dir.join("log"))
                .unwrap_or_default()
                .lines()
                .map(str::to_string)
                .collect()
        }
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn a_voice_stream_records_from_and_plays_into_its_own_echo_canceller() {
        let fake = Fake::new("ec", false, false);
        let mic: Vec<u8> = (0..320)
            .flat_map(|i| (i as f32 / 320.0).to_le_bytes())
            .collect();
        std::fs::write(fake.dir.join("mic"), &mic).unwrap();
        // The fake pacat writes into a pipe this test reads.
        let speaker = fake.dir.join("speaker");
        let made = Command::new("mkfifo").arg(&speaker).status().unwrap();
        assert!(made.success());
        let (spoke, spoken) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut bytes = vec![0u8; 480 * 4];
            let read = std::fs::File::open(&speaker).and_then(|mut f| f.read_exact(&mut bytes));
            let _ = spoke.send(read.map(|()| bytes));
        });
        let audio = PulseAudio::with_tools(fake.tools.clone());
        let (heard, hear) = std::sync::mpsc::channel();
        let (mut writer, reader, control) = playback(16_000, 16_000);
        writer.push(&[0.5; 480]);
        let stream = audio
            .start_duplex(
                AudioConfig::default(),
                Some(Box::new(move |s| {
                    let _ = heard.send(s.to_vec());
                })),
                Some(reader),
            )
            .unwrap();
        assert!(stream.info.voice_processing);
        assert_eq!(
            (stream.info.input_rate, stream.info.output_rate),
            (16_000, 16_000)
        );
        let mut mic_in = Vec::new();
        while mic_in.len() < 320 {
            mic_in.extend(
                hear.recv_timeout(Duration::from_secs(10))
                    .expect("the microphone"),
            );
        }
        assert_eq!((mic_in.len(), mic_in[160]), (320, 0.5));
        // What was played reaches the canceller's sink, rendered first.
        let spoken = spoken
            .recv_timeout(Duration::from_secs(10))
            .expect("pacat")
            .unwrap();
        assert_eq!(control.stats().played, 480);
        drop(stream);
        let first = f32::from_le_bytes([spoken[0], spoken[1], spoken[2], spoken[3]]);
        assert_eq!(first, 0.5);
        let pid = std::process::id();
        let log = fake.log();
        assert!(log[0].starts_with(&format!(
            "pactl load-module module-echo-cancel source_name=deskmage_ec_source_{pid} sink_name=deskmage_ec_sink_{pid} aec_method=webrtc"
        )), "{log:?}");
        assert!(
            log.iter().any(|l| l
                .starts_with("parec --record --raw --format=float32le --rate=16000 --channels=1")
                && l.ends_with(&format!("--device=deskmage_ec_source_{pid}"))),
            "{log:?}"
        );
        assert!(
            log.iter().any(|l| l.starts_with("pacat --playback")
                && l.ends_with(&format!("--device=deskmage_ec_sink_{pid}"))),
            "{log:?}"
        );
        assert_eq!(log.last().unwrap(), "pactl unload-module 42");
    }

    #[test]
    fn without_a_canceller_the_stream_says_so_and_uses_the_defaults() {
        let fake = Fake::new("plain", true, false);
        std::fs::write(fake.dir.join("mic"), [0u8; 8]).unwrap();
        let audio = PulseAudio::with_tools(fake.tools.clone());
        let (tx, rx) = std::sync::mpsc::channel();
        let stream = audio
            .start_capture(
                AudioConfig::default(),
                Box::new(move |s| {
                    let _ = tx.send(s.len());
                }),
            )
            .unwrap();
        assert_eq!(rx.recv_timeout(Duration::from_secs(10)), Ok(2));
        drop(stream);
        let log = fake.log();
        // Both forms were tried; neither loaded; no device was named.
        assert_eq!(
            log.iter()
                .filter(|l| l.starts_with("pactl load-module"))
                .count(),
            2
        );
        assert!(
            log.iter()
                .any(|l| l.starts_with("parec") && !l.contains("--device")),
            "{log:?}"
        );
        assert!(!log.iter().any(|l| l.contains("unload-module")));
    }

    #[test]
    fn muting_reads_first_and_changes_only_what_differs() {
        let fake = Fake::new("mute", false, true);
        let audio = PulseAudio::with_tools(fake.tools.clone());
        assert_eq!(audio.output_muted(), Ok(true));
        assert_eq!(audio.set_output_muted(true), Ok(false));
        assert_eq!(audio.set_output_muted(false), Ok(true));
        assert_eq!(
            fake.log().last().map(String::as_str),
            Some("pactl set-sink-mute @DEFAULT_SINK@ 0")
        );
        assert_eq!(audio.microphone_access(), MicAccess::Granted);
        // Without PulseAudio's tools, PipeWire's own does it.
        let audio = PulseAudio {
            tools: None,
            mixer: Some(Mixer::Wpctl(fake.wpctl.clone())),
        };
        assert_eq!(audio.output_muted(), Ok(true));
        assert_eq!(audio.set_output_muted(true), Ok(false));
        assert_eq!(audio.set_output_muted(false), Ok(true));
        assert_eq!(
            fake.log().last().map(String::as_str),
            Some("wpctl set-mute @DEFAULT_AUDIO_SINK@ 0")
        );
        let none = PulseAudio {
            tools: None,
            mixer: None,
        };
        assert!(matches!(
            none.set_output_muted(true),
            Err(PlatformError::Unsupported(_))
        ));
        assert_eq!(none.microphone_access(), MicAccess::Unknown);
        assert!(matches!(
            none.start_duplex(AudioConfig::default(), None, None),
            Err(PlatformError::Unsupported(_))
        ));
    }

    #[test]
    fn arguments_samples_and_answers_parse() {
        assert_eq!(latency_ms(0, 48_000), 20);
        assert_eq!(latency_ms(128, 48_000), 10);
        assert_eq!(latency_ms(4800, 48_000), 100);
        assert_eq!(parse_mute("Mute: yes\n"), Some(true));
        assert_eq!(parse_mute("Mute: no"), Some(false));
        assert_eq!(parse_mute("Volume: 50%"), None);
        assert_eq!(parse_volume("Volume: 0.40 [MUTED]\n"), Some(true));
        assert_eq!(parse_volume("Volume: 1.00\n"), Some(false));
        assert_eq!(parse_volume(""), None);
        let mut rest = Vec::new();
        let bytes: Vec<u8> = [1.0f32, -2.5]
            .iter()
            .flat_map(|f| f.to_le_bytes())
            .collect();
        assert_eq!(samples(&mut rest, &bytes[..6]), [1.0]);
        assert_eq!(rest.len(), 2);
        assert_eq!(samples(&mut rest, &bytes[6..]), [-2.5]);
        assert!(rest.is_empty());
        assert_eq!(echo_cancel_args(7, false).len(), 4);
    }
}
