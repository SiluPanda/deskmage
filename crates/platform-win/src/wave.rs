//! The numbers behind voice audio on Windows (WASAPI): the stream format,
//! the buffer to ask for, when a sample reaches the speaker, and whether
//! echo cancellation is running.

/// `WAVE_FORMAT_IEEE_FLOAT`.
pub const FORMAT_FLOAT: u16 = 3;

/// The acoustic echo cancellation effect (`AUDIO_EFFECT_TYPE_ACOUSTIC_ECHO_CANCELLATION`).
pub const ECHO_CANCELLATION: u128 = 0x6f64adbe_8211_11e2_8c70_2c27d7f001fa;

/// `AUDIO_EFFECT_STATE_ON`.
pub const EFFECT_ON: i32 = 1;

/// A `WAVEFORMATEX`'s fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Format {
    pub tag: u16,
    pub channels: u16,
    pub rate: u32,
    pub bytes_per_second: u32,
    pub block_align: u16,
    pub bits: u16,
}

/// Mono 32-bit float at `rate`: what opendive records and plays. Windows
/// converts to and from the device's own format.
pub fn mono_float(rate: u32) -> Format {
    Format {
        tag: FORMAT_FLOAT,
        channels: 1,
        rate,
        bytes_per_second: rate.saturating_mul(4),
        block_align: 4,
        bits: 32,
    }
}

/// The buffer to ask for, in 100-ns units: two IO buffers of `frames` at
/// the device's `rate`, or 0 (the engine's own minimum) for the device's
/// default. The engine raises a request below its period to the period.
pub fn buffer_hns(frames: u32, rate: u32) -> i64 {
    if frames == 0 || rate == 0 {
        return 0;
    }
    (2 * u64::from(frames) * 10_000_000).div_ceil(u64::from(rate)) as i64
}

/// `frames` at `rate`, in nanoseconds.
pub fn frames_ns(frames: u64, rate: u32) -> u64 {
    if rate == 0 {
        return 0;
    }
    frames.saturating_mul(1_000_000_000) / u64::from(rate)
}

/// When a sample written now reaches the speaker: after the `padding`
/// frames already queued and the stream's latency (100-ns units).
pub fn presentation_ns(now_ns: u64, padding: u32, rate: u32, latency_hns: i64) -> u64 {
    now_ns + frames_ns(u64::from(padding), rate) + latency_hns.max(0) as u64 * 100
}

/// Is echo cancellation among a stream's effects (id, state), and on?
pub fn echo_cancelling(effects: impl IntoIterator<Item = (u128, i32)>) -> bool {
    effects
        .into_iter()
        .any(|(id, state)| id == ECHO_CANCELLATION && state == EFFECT_ON)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn voice_streams_are_mono_float() {
        let f = mono_float(16_000);
        assert_eq!((f.tag, f.channels, f.bits, f.block_align), (3, 1, 32, 4));
        assert_eq!(f.bytes_per_second, 64_000);
    }

    #[test]
    fn the_buffer_is_two_io_buffers_or_the_engine_default() {
        // 128 frames at 48 kHz is 2.67 ms; two are 5.33 ms (53 334 × 100 ns).
        assert_eq!(buffer_hns(128, 48_000), 53_334);
        assert_eq!(buffer_hns(480, 48_000), 200_000);
        assert_eq!(buffer_hns(0, 48_000), 0);
        assert_eq!(buffer_hns(128, 0), 0);
    }

    #[test]
    fn a_sample_plays_after_the_queue_and_the_latency() {
        assert_eq!(frames_ns(16_000, 16_000), 1_000_000_000);
        assert_eq!(frames_ns(5, 0), 0);
        // 480 frames queued at 48 kHz (10 ms) and 5 ms of latency.
        assert_eq!(
            presentation_ns(1_000, 480, 48_000, 50_000),
            1_000 + 10_000_000 + 5_000_000
        );
        assert_eq!(presentation_ns(7, 0, 48_000, -3), 7);
    }

    #[test]
    fn echo_cancellation_counts_only_when_on() {
        let other = 0x6f64adbf_8211_11e2_8c70_2c27d7f001fa;
        assert!(echo_cancelling([(other, 1), (ECHO_CANCELLATION, 1)]));
        assert!(!echo_cancelling([(ECHO_CANCELLATION, 0)]));
        assert!(!echo_cancelling([(other, 1)]));
        assert!(!echo_cancelling([]));
    }
}
