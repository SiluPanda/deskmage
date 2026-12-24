//! Audio plumbing every platform shares: the rings between real-time audio
//! callbacks and the rest of the process, the barge-in flush, PCM16 wire
//! conversion and sample-rate conversion.
//!
//! * [`playback`] builds the ring a device's render callback pulls model
//!   speech from. A flush (barge-in, Esc) is one atomic store: the next
//!   render callback skips everything queued, so speech stops within one
//!   device buffer plus the output latency. Each flush records when it was
//!   asked for and when its first silent sample reaches the speaker, so the
//!   latency is measured, not estimated.
//! * [`capture`] builds the ring a capture callback pushes microphone
//!   samples into, drained by an ordinary thread that wakes when they land.
//! * [`Resampler`] is a polyphase windowed-sinc rational resampler: device
//!   rates to the 16 kHz the endpointer and Gemini take, 16 kHz to the
//!   24 kHz OpenAI's realtime API takes.
//!
//! The rings are lock-free single-producer / single-consumer queues of
//! atomic samples: the real-time side never locks, allocates or waits.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::thread::Thread;

use thiserror::Error;
use tokio::sync::Notify;

/// The endpointer's and Gemini's input rate.
pub const VAD_RATE: u32 = 16_000;
/// The rate live models speak at (Gemini and OpenAI alike).
pub const MODEL_OUTPUT_RATE: u32 = 24_000;
/// OpenAI's realtime API takes 24 kHz PCM16 input only.
pub const OPENAI_INPUT_RATE: u32 = 24_000;

// ------------------------------------------------------------------ ring

/// Lock-free SPSC ring of f32 samples stored as atomic bit patterns.
#[derive(Debug)]
struct Ring {
    buf: Box<[AtomicU32]>,
    mask: u64,
    /// Samples ever written (producer only).
    write: AtomicU64,
    /// Samples ever consumed (consumer only).
    read: AtomicU64,
}

impl Ring {
    fn with_capacity(min: usize) -> Self {
        let cap = min.max(2).next_power_of_two();
        Self {
            buf: (0..cap).map(|_| AtomicU32::new(0)).collect(),
            mask: cap as u64 - 1,
            write: AtomicU64::new(0),
            read: AtomicU64::new(0),
        }
    }

    fn capacity(&self) -> usize {
        self.buf.len()
    }

    fn len(&self) -> usize {
        let r = self.read.load(Ordering::Acquire);
        let w = self.write.load(Ordering::Acquire);
        w.saturating_sub(r) as usize
    }

    fn free(&self) -> usize {
        self.capacity() - self.len().min(self.capacity())
    }

    /// Producer: append what fits; returns how many were taken.
    fn push(&self, samples: &[f32]) -> usize {
        let w = self.write.load(Ordering::Relaxed);
        let r = self.read.load(Ordering::Acquire);
        let free = self.capacity() - (w - r) as usize;
        let n = free.min(samples.len());
        for (i, s) in samples[..n].iter().enumerate() {
            self.buf[((w + i as u64) & self.mask) as usize].store(s.to_bits(), Ordering::Relaxed);
        }
        self.write.store(w + n as u64, Ordering::Release);
        n
    }

    /// Consumer: take up to `out.len()` samples; returns how many.
    fn pop(&self, out: &mut [f32]) -> usize {
        let r = self.read.load(Ordering::Relaxed);
        let w = self.write.load(Ordering::Acquire);
        let n = ((w - r) as usize).min(out.len());
        for (i, o) in out[..n].iter_mut().enumerate() {
            *o = f32::from_bits(
                self.buf[((r + i as u64) & self.mask) as usize].load(Ordering::Relaxed),
            );
        }
        self.read.store(r + n as u64, Ordering::Release);
        n
    }

    /// Consumer: drop everything written before `to`.
    fn skip_to(&self, to: u64) -> u64 {
        let r = self.read.load(Ordering::Relaxed);
        let to = to.min(self.write.load(Ordering::Acquire));
        if to > r {
            self.read.store(to, Ordering::Release);
            to - r
        } else {
            0
        }
    }
}

/// A thread parked until a real-time callback wakes it. Waking is one
/// atomic swap and, only when the thread is actually waiting, an unpark.
#[derive(Debug, Default)]
struct Waker {
    waiting: AtomicBool,
    thread: OnceLock<Thread>,
}

/// The waker and its waiter each store, then load what the other stored:
/// the waker the samples (or room) it made, then `waiting`; the waiter
/// `waiting`, then the ring. Release and acquire do not order a store before
/// a later load (on Arm, nor on x86), so each could read the other's old
/// value: the waiter sleeps on an empty-looking ring while the waker sees
/// no one waiting. A playback writer then waited for room that no later
/// render announced. A sequentially consistent fence on both sides forbids
/// that outcome: at least one of them sees the other's store. The fence is
/// a barrier instruction, real-time safe.
fn store_load_fence() {
    std::sync::atomic::fence(Ordering::SeqCst);
}

impl Waker {
    fn wake(&self) {
        store_load_fence();
        if self.waiting.load(Ordering::Acquire)
            && self.waiting.swap(false, Ordering::AcqRel)
            && let Some(t) = self.thread.get()
        {
            t.unpark();
        }
    }

