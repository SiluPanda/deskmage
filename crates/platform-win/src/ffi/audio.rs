//! [`PlatformAudio`] on Windows: WASAPI, shared mode, event-driven.
//!
//! Voice runs on the default communications devices, as a communications
//! stream, so Windows' own voice processing (echo cancellation and noise
//! suppression, from the device or the system) runs on the microphone.
//! Whether echo cancellation is on is read back from the stream's effects
//! (Windows 11 22H2 and later) and reported, never assumed. Both directions
//! are mono 32-bit float at the rates deskmage wants; Windows converts to
//! and from the device's format.
//!
//! Each direction has a thread that opens its stream (COM objects stay on
//! the thread that made them) and then waits on the device's event and the
//! stream's stop event together: nothing polls or sleeps. Playback renders
//! only what the device's buffer has room for, so a flush is heard within
//! one buffer.

#![allow(unsafe_code)]

use std::sync::Arc;
use std::sync::mpsc;
use std::thread::JoinHandle;

use deskmage_core::audio::PlaybackReader;
use deskmage_core::platform::{
    AudioConfig, AudioSink, AudioStream, AudioStreamInfo, MicAccess, PlatformAudio, PlatformError,
    PlatformResult, StreamHandle,
};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
    AUDCLNT_STREAMOPTIONS_NONE, AUDIO_EFFECT, AudioCategory_Communications, AudioClientProperties,
    EDataFlow, ERole, IAudioCaptureClient, IAudioClient, IAudioClient2, IAudioEffectsManager,
    IAudioRenderClient, IAudioSessionControl, IAudioSessionControl2, IMMDevice,
    IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX, eCapture, eCommunications, eConsole,
    eRender,
};
use windows::Win32::System::Com::StructuredStorage::{PropVariantClear, PropVariantToStringAlloc};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree, STGM_READ};
use windows::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, INFINITE,
    WaitForMultipleObjects,
};
use windows::core::{Interface, w};

use super::com::{Com, err};
use super::system::Event;
use crate::{clock, wave};

/// E_ACCESSDENIED: Windows' privacy settings block the microphone.
const ACCESS_DENIED: u32 = 0x8007_0005;
/// E_NOTFOUND (no such device).
const NOT_FOUND: u32 = 0x8007_0490;

const MIC_FIX: &str = "Windows blocks the microphone for deskmage: turn on Settings › Privacy & \
                       security › Microphone › Let desktop apps access your microphone";

/// Wait for the device's event or the stop: did the device signal?
fn device_or(device: &Event, stop: &Event) -> bool {
    // SAFETY: both handles stay open while borrowed.
    let woke =
        unsafe { WaitForMultipleObjects(&[stop.handle(), device.handle()], false, INFINITE) };
    woke.0 == WAIT_OBJECT_0.0 + 1
}

/// Pro-audio thread scheduling (MMCSS) while it lives.
struct Mmcss(Option<HANDLE>);

impl Mmcss {
    fn join() -> Mmcss {
        let mut index = 0u32;
        // SAFETY: a NUL-terminated task name; the index outlives the call.
        Mmcss(unsafe { AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut index) }.ok())
    }
}

impl Drop for Mmcss {
    fn drop(&mut self) {
        if let Some(h) = self.0 {
            // SAFETY: reverts the registration this guard made, on its thread.
            let _ = unsafe { AvRevertMmThreadCharacteristics(h) };
        }
    }
}

fn device(flow: EDataFlow, role: ERole) -> PlatformResult<IMMDevice> {
    let what = if flow == eCapture {
        "microphone"
    } else {
        "speaker"
    };
    // SAFETY: COM is initialized on this thread; a getter on the enumerator.
    unsafe {
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
            .map_err(err("audio devices"))?;
        devices.GetDefaultAudioEndpoint(flow, role)
    }
    .map_err(|e| {
        if e.code().0 as u32 == NOT_FOUND {
            PlatformError::NotFound(format!("no {what} is connected"))
        } else {
            err(what)(e)
        }
    })
}

fn friendly_name(device: &IMMDevice) -> PlatformResult<String> {
    // SAFETY: the store is only read; the value is cleared and the string
    // allocated for it copied, then freed with CoTaskMemFree.
    unsafe {
        let store = device
            .OpenPropertyStore(STGM_READ)
            .map_err(err("device properties"))?;
        let mut value = store
            .GetValue(&PKEY_Device_FriendlyName)
            .map_err(err("the device's name"))?;
        let name = PropVariantToStringAlloc(&value);
        let _ = PropVariantClear(&mut value);
        let name = name.map_err(err("the device's name"))?;
        let text = name.to_string().unwrap_or_default();
        CoTaskMemFree(Some(name.0 as *const _));
        Ok(text)
    }
}

