use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

const BUFFER_SAMPLES: u64 = 15 * 16_000;

#[derive(Default)]
pub(crate) struct AudioBudget(AtomicU64);

impl AudioBudget {
    pub(crate) fn reserve(&self, samples: u64) -> bool {
        let mut queued = self.0.load(Relaxed);
        loop {
            if samples > BUFFER_SAMPLES - queued {
                return false;
            }
            match self
                .0
                .compare_exchange_weak(queued, queued + samples, Relaxed, Relaxed)
            {
                Ok(_) => return true,
                Err(actual) => queued = actual,
            }
        }
    }

    pub(crate) fn release(&self, samples: u64) {
        self.0.fetch_sub(samples, Relaxed);
    }

    pub(crate) fn queued_ms(&self) -> u64 {
        self.0.load(Relaxed) / 16
    }
}

pub(crate) const TICKS_PER_SAMPLE: u64 = 625; // 16 kHz on the WASAPI 100 ns clock.
pub(crate) const SILENCE_GUARD: u64 = 5_000_000; // Leave 500 ms for a packet still in flight.
pub(crate) const MIC_SILENCE_GUARD: u64 = super::teams_mic::LIMIT + SILENCE_GUARD;
const TIMESTAMP_JITTER: u64 = 32; // 2 ms; keep samples rather than trimming them.
const DRIFT_TRIM: u64 = 64; // Up to 4 ms of overlap can be clock drift.

/// Samples before the recording origin do not belong to the session.
pub(crate) fn trim_before_origin(origin: u64, time: u64, len: usize) -> usize {
    origin
        .saturating_sub(time)
        .div_ceil(TICKS_PER_SAMPLE)
        .min(len as u64) as usize
}

/// A flagged time jump between active packets is evidence of lost audio. A
/// silent packet or an idle endpoint restarting is not.
pub(crate) fn confirmed_gap(ticks: u64, before: bool, after: bool, flagged: bool) -> bool {
    flagged && before && after && (20_001..=1_500_000).contains(&ticks)
}

pub(crate) struct Timeline {
    origin: u64,
    fed: u64,
}

impl Timeline {
    pub(crate) fn new(origin: u64) -> Self {
        Self { origin, fed: 0 }
    }

    fn sample_at(&self, time: u64) -> u64 {
        time.saturating_sub(self.origin) / TICKS_PER_SAMPLE
    }

    /// Returns (silence to pad, leading samples to trim, interruption).
    pub(crate) fn align_packet(&self, time: u64, len: usize, lost: bool) -> (u64, usize, bool) {
        let pre = trim_before_origin(self.origin, time, len);
        if pre == len {
            return (0, len, false);
        }
        let target = self.sample_at(time + pre as u64 * TICKS_PER_SAMPLE);
        let overlap = self.fed.saturating_sub(target);
        if overlap <= TIMESTAMP_JITTER {
            return (target.saturating_sub(self.fed), pre, lost);
        }
        let trim = overlap.min((len - pre) as u64) as usize + pre;
        (0, trim, lost || overlap > DRIFT_TRIM || trim == len)
    }

    pub(crate) fn padding_for_idle(&self, now: u64, guard: u64) -> u64 {
        self.sample_at(now.saturating_sub(guard))
            .saturating_sub(self.fed)
    }

    pub(crate) fn advance(&mut self, samples: u64) {
        self.fed += samples;
    }

    pub(crate) fn align_mic(
        &self,
        time: u64,
        len: usize,
        lost: bool,
        withheld: bool,
        switched: bool,
    ) -> (u64, usize, bool) {
        let (pad, trim, gap) = self.align_packet(time, len, lost);
        (pad, trim, !withheld && (lost || (!switched && gap)))
    }

    #[cfg(all(windows, feature = "desktop"))]
    pub(crate) fn position_ms(&self, time: u64) -> u64 {
        self.sample_at(time) / 16
    }

    pub(crate) fn fed_ms(&self) -> u64 {
        self.fed / 16
    }
}

#[cfg(test)]
mod tests {
    use super::{confirmed_gap, AudioBudget, Timeline, MIC_SILENCE_GUARD, SILENCE_GUARD};

    #[test]
    fn backlog_survives_short_stall_then_rejects_only_excess_audio() {
        let budget = AudioBudget::default();
        for _ in 0..1500 {
            assert!(budget.reserve(160));
        }
        assert!(!budget.reserve(1));
        assert_eq!(budget.queued_ms(), 15_000);
        budget.release(1600);
        assert_eq!(budget.queued_ms(), 14_900);
        assert!(budget.reserve(1600));
        assert!(!budget.reserve(1));
    }