    /// Announce a wait; the caller then re-checks its condition.
    fn announce(&self) {
        self.waiting.store(true, Ordering::Release);
        store_load_fence();
    }
}

// -------------------------------------------------------------- playback

/// How many samples a flush dropped, and its sequence number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Flush {
    pub seq: u64,
    pub dropped: u64,
}

/// Counters a playback stream keeps.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PlaybackStats {
    pub renders: u64,
    /// Samples rendered from the ring.
    pub played: u64,
    /// Samples flushes removed before they were rendered.
    pub skipped: u64,
    pub flushes: u64,
    /// Latency of the last applied flush: from the request to the moment
    /// the first sample after it reaches the speaker (ns, device clock).
    pub last_flush_ns: Option<u64>,
}

#[derive(Debug)]
struct Item {
    id: u64,
    start: u64,
    /// Where a flush cut it off (nothing after this was heard).
    cut: Option<u64>,
}

#[derive(Debug)]
struct PlaybackShared {
    rate: u32,
    ring: Ring,
    skip_to: AtomicU64,
    flushes: AtomicU64,
    applied: AtomicU64,
    flush_req_ns: AtomicU64,
    flush_audible_ns: AtomicU64,
    renders: AtomicU64,
    /// Samples output to the device (excludes skipped ones).
    played: AtomicU64,
    skipped: AtomicU64,
    space_waker: Waker,
    space: Notify,
    closed: AtomicBool,
    items: Mutex<VecDeque<Item>>,
}

impl Drop for PlaybackShared {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Release);
        if let Some(t) = self.space_waker.thread.get() {
            t.unpark();
        }
    }
}

/// Producer half: the voice session pushes model speech here.
#[derive(Debug)]
pub struct PlaybackWriter {
    shared: Arc<PlaybackShared>,
    /// Flushes there had been when the current utterance began.
    item_flushes: u64,
}

/// What became of samples offered to the current utterance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ItemPush {
    /// This many were queued: all of them, unless the stream closed.
    Queued(usize),
    /// A flush (barge-in) cut the utterance: nothing more of it plays.
    Cut,
}

/// Consumer half: the device's render callback pulls from here. Real-time
/// safe: no locks, no allocation, no waiting.
#[derive(Debug)]
pub struct PlaybackReader {
    shared: Arc<PlaybackShared>,
    /// Flushes this reader has applied.
    applied: u64,
}

/// Shared control: flush, progress, stats. Cheap to clone; every method
/// is safe to call from any thread, including an event-tap callback.
#[derive(Clone, Debug)]
pub struct Playback {
    shared: Arc<PlaybackShared>,
}

/// A playback ring of `capacity` samples at `rate` Hz.
pub fn playback(rate: u32, capacity: usize) -> (PlaybackWriter, PlaybackReader, Playback) {
    let shared = Arc::new(PlaybackShared {
        rate,
        ring: Ring::with_capacity(capacity),
        skip_to: AtomicU64::new(0),
        flushes: AtomicU64::new(0),
        applied: AtomicU64::new(0),
        flush_req_ns: AtomicU64::new(0),
        flush_audible_ns: AtomicU64::new(0),
        renders: AtomicU64::new(0),
        played: AtomicU64::new(0),
        skipped: AtomicU64::new(0),
        space_waker: Waker::default(),
        space: Notify::new(),
        closed: AtomicBool::new(false),
        items: Mutex::new(VecDeque::new()),
    });
    // The pump: the render callback unparks it when space frees up, and it
    // wakes the async writer (the callback itself must not touch tokio).
    let weak: Weak<PlaybackShared> = Arc::downgrade(&shared);
    let pump = std::thread::Builder::new()
        .name("deskmage-playback-pump".into())
        .spawn(move || {
            loop {
                std::thread::park();
                let Some(s) = weak.upgrade() else { return };
                if s.closed.load(Ordering::Acquire) {
                    s.space.notify_waiters();
                    return;
                }
                s.space.notify_waiters();
            }
        })
        .expect("spawn the playback pump thread");
    let _ = shared.space_waker.thread.set(pump.thread().clone());
    (
        PlaybackWriter {
            shared: shared.clone(),
            item_flushes: 0,
        },
        PlaybackReader {
            shared: shared.clone(),
            applied: 0,
        },
        Playback { shared },
    )
}

impl PlaybackWriter {
    pub fn rate(&self) -> u32 {
        self.shared.rate
    }

    /// Mark the start of utterance `id` (e.g. a model response item) at
    /// the current end of the queue, for [`Playback::played_of`].
    pub fn begin_item(&mut self, id: u64) {
        let mut items = self.shared.items.lock().expect("items lock");
        let start = self.shared.ring.write.load(Ordering::Acquire);
        self.item_flushes = self.shared.flushes.load(Ordering::Acquire);
        items.push_back(Item {
            id,
            start,
            cut: None,
        });
        while items.len() > 64 {
            items.pop_front();
        }
    }

    /// Queue what fits; returns how many samples were taken.
    pub fn push(&mut self, samples: &[f32]) -> usize {
        self.shared.ring.push(samples)
    }