/// The default communications microphone and speaker, for `deskmage
/// doctor`.
pub fn default_devices() -> Result<(String, String), String> {
    let _com = Com::init();
    let name = |flow| {
        device(flow, eCommunications)
            .and_then(|d| friendly_name(&d))
            .map_err(|e| e.to_string())
    };
    Ok((name(eCapture)?, name(eRender)?))
}

/// One direction's stream, opened on its own thread.
struct Opened {
    client: IAudioClient,
    event: Event,
    buffer_frames: u32,
    device_rate: u32,
    device_channels: u32,
    latency_hns: i64,
}

/// What a direction's thread reports once its stream is running.
struct Ready {
    device_rate: u32,
    device_channels: u32,
    latency_ns: u64,
    echo_cancel: bool,
}

fn open(flow: EDataFlow, rate: u32, cfg: &AudioConfig) -> PlatformResult<Opened> {
    let dev = device(flow, eCommunications)?;
    let denied = |what: &'static str| {
        move |e: windows_core::Error| {
            if e.code().0 as u32 == ACCESS_DENIED && flow == eCapture {
                PlatformError::PermissionDenied(MIC_FIX.into())
            } else {
                err(what)(e)
            }
        }
    };
    let f = wave::mono_float(rate);
    let format = WAVEFORMATEX {
        wFormatTag: f.tag,
        nChannels: f.channels,
        nSamplesPerSec: f.rate,
        nAvgBytesPerSec: f.bytes_per_second,
        nBlockAlign: f.block_align,
        wBitsPerSample: f.bits,
        cbSize: 0,
    };
    let event = Event::new(false)?;
    // SAFETY: the client is used on this thread, which initialized COM;
    // the mix format is read and freed; the format and properties outlive
    // the calls that read them.
    unsafe {
        let client: IAudioClient = dev
            .Activate(CLSCTX_ALL, None)
            .map_err(denied("the audio device"))?;
        let mix = client.GetMixFormat().map_err(err("the device's format"))?;
        let (device_rate, device_channels) = ((*mix).nSamplesPerSec, u32::from((*mix).nChannels));
        CoTaskMemFree(Some(mix as *const _));
        if cfg.voice_processing
            && let Ok(c2) = client.cast::<IAudioClient2>()
        {
            let props = AudioClientProperties {
                cbSize: size_of::<AudioClientProperties>() as u32,
                bIsOffload: false.into(),
                eCategory: AudioCategory_Communications,
                Options: AUDCLNT_STREAMOPTIONS_NONE,
            };
            let _ = c2.SetClientProperties(&props);
        }
        client
            .Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                    | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                    | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                wave::buffer_hns(cfg.io_buffer_frames, device_rate),
                0,
                &format,
                None,
            )
            .map_err(denied("the audio stream"))?;
        client
            .SetEventHandle(event.handle())
            .map_err(err("the audio event"))?;
        // Ask for the least ducking of other apps unless told otherwise.
        if !cfg.duck_others
            && let Ok(session) = client.GetService::<IAudioSessionControl>()
            && let Ok(s2) = session.cast::<IAudioSessionControl2>()
        {
            let _ = s2.SetDuckingPreference(true);
        }
        let buffer_frames = client.GetBufferSize().map_err(err("the audio buffer"))?;
        let latency_hns = client.GetStreamLatency().unwrap_or(0);
        Ok(Opened {
            client,
            event,
            buffer_frames,
            device_rate,
            device_channels,
            latency_hns,
        })
    }
}

/// Is echo cancellation running on the stream? Only Windows 11 22H2 and
/// later say; elsewhere this answers no rather than guess.
fn echo_cancelling(client: &IAudioClient) -> bool {
    // SAFETY: the effects array Windows allocates is read within its
    // length and freed with CoTaskMemFree.
    unsafe {
        let Ok(manager) = client.GetService::<IAudioEffectsManager>() else {
            return false;
        };
        let mut effects: *mut AUDIO_EFFECT = core::ptr::null_mut();
        let mut n = 0u32;
        if manager.GetAudioEffects(&mut effects, &mut n).is_err() || effects.is_null() {
            return false;
        }
        let on = wave::echo_cancelling(
            std::slice::from_raw_parts(effects, n as usize)
                .iter()
                .map(|e| (e.id.to_u128(), e.state.0)),
        );
        CoTaskMemFree(Some(effects as *const _));
        on
    }
}