    #[test]
    fn gap_requires_continuous_active_packets_and_a_measurable_jump() {
        assert!(confirmed_gap(100_000, true, true, true));
        assert!(!confirmed_gap(100_000, false, true, true));
        assert!(!confirmed_gap(5_000_000, true, true, true));
        assert!(!confirmed_gap(0, true, true, true));
        assert!(!confirmed_gap(100_000, true, true, false));
    }

    #[test]
    fn speaker_and_mic_keep_offsets_from_the_same_start_through_silence() {
        let origin = 10_000_000;
        let mut speaker = Timeline::new(origin);
        let mic = Timeline::new(origin);
        assert_eq!(
            speaker.align_packet(origin + 625, 160, false),
            (1, 0, false)
        );
        assert_eq!(
            mic.align_packet(origin + 400_000, 160, false),
            (640, 0, false)
        );
        assert_eq!(
            speaker.padding_for_idle(origin + 2_900_000, SILENCE_GUARD),
            0
        );
        let pad = speaker.padding_for_idle(origin + 7_000_000, SILENCE_GUARD);
        assert_eq!(pad, 3200);
        speaker.advance(pad);
        assert_eq!(speaker.fed_ms(), 200);
        assert_eq!(
            speaker.align_packet(origin + 2_400_000, 160, false),
            (640, 0, false)
        );
    }

    #[test]
    fn mic_guard_preserves_delayed_packets_at_their_original_offsets() {
        let origin = 10_000_000;
        let mut mic = Timeline::new(origin);
        let now = origin + 20_000_000;
        mic.advance(mic.padding_for_idle(now, MIC_SILENCE_GUARD));
        for delay in [480, 550] {
            assert_eq!(
                mic.align_mic(now - delay * 10_000, 160, false, false, false),
                ((MIC_SILENCE_GUARD / 10_000 - delay) * 16, 0, false)
            );
        }
    }

    #[test]
    fn fully_trimmed_withheld_or_switch_overlap_is_not_a_gap() {
        let mut mic = Timeline::new(0);
        mic.advance(3200);
        assert_eq!(
            mic.align_mic(1_900_000, 160, false, true, false),
            (0, 160, false)
        );
        assert_eq!(
            mic.align_mic(1_950_000, 160, false, false, true),
            (0, 80, false)
        );
        assert_eq!(
            mic.align_mic(1_950_000, 160, true, false, true),
            (0, 80, true)
        );
    }

    #[test]
    fn pre_origin_speaker_packets_do_not_shift_audio_or_raise_a_gap() {
        let origin = 1_000_000;
        let mut time = Timeline::new(origin);
        assert_eq!(
            time.align_packet(origin - 200_000, 160, true),
            (0, 160, false)
        );
        assert_eq!(
            time.align_packet(origin - 50_000, 160, false),
            (0, 80, false)
        );
        time.advance(80);
        assert_eq!(
            time.align_packet(origin + 50_000, 160, false),
            (0, 0, false)
        );
        assert_eq!(
            time.align_packet(origin + 100_000, 160, true),
            (80, 0, true)
        );
    }

    #[test]
    fn reports_real_loss_with_or_without_timestamp_overlap() {
        let mut speaker = Timeline::new(0);
        speaker.advance(3200);
        assert_eq!(speaker.align_packet(2_000_000, 160, true), (0, 0, true));
        assert_eq!(speaker.align_packet(1_975_000, 160, true), (0, 40, true));
        assert_eq!(speaker.align_packet(1_950_000, 160, false), (0, 80, true));
        assert_eq!(speaker.align_packet(1_900_000, 160, false), (0, 160, true));
        assert_eq!(speaker.align_packet(1_975_000, 40, false), (0, 40, true));
    }

    #[test]
    fn continuous_audio_at_100_ppm_faster_trims_without_warning() {
        let mut time = Timeline::new(0);
        let mut trimmed = 0;
        for packet in 0..6000 {
            let (pad, trim, gap) = time.align_packet(packet * 99_990, 160, false);
            assert!(!gap, "packet {packet}");
            trimmed += trim;
            time.advance(pad + (160 - trim) as u64);
        }
        assert!(trimmed > 0);
    }
}