    /// Queue what fits of the current utterance (see
    /// [`begin_item`](Self::begin_item)), or `None` if a flush has cut it
    /// since it began. Atomic with respect to [`Playback::flush`]: samples
    /// are either queued before a flush, which then drops them, or refused
    /// after it. So once the user barges in, no later sample of the reply
    /// they interrupted can play, however the threads interleave.
    pub fn try_push_item(&mut self, samples: &[f32]) -> Option<usize> {
        let _items = self.shared.items.lock().expect("items lock");
        (self.shared.flushes.load(Ordering::Acquire) == self.item_flushes)
            .then(|| self.shared.ring.push(samples))
    }

    /// [`try_push_item`](Self::try_push_item) for all of `samples`,
    /// waiting for the device to make room as needed.
    pub async fn push_item(&mut self, mut samples: &[f32]) -> ItemPush {
        let total = samples.len();
        while !samples.is_empty() {
            let Some(n) = self.try_push_item(samples) else {
                return ItemPush::Cut;
            };
            samples = &samples[n..];
            if samples.is_empty()
                || !self
                    .wait_space(samples.len().min(self.capacity() / 2))
                    .await
            {
                break;
            }
        }
        ItemPush::Queued(total - samples.len())
    }

    /// Queue everything, waiting for the device to make room as needed.
    /// Returns early (with what was queued) if the stream closes.
    pub async fn push_all(&mut self, mut samples: &[f32]) -> usize {
        let total = samples.len();
        while !samples.is_empty() {
            let n = self.push(samples);
            samples = &samples[n..];
            if samples.is_empty()
                || !self
                    .wait_space(samples.len().min(self.capacity() / 2))
                    .await
            {
                break;
            }
        }
        total - samples.len()
    }

    /// Wait until `n` samples fit. `false` once the stream is closed (by
    /// [`close`](Self::close), or because the device side was dropped).
    pub async fn wait_space(&self, n: usize) -> bool {
        let s = &self.shared;
        let n = n.min(s.ring.capacity());
        loop {
            if s.closed.load(Ordering::Acquire) {
                return false;
            }
            if s.ring.free() >= n {
                return true;
            }
            let notified = s.space.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            s.space_waker.announce();
            if s.ring.free() >= n || s.closed.load(Ordering::Acquire) {
                continue;
            }
            notified.await;
        }
    }

    pub fn capacity(&self) -> usize {
        self.shared.ring.capacity()
    }

    /// End of stream: wake anyone waiting for space.
    pub fn close(&self) {
        self.shared.closed.store(true, Ordering::Release);
        self.shared.space.notify_waiters();
    }
}

impl Drop for PlaybackReader {
    /// The device stopped: nothing will make room any more, so writers
    /// waiting for it are released.
    fn drop(&mut self) {
        self.shared.closed.store(true, Ordering::Release);
        self.shared.space.notify_waiters();
    }
}

impl PlaybackReader {
    /// Fill `out` from the queue, silence after it. `presentation_ns` is
    /// when `out[0]` will reach the speaker, on the clock
    /// [`Playback::flush`] was given. Returns samples taken from the queue.
    pub fn render(&mut self, out: &mut [f32], presentation_ns: u64) -> usize {
        let s = &self.shared;
        s.renders.fetch_add(1, Ordering::Relaxed);
        let flushes = s.flushes.load(Ordering::Acquire);
        let mut freed = 0;
        if flushes != self.applied {
            freed = s.ring.skip_to(s.skip_to.load(Ordering::Acquire));
            s.skipped.fetch_add(freed, Ordering::Relaxed);
            self.applied = flushes;
            s.flush_audible_ns.store(presentation_ns, Ordering::Relaxed);
            s.applied.store(flushes, Ordering::Release);
        }
        let n = s.ring.pop(out);
        for o in &mut out[n..] {
            *o = 0.0;
        }
        s.played.fetch_add(n as u64, Ordering::Relaxed);
        if n > 0 || freed > 0 {
            s.space_waker.wake();
        }
        n
    }

    pub fn rate(&self) -> u32 {
        self.shared.rate
    }
}

impl Playback {
    pub fn rate(&self) -> u32 {
        self.shared.rate
    }

    /// Drop everything queued. Takes effect at the next render callback;
    /// `now_ns` is the request time on the device clock (for the measured
    /// latency in [`PlaybackStats::last_flush_ns`]).
    pub fn flush(&self, now_ns: u64) -> Flush {
        let s = &self.shared;
        // Under the items lock, so a writer's push of the current utterance
        // is wholly before this flush or refused after it.
        let mut items = s.items.lock().expect("items lock");
        let w = s.ring.write.load(Ordering::Acquire);
        let read = s.ring.read.load(Ordering::Acquire);
        let queued = w.saturating_sub(read);
        // Everything not yet rendered is cut (the buffer being rendered
        // right now still plays: at most one device period).
        let starts: Vec<u64> = items.iter().map(|i| i.start).collect();
        for (k, item) in items.iter_mut().enumerate() {
            let end = starts.get(k + 1).copied().unwrap_or(w);
            if end > read && item.cut.is_none() {
                item.cut = Some(read.max(item.start));
            }
        }
        s.skip_to.fetch_max(w, Ordering::AcqRel);
        s.flush_req_ns.store(now_ns, Ordering::Relaxed);
        let seq = s.flushes.fetch_add(1, Ordering::AcqRel) + 1;
        drop(items);
        Flush {
            seq,
            dropped: queued,
        }
    }