/// The microphone's thread: open, report, then hand each packet to the
/// sink until stopped.
fn record(
    cfg: AudioConfig,
    mut sink: AudioSink,
    stop: Arc<Event>,
    ready: mpsc::Sender<PlatformResult<Ready>>,
) {
    let _com = Com::init();
    let _mmcss = Mmcss::join();
    let started = open(eCapture, cfg.sample_rate, &cfg).and_then(|o| {
        // SAFETY: a service of the stream opened on this thread; starting it.
        let capture = unsafe { o.client.GetService::<IAudioCaptureClient>() }
            .map_err(err("the microphone stream"))?;
        // SAFETY: as above.
        unsafe { o.client.Start() }.map_err(err("the microphone stream"))?;
        Ok((o, capture))
    });
    let (o, capture) = match started {
        Ok(s) => s,
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    let _ = ready.send(Ok(Ready {
        device_rate: o.device_rate,
        device_channels: o.device_channels,
        latency_ns: 0,
        echo_cancel: cfg.voice_processing && echo_cancelling(&o.client),
    }));
    let mut samples: Vec<f32> = Vec::with_capacity(o.buffer_frames as usize);
    'stream: while device_or(&o.event, &stop) {
        loop {
            // SAFETY: packets of the running stream, each released after
            // it is copied; a packet is `frames` mono f32 samples.
            let more = unsafe {
                match capture.GetNextPacketSize() {
                    Ok(0) => false,
                    Ok(_) => {
                        let mut data: *mut u8 = core::ptr::null_mut();
                        let (mut frames, mut flags) = (0u32, 0u32);
                        if capture
                            .GetBuffer(&mut data, &mut frames, &mut flags, None, None)
                            .is_err()
                        {
                            break 'stream;
                        }
                        samples.clear();
                        if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                            samples.resize(frames as usize, 0.0);
                        } else {
                            let bytes = std::slice::from_raw_parts(data, frames as usize * 4);
                            samples.extend(
                                bytes
                                    .as_chunks::<4>()
                                    .0
                                    .iter()
                                    .map(|b| f32::from_ne_bytes(*b)),
                            );
                        }
                        let _ = capture.ReleaseBuffer(frames);
                        true
                    }
                    // The device went away: the stream ends.
                    Err(_) => break 'stream,
                }
            };
            if !more {
                break;
            }
            if !samples.is_empty() {
                sink(&samples);
            }
        }
    }
    // SAFETY: stops the stream this thread started.
    let _ = unsafe { o.client.Stop() };
}

/// Fill `frames` of the device's buffer from the reader.
fn fill(
    render: &IAudioRenderClient,
    reader: &mut PlaybackReader,
    scratch: &mut [f32],
    frames: u32,
    padding: u32,
    latency_hns: i64,
) -> bool {
    let out = &mut scratch[..frames as usize];
    let at = wave::presentation_ns(clock::now_ns(), padding, reader.rate(), latency_hns);
    reader.render(out, at);
    // SAFETY: the buffer Windows lends holds `frames` mono f32 frames
    // (4 bytes each); it is written in full and released at once.
    unsafe {
        let Ok(ptr) = render.GetBuffer(frames) else {
            return false;
        };
        core::ptr::copy_nonoverlapping(out.as_ptr().cast::<u8>(), ptr, frames as usize * 4);
        render.ReleaseBuffer(frames, 0).is_ok()
    }
}