    /// Samples waiting to be rendered.
    pub fn queued(&self) -> usize {
        self.shared.ring.len()
    }

    /// Something is queued for the speaker.
    pub fn is_speaking(&self) -> bool {
        self.queued() > 0
    }

    /// Samples output to the device so far (flushed ones excluded).
    pub fn rendered(&self) -> u64 {
        self.shared.played.load(Ordering::Acquire)
    }

    /// Milliseconds of utterance `id` played so far: what the user heard,
    /// up to the device's output latency (and, for an utterance a flush
    /// cut, up to the one device buffer that was already being rendered).
    /// `None` for an unknown item.
    pub fn played_ms(&self, id: u64) -> Option<u64> {
        let items = self.shared.items.lock().expect("items lock");
        let pos = items.iter().position(|i| i.id == id)?;
        let item = &items[pos];
        let end = items.get(pos + 1).map_or(u64::MAX, |n| n.start);
        let upto = item.cut.unwrap_or(end);
        let read = self.shared.ring.read.load(Ordering::Acquire);
        let heard = read.clamp(item.start, upto.max(item.start)) - item.start;
        Some(heard * 1000 / u64::from(self.shared.rate.max(1)))
    }

    pub fn stats(&self) -> PlaybackStats {
        let s = &self.shared;
        let flushes = s.flushes.load(Ordering::Acquire);
        let applied = s.applied.load(Ordering::Acquire);
        let last_flush_ns = (flushes > 0 && applied == flushes).then(|| {
            s.flush_audible_ns
                .load(Ordering::Relaxed)
                .saturating_sub(s.flush_req_ns.load(Ordering::Relaxed))
        });
        PlaybackStats {
            renders: s.renders.load(Ordering::Relaxed),
            played: s.played.load(Ordering::Acquire),
            skipped: s.skipped.load(Ordering::Relaxed),
            flushes,
            last_flush_ns,
        }
    }
}

/// Measure barge-in on a running device: flush `trials` times while the
/// queue holds silence (only silence: this never makes a sound), each at a
/// different phase of the device's render period. Returns each flush's
/// latency in ns, from the request to the first sample after it reaching
/// the speaker. `clock` is the platform's audio clock
/// ([`PlatformAudio::clock_ns`](crate::platform::PlatformAudio::clock_ns)).
pub async fn measure_flushes(
    clock: &(dyn Fn() -> u64 + Sync),
    w: &mut PlaybackWriter,
    ctl: &Playback,
    trials: u64,
) -> Result<Vec<u64>, String> {
    const WAIT: std::time::Duration = std::time::Duration::from_secs(3);
    // Spread the requests over 11 ms, a whole render period at the usual
    // 512-frame IO buffer (several at smaller ones).
    let spread_ns = 11_000_000;
    let silence = vec![0.0f32; w.capacity() + w.capacity() / 2];
    let mut out = Vec::new();
    for i in 0..trials {
        // Fills the ring and returns as the device drains it: just after
        // a render callback.
        let queued = tokio::time::timeout(WAIT, w.push_all(&silence))
            .await
            .map_err(|_| "the device stopped rendering")?;
        if queued < silence.len() {
            return Err("the device went away".into());
        }
        // Busy-wait to shift the request's phase (a measurement offset,
        // not synchronization).
        let at = clock() + i * spread_ns / trials.max(1);
        while clock() < at {
            std::hint::spin_loop();
        }
        if ctl.queued() == 0 {
            return Err(format!("trial {i}: the queue ran dry"));
        }
        ctl.flush(clock());
        // The next render callback applies it, emptying the ring.
        let emptied = tokio::time::timeout(WAIT, w.wait_space(w.capacity()))
            .await
            .map_err(|_| "the flush was never applied")?;
        if !emptied {
            return Err("the device went away".into());
        }
        out.push(
            ctl.stats()
                .last_flush_ns
                .ok_or("the latest flush was not applied")?,
        );
    }
    Ok(out)
}

// --------------------------------------------------------------- capture

/// Producer half of a capture ring: the device's capture callback.
#[derive(Debug)]
pub struct CaptureWriter {
    shared: Arc<CaptureShared>,
}

/// Consumer half: an ordinary thread that sleeps until samples land.
#[derive(Debug)]
pub struct CaptureReader {
    shared: Arc<CaptureShared>,
}

#[derive(Debug)]
struct CaptureShared {
    rate: u32,
    ring: Ring,
    waker: Waker,
    dropped: AtomicU64,
    closed: AtomicBool,
    /// Device clock time of the newest sample pushed (ns).
    last_ns: AtomicU64,
}

/// A capture ring holding `capacity` samples at `rate` Hz.
pub fn capture(rate: u32, capacity: usize) -> (CaptureWriter, CaptureReader) {
    let shared = Arc::new(CaptureShared {
        rate,
        ring: Ring::with_capacity(capacity),
        waker: Waker::default(),
        dropped: AtomicU64::new(0),
        closed: AtomicBool::new(false),
        last_ns: AtomicU64::new(0),
    });
    (
        CaptureWriter {
            shared: shared.clone(),
        },
        CaptureReader { shared },
    )
}

impl CaptureWriter {
    /// Real-time safe. `end_ns` is the device time just after the last
    /// sample. Samples that do not fit are dropped and counted.
    pub fn push(&mut self, samples: &[f32], end_ns: u64) {
        let s = &self.shared;
        let n = s.ring.push(samples);
        if n < samples.len() {
            s.dropped
                .fetch_add((samples.len() - n) as u64, Ordering::Relaxed);
        }
        s.last_ns.store(end_ns, Ordering::Relaxed);
        s.waker.wake();
    }

    pub fn close(&self) {
        self.shared.closed.store(true, Ordering::Release);
        self.shared.waker.waiting.store(true, Ordering::Release);
        self.shared.waker.wake();
    }
}

impl Drop for CaptureWriter {
    fn drop(&mut self) {
        self.close();
    }
}

impl CaptureReader {
    pub fn rate(&self) -> u32 {
        self.shared.rate
    }

    /// Block until samples are available; fill `out` with up to its length.
    /// Returns 0 only once the writer has closed and everything was read.
    /// Must be called from one thread (the one that parks).
    pub fn read_blocking(&mut self, out: &mut [f32]) -> usize {
        let s = &self.shared;
        let _ = s.waker.thread.set(std::thread::current());
        loop {
            let n = s.ring.pop(out);
            if n > 0 {
                return n;
            }
            if s.closed.load(Ordering::Acquire) {
                return s.ring.pop(out);
            }
            s.waker.announce();
            // Re-check after announcing the wait: a push in between has
            // either been seen here or will unpark us.
            if s.ring.len() > 0 || s.closed.load(Ordering::Acquire) {
                s.waker.waiting.store(false, Ordering::Release);
                continue;
            }
            std::thread::park();
        }
    }

    /// Samples dropped because the reader fell behind.
    pub fn dropped(&self) -> u64 {
        self.shared.dropped.load(Ordering::Relaxed)
    }

    /// Device time (ns) just after the newest sample pushed.
    pub fn last_ns(&self) -> u64 {
        self.shared.last_ns.load(Ordering::Relaxed)
    }
}

// ------------------------------------------------------------------- PCM

#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum PcmError {
    #[error("PCM16 data has an odd number of bytes ({0})")]
    OddLength(usize),
}

/// f32 samples (clamped to ±1) to little-endian PCM16.
pub fn f32_to_pcm16le(samples: &[f32], out: &mut Vec<u8>) {
    out.reserve(samples.len() * 2);
    for &s in samples {
        let v = (s.clamp(-1.0, 1.0) * 32767.0).round() as i16;
        out.extend_from_slice(&v.to_le_bytes());
    }
}

/// Little-endian PCM16 to f32 samples in `[-1, 1)`.
pub fn pcm16le_to_f32(bytes: &[u8], out: &mut Vec<f32>) -> Result<(), PcmError> {
    if !bytes.len().is_multiple_of(2) {
        return Err(PcmError::OddLength(bytes.len()));
    }
    out.reserve(bytes.len() / 2);
    let (pairs, _) = bytes.as_chunks::<2>();
    out.extend(
        pairs
            .iter()
            .map(|b| f32::from(i16::from_le_bytes(*b)) / 32768.0),
    );
    Ok(())
}

// ------------------------------------------------------------- resampler

fn gcd(a: u64, b: u64) -> u64 {
    if b == 0 { a } else { gcd(b, a % b) }
}

/// Streaming rational resampler (polyphase windowed sinc, Blackman
/// window). Output for any chunking of the input is identical. The delay
/// is half the filter, `taps / 2` input samples.
#[derive(Clone, Debug)]
pub struct Resampler {
    in_rate: u32,
    out_rate: u32,
    /// Upsampling and downsampling factors.
    l: u64,
    m: u64,
    taps: usize,
    /// Phase-major coefficients: `h[p * taps + k]`.
    h: Vec<f32>,
    /// Input history, `hist[0]` being absolute input index `base`.
    hist: Vec<f32>,
    base: u64,
    /// Position of the next output, in 1/L input samples.
    pos: u64,
}

impl Resampler {
    /// Taps per phase: enough for > 70 dB stopband at speech rates.
    pub const TAPS: usize = 32;

    pub fn new(in_rate: u32, out_rate: u32) -> Self {
        assert!(in_rate > 0 && out_rate > 0, "sample rates must be positive");
        let g = gcd(u64::from(in_rate), u64::from(out_rate)).max(1);
        let (l, m) = (u64::from(out_rate) / g, u64::from(in_rate) / g);
        let taps = if l == m { 1 } else { Self::TAPS };
        // The history logic keeps `taps - 1` samples between outputs: fine
        // for any ratio below `taps` (e.g. 192 kHz to 16 kHz is 12).
        assert!(
            l == m || m < l * taps as u64,
            "{in_rate} Hz to {out_rate} Hz is too steep"
        );
        let mut h = vec![0.0f32; l as usize * taps];
        if l == m {
            h[0] = 1.0;
        } else {
            let n = l as usize * taps;
            let c = (n as f64 - 1.0) / 2.0;
            // Cutoff a little below the lower Nyquist, at the upsampled rate.
            let fc = 0.5 / (l.max(m) as f64) * 0.92;
            let proto: Vec<f64> = (0..n)
                .map(|i| {
                    let x = i as f64 - c;
                    let sinc = if x == 0.0 {
                        2.0 * fc
                    } else {
                        (2.0 * std::f64::consts::PI * fc * x).sin() / (std::f64::consts::PI * x)
                    };
                    let t = i as f64 / (n as f64 - 1.0).max(1.0);
                    let w = 0.42 - 0.5 * (2.0 * std::f64::consts::PI * t).cos()
                        + 0.08 * (4.0 * std::f64::consts::PI * t).cos();
                    sinc * w
                })
                .collect();
            // Polyphase split, each phase normalized to unit DC gain.
            for p in 0..l as usize {
                let sum: f64 = (0..taps).map(|k| proto[p + k * l as usize]).sum();
                for k in 0..taps {
                    let v = proto[p + k * l as usize];
                    h[p * taps + k] = if sum.abs() > 1e-12 {
                        (v / sum) as f32
                    } else {
                        0.0
                    };
                }
            }
        }
        Self {
            in_rate,
            out_rate,
            l,
            m,
            taps,
            h,
            hist: vec![0.0; taps.saturating_sub(1)],
            base: 0,
            // Start once the history holds `taps - 1` (zero) samples.
            pos: (taps.saturating_sub(1) as u64) * l,
        }
    }