/// The speaker's thread: open, prime, report, then top the buffer up each
/// time the device asks until stopped.
fn play(
    cfg: AudioConfig,
    mut reader: PlaybackReader,
    stop: Arc<Event>,
    ready: mpsc::Sender<PlatformResult<Ready>>,
) {
    let _com = Com::init();
    let _mmcss = Mmcss::join();
    let mut scratch = Vec::new();
    let started = open(eRender, reader.rate(), &cfg).and_then(|o| {
        // SAFETY: a service of the stream opened on this thread.
        let render = unsafe { o.client.GetService::<IAudioRenderClient>() }
            .map_err(err("the speaker stream"))?;
        scratch = vec![0f32; o.buffer_frames as usize];
        if !fill(
            &render,
            &mut reader,
            &mut scratch,
            o.buffer_frames,
            0,
            o.latency_hns,
        ) {
            return Err(PlatformError::Backend("the speaker's buffer".into()));
        }
        // SAFETY: starts the primed stream.
        unsafe { o.client.Start() }.map_err(err("the speaker stream"))?;
        Ok((o, render))
    });
    let (o, render) = match started {
        Ok(s) => s,
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    let _ = ready.send(Ok(Ready {
        device_rate: o.device_rate,
        device_channels: o.device_channels,
        latency_ns: wave::frames_ns(u64::from(o.buffer_frames), reader.rate())
            + o.latency_hns.max(0) as u64 * 100,
        echo_cancel: false,
    }));
    while device_or(&o.event, &stop) {
        // SAFETY: a getter on the running stream.
        let Ok(padding) = (unsafe { o.client.GetCurrentPadding() }) else {
            break;
        };
        let room = o.buffer_frames.saturating_sub(padding);
        if room > 0
            && !fill(
                &render,
                &mut reader,
                &mut scratch,
                room,
                padding,
                o.latency_hns,
            )
        {
            break;
        }
    }
    // SAFETY: stops the stream this thread started.
    let _ = unsafe { o.client.Stop() };
}

/// Start a direction's thread and wait until its stream runs (or fails).
fn start(
    name: &str,
    run: impl FnOnce(mpsc::Sender<PlatformResult<Ready>>) + Send + 'static,
) -> PlatformResult<(JoinHandle<()>, Ready)> {
    let (tx, rx) = mpsc::channel();
    let thread = std::thread::Builder::new()
        .name(name.into())
        .spawn(move || run(tx))
        .map_err(|e| PlatformError::Backend(format!("audio thread: {e}")))?;
    match rx.recv() {
        Ok(Ok(ready)) => Ok((thread, ready)),
        Ok(Err(e)) => {
            let _ = thread.join();
            Err(e)
        }
        Err(_) => {
            let _ = thread.join();
            Err(PlatformError::Backend(format!("{name} ended")))
        }
    }
}

fn endpoint_volume() -> PlatformResult<IAudioEndpointVolume> {
    let dev = device(eRender, eConsole)?;
    // SAFETY: activation of the device's volume interface on this thread.
    unsafe { dev.Activate(CLSCTX_ALL, None) }.map_err(err("the speaker's volume"))
}

/// Voice audio on Windows.
#[derive(Clone, Copy, Debug, Default)]
pub struct WasapiAudio;

impl PlatformAudio for WasapiAudio {
    fn start_duplex(
        &self,
        cfg: AudioConfig,
        capture: Option<AudioSink>,
        playback: Option<PlaybackReader>,
    ) -> PlatformResult<AudioStream> {
        let stop = Arc::new(Event::new(true)?);
        let mut threads = Vec::new();
        let mut info = AudioStreamInfo {
            input_rate: 0,
            input_channels: 0,
            output_rate: 0,
            voice_processing: false,
            output_latency_ns: 0,
        };
        let stop_all = |stop: &Event, threads: Vec<JoinHandle<()>>| {
            stop.set();
            for t in threads {
                let _ = t.join();
            }
        };
        if let Some(sink) = capture {
            let s = stop.clone();
            match start("deskmage-mic", move |tx| record(cfg, sink, s, tx)) {
                Ok((t, r)) => {
                    threads.push(t);
                    info.input_rate = r.device_rate;
                    info.input_channels = r.device_channels;
                    info.voice_processing = r.echo_cancel;
                }
                Err(e) => {
                    stop_all(&stop, threads);
                    return Err(e);
                }
            }
        }
        if let Some(reader) = playback {
            let s = stop.clone();
            match start("deskmage-speaker", move |tx| play(cfg, reader, s, tx)) {
                Ok((t, r)) => {
                    threads.push(t);
                    info.output_rate = r.device_rate;
                    info.output_latency_ns = r.latency_ns;
                }
                Err(e) => {
                    stop_all(&stop, threads);
                    return Err(e);
                }
            }
        }
        Ok(AudioStream {
            info,
            handle: StreamHandle::new(move || {
                stop.set();
                let me = std::thread::current().id();
                for t in threads {
                    if t.thread().id() != me {
                        let _ = t.join();
                    }
                }
            }),
        })
    }

    fn clock_ns(&self) -> u64 {
        clock::now_ns()
    }

    fn microphone_access(&self) -> MicAccess {
        super::system::microphone_access()
    }

    fn output_muted(&self) -> PlatformResult<bool> {
        let _com = Com::init();
        // SAFETY: a getter on the volume interface made on this thread.
        unsafe { endpoint_volume()?.GetMute() }
            .map(|m| m.as_bool())
            .map_err(err("the speaker's mute"))
    }

    fn set_output_muted(&self, muted: bool) -> PlatformResult<bool> {
        let _com = Com::init();
        let volume = endpoint_volume()?;
        // SAFETY: getter and setter on the volume interface made on this
        // thread; no event context.
        unsafe {
            if volume
                .GetMute()
                .map_err(err("the speaker's mute"))?
                .as_bool()
                == muted
            {
                return Ok(false);
            }
            volume
                .SetMute(muted, core::ptr::null())
                .map_err(err("the speaker's mute"))?;
        }
        Ok(true)
    }
}