    pub fn in_rate(&self) -> u32 {
        self.in_rate
    }

    pub fn out_rate(&self) -> u32 {
        self.out_rate
    }

    /// Resample `input`, appending to `out`.
    pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        self.hist.extend_from_slice(input);
        let avail = self.base + self.hist.len() as u64;
        out.reserve((input.len() as u64 * self.l / self.m.max(1) + 1) as usize);
        loop {
            let i = self.pos / self.l;
            if i >= avail {
                break;
            }
            let p = (self.pos % self.l) as usize;
            let coeffs = &self.h[p * self.taps..(p + 1) * self.taps];
            let newest = (i - self.base) as usize;
            let mut acc = 0.0f32;
            for (k, c) in coeffs.iter().enumerate() {
                acc += c * self.hist[newest - k];
            }
            out.push(acc);
            self.pos += self.m;
        }
        // Keep the `taps - 1` samples before the next output's newest one.
        let next_newest = self.pos / self.l;
        let keep_from = next_newest
            .saturating_sub(self.taps as u64 - 1)
            .max(self.base);
        let drop = (keep_from - self.base) as usize;
        if drop > 0 {
            self.hist.drain(..drop.min(self.hist.len()));
            self.base += drop as u64;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn sine(rate: u32, hz: f32, n: usize) -> Vec<f32> {
        (0..n)
            .map(|i| (2.0 * std::f32::consts::PI * hz * i as f32 / rate as f32).sin() * 0.5)
            .collect()
    }

    /// Amplitude of `hz` in `x` (single-bin DFT), and the total RMS.
    fn tone(x: &[f32], rate: u32, hz: f32) -> (f32, f32) {
        let (mut re, mut im) = (0.0f64, 0.0f64);
        for (i, &v) in x.iter().enumerate() {
            let a = 2.0 * std::f64::consts::PI * f64::from(hz) * i as f64 / f64::from(rate);
            re += f64::from(v) * a.cos();
            im += f64::from(v) * a.sin();
        }
        let amp = (2.0 * (re * re + im * im).sqrt() / x.len() as f64) as f32;
        let rms = (x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32).sqrt();
        (amp, rms)
    }

    #[test]
    fn resampling_keeps_a_tone_and_rejects_aliases() {
        for (from, to) in [
            (48_000, 16_000),
            (44_100, 16_000),
            (16_000, 24_000),
            (24_000, 16_000),
        ] {
            let mut r = Resampler::new(from, to);
            let x = sine(from, 1000.0, from as usize);
            let mut y = Vec::new();
            r.process(&x, &mut y);
            let expect = (x.len() as u64 * u64::from(to) / u64::from(from)) as isize;
            assert!(
                (y.len() as isize - expect).abs() <= 2,
                "{from}->{to}: {} vs {expect}",
                y.len()
            );
            // Skip the filter's warm-up.
            let (amp, rms) = tone(&y[200..], to, 1000.0);
            assert!((amp - 0.5).abs() < 0.01, "{from}->{to}: amplitude {amp}");
            // Everything is the tone: no imaging or aliasing energy left.
            let ideal = 0.5 / 2f32.sqrt();
            assert!(
                (rms - ideal).abs() < 0.005,
                "{from}->{to}: rms {rms} vs {ideal}"
            );
        }
        // A tone above the output Nyquist is removed, not folded back.
        let mut r = Resampler::new(48_000, 16_000);
        let mut y = Vec::new();
        r.process(&sine(48_000, 11_000.0, 48_000), &mut y);
        let (_, rms) = tone(&y[200..], 16_000, 5_000.0);
        assert!(rms < 0.002, "alias energy {rms}");
    }

    #[test]
    fn equal_rates_pass_through() {
        let mut r = Resampler::new(16_000, 16_000);
        let x = sine(16_000, 440.0, 1000);
        let mut y = Vec::new();
        r.process(&x, &mut y);
        assert_eq!(y, x);
    }

    proptest! {
        #[test]
        fn resampling_is_chunking_invariant(chunks in proptest::collection::vec(1usize..900, 1..20)) {
            let x = sine(48_000, 700.0, chunks.iter().sum());
            let mut whole = Vec::new();
            Resampler::new(48_000, 16_000).process(&x, &mut whole);
            let mut r = Resampler::new(48_000, 16_000);
            let mut parts = Vec::new();
            let mut at = 0;
            for c in chunks {
                r.process(&x[at..at + c], &mut parts);
                at += c;
            }
            prop_assert_eq!(whole, parts);
        }
    }

    #[test]
    fn pcm16_round_trips_and_rejects_odd_lengths() {
        let x = [0.0, 0.5, -0.5, 1.0, -1.0, 2.0];
        let mut b = Vec::new();
        f32_to_pcm16le(&x, &mut b);
        assert_eq!(b.len(), 12);
        let mut y = Vec::new();
        pcm16le_to_f32(&b, &mut y).unwrap();
        for (a, b) in x.iter().zip(&y) {
            assert!((a.clamp(-1.0, 1.0) - b).abs() < 1e-4, "{a} {b}");
        }
        assert_eq!(pcm16le_to_f32(&b[..3], &mut y), Err(PcmError::OddLength(3)));
    }

    /// A simulated device: 256-sample buffers at 24 kHz (10.67 ms), each
    /// presented 11.6 ms after its callback, as measured on an M4 with
    /// voice processing on.
    struct Device {
        reader: PlaybackReader,
        now_ns: u64,
        period_ns: u64,
        lead_ns: u64,
        out: Vec<f32>,
    }

    impl Device {
        fn new(reader: PlaybackReader) -> Self {
            Self {
                reader,
                now_ns: 0,
                period_ns: 10_666_667,
                lead_ns: 11_600_000,
                out: vec![0.0; 256],
            }
        }
        fn tick(&mut self) -> usize {
            self.now_ns += self.period_ns;
            let at = self.now_ns + self.lead_ns;
            self.reader.render(&mut self.out, at)
        }
    }

    #[test]
    fn a_flush_silences_the_next_buffer_and_measures_when() {
        let (mut w, r, ctl) = playback(24_000, 48_000);
        let mut dev = Device::new(r);
        w.begin_item(7);
        assert_eq!(w.push(&vec![0.25; 24_000]), 24_000);
        for _ in 0..10 {
            assert_eq!(dev.tick(), 256);
        }
        assert_eq!(ctl.played_ms(7), Some(2560 * 1000 / 24_000));
        // Barge-in 3 ms after a callback.
        let asked = dev.now_ns + 3_000_000;
        let f = ctl.flush(asked);
        assert_eq!(f.dropped, 24_000 - 2560);
        assert_eq!(dev.tick(), 0, "the next buffer is silent");
        assert!(dev.out.iter().all(|&s| s == 0.0));
        let ns = ctl.stats().last_flush_ns.unwrap();
        // Next callback (7.67 ms later) + its 11.6 ms lead.
        assert_eq!(ns, dev.now_ns + dev.lead_ns - asked);
        assert!(ns < 30_000_000);
        // What was heard stays as it was.
        assert_eq!(ctl.played_ms(7), Some(106));
        // New speech after the flush plays.
        w.begin_item(8);
        w.push(&[0.5; 100]);
        assert_eq!(dev.tick(), 100);
        assert_eq!(ctl.played_ms(8), Some(4));
    }

    #[test]
    fn the_worst_case_flush_is_two_buffers_plus_the_lead() {
        let (mut w, r, ctl) = playback(24_000, 48_000);
        let mut dev = Device::new(r);
        w.push(&vec![0.1; 10_000]);
        dev.tick();
        // Asked right after a callback: waits a whole period.
        let asked = dev.now_ns + 1;
        ctl.flush(asked);
        dev.tick();
        let ns = ctl.stats().last_flush_ns.unwrap();
        assert!(ns <= dev.period_ns + dev.lead_ns, "{ns}");
    }

    #[test]
    fn flushes_from_another_thread_race_safely_with_rendering() {
        let (mut w, r, ctl) = playback(24_000, 1 << 16);
        let renderer = std::thread::spawn(move || {
            let mut dev = Device::new(r);
            let mut total = 0;
            for _ in 0..4000 {
                total += dev.tick();
            }
            total
        });
        let mut pushed = 0u64;
        for i in 0..4000 {
            pushed += w.push(&[0.3; 64]) as u64;
            if i % 50 == 0 {
                ctl.flush(i);
            }
        }
        let played = renderer.join().unwrap() as u64;
        let st = ctl.stats();
        assert_eq!(played, st.played);
        // Every sample was played, skipped by a flush or is still queued
        // (a flush the renderer never got to apply skips nothing).
        assert_eq!(st.played + st.skipped + ctl.queued() as u64, pushed);
    }

    #[test]
    fn no_sample_of_a_cut_utterance_plays_however_the_threads_interleave() {
        for round in 0..300 {
            let (mut w, mut r, ctl) = playback(24_000, 4096);
            w.begin_item(1);
            // The reply streams in on one thread while the user barges in
            // on another.
            let writer = std::thread::spawn(move || {
                let mut queued = 0;
                while let Some(n) = w.try_push_item(&[1.0; 16]) {
                    queued += n;
                    std::hint::spin_loop();
                }
                (w, queued)
            });
            if round % 2 == 0 {
                std::thread::yield_now();
            }
            let cut = ctl.flush(0);
            let (mut w, queued) = writer.join().unwrap();
            assert_eq!(cut.dropped as usize, queued, "the flush dropped all of it");
            assert_eq!(w.try_push_item(&[1.0; 16]), None, "still cut");
            // The next render applies the flush: silence, never the cut
            // reply.
            let mut out = vec![9.0; 8192];
            assert_eq!(r.render(&mut out, 0), 0);
            assert!(out.iter().all(|&v| v == 0.0), "round {round}");
            assert_eq!(ctl.played_ms(1), Some(0), "none of it was heard");
            // The next reply plays.
            w.begin_item(2);
            assert_eq!(w.try_push_item(&[2.0; 32]), Some(32));
            assert_eq!(r.render(&mut out, 0), 32);
            assert!(out[..32].iter().all(|&v| v == 2.0), "round {round}");
            assert!(out[32..].iter().all(|&v| v == 0.0));
        }
    }

    #[tokio::test]
    async fn pushing_an_utterance_waits_for_space_and_stops_at_a_flush() {
        let (mut w, r, ctl) = playback(24_000, 1024);
        let renderer = std::thread::spawn(move || {
            let mut dev = Device::new(r);
            let mut total = 0;
            while total < 3_000 {
                total += dev.tick();
                std::thread::yield_now();
            }
            dev
        });
        w.begin_item(7);
        assert_eq!(
            w.push_item(&vec![0.2; 3_000]).await,
            ItemPush::Queued(3_000)
        );
        let dev = renderer.join().unwrap();
        ctl.flush(0);
        assert_eq!(w.push_item(&[0.2; 10]).await, ItemPush::Cut);
        drop(dev);
    }

    #[tokio::test]
    async fn a_writer_waits_for_space_without_polling() {
        let (mut w, r, ctl) = playback(24_000, 1024);
        let renderer = std::thread::spawn(move || {
            let mut dev = Device::new(r);
            let mut total = 0;
            while total < 10_000 {
                total += dev.tick();
                std::thread::yield_now();
            }
            total
        });
        // Ten times the ring: only possible if the renderer's progress wakes us.
        let queued = w.push_all(&vec![0.2; 10_000]).await;
        assert_eq!(queued, 10_000);
        renderer.join().unwrap();
        assert_eq!(ctl.rendered(), 10_000);
    }

    #[tokio::test]
    async fn a_writer_waiting_for_room_wakes_on_the_render_that_makes_it() {
        // The handshake, step by step: the writer announces its wait, and
        // only then does the device make room, once, and never again.
        let (mut w, mut r, _ctl) = playback(24_000, 256);
        assert_eq!(w.push(&[0.1; 256]), 256);
        let shared = w.shared.clone();
        let waiting = tokio::spawn(async move { w.wait_space(128).await });
        while !shared.space_waker.waiting.load(Ordering::SeqCst) {
            tokio::task::yield_now().await;
        }
        let mut out = [0.0f32; 256];
        assert_eq!(r.render(&mut out, 0), 256);
        // Every later render finds nothing to play and wakes no one.
        assert_eq!(r.render(&mut out, 0), 0);
        let woke = tokio::time::timeout(std::time::Duration::from_secs(30), waiting).await;
        assert!(woke.expect("the writer woke").unwrap());
    }

    #[test]
    fn a_capture_reader_announced_waiting_wakes_on_the_next_push() {
        let (mut w, mut r) = capture(16_000, 64);
        let shared = r.shared.clone();
        let consumer = std::thread::spawn(move || {
            let mut buf = [0.0f32; 8];
            r.read_blocking(&mut buf)
        });
        // Only once the reader has announced its wait (and is about to
        // park, or parked) does the one push land.
        while !shared.waker.waiting.load(Ordering::SeqCst) {
            std::thread::yield_now();
        }
        w.push(&[0.5; 4], 1);
        assert_eq!(consumer.join().unwrap(), 4);
    }

    #[tokio::test]
    async fn a_writer_is_released_when_the_device_goes_away() {
        let (mut w, r, _ctl) = playback(24_000, 256);
        assert_eq!(w.push(&[0.1; 256]), 256);
        let waiting = tokio::spawn(async move {
            let ok = w.wait_space(128).await;
            (ok, w.push_all(&[0.1; 1000]).await)
        });
        tokio::task::yield_now().await;
        drop(r);
        let (ok, queued) = waiting.await.unwrap();
        assert!(!ok);
        assert_eq!(queued, 0, "nothing more fits and nothing will drain");
    }

    #[test]
    fn a_capture_reader_sleeps_until_samples_land() {
        let (mut w, mut r) = capture(16_000, 4096);
        let consumer = std::thread::spawn(move || {
            let mut got = Vec::new();
            let mut buf = [0.0f32; 300];
            loop {
                let n = r.read_blocking(&mut buf);
                if n == 0 {
                    break;
                }
                got.extend_from_slice(&buf[..n]);
            }
            (got, r.dropped())
        });
        let x: Vec<f32> = (0..16_000).map(|i| i as f32 / 16_000.0).collect();
        for (i, c) in x.chunks(512).enumerate() {
            w.push(c, i as u64);
            std::thread::yield_now();
        }
        drop(w);
        let (got, dropped) = consumer.join().unwrap();
        assert_eq!(got.len() as u64 + dropped, 16_000);
        if dropped == 0 {
            assert_eq!(got, x);
        }
    }
}
