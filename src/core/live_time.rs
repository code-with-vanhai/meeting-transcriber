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
const TIMESTAMP_JITTER: u64 = 32; // 2 ms; keep samples rather than trimming them.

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

    pub(crate) fn padding_for_packet(&self, time: u64) -> Option<u64> {
        let target = self.sample_at(time);
        (self.fed.saturating_sub(target) <= TIMESTAMP_JITTER)
            .then(|| target.saturating_sub(self.fed))
    }

    #[cfg(all(windows, feature = "desktop"))]
    pub(crate) fn late_samples(&self, time: u64) -> u64 {
        self.fed.saturating_sub(self.sample_at(time))
    }

    pub(crate) fn padding_for_idle(&self, now: u64) -> u64 {
        self.sample_at(now.saturating_sub(SILENCE_GUARD))
            .saturating_sub(self.fed)
    }

    pub(crate) fn advance(&mut self, samples: u64) {
        self.fed += samples;
    }

    pub(crate) fn fed_ms(&self) -> u64 {
        self.fed / 16
    }
}

#[cfg(test)]
mod tests {
    use super::{confirmed_gap, AudioBudget, Timeline};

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
        assert_eq!(speaker.padding_for_packet(origin + 625), Some(1));
        assert_eq!(mic.padding_for_packet(origin + 400_000), Some(640));
        assert_eq!(speaker.padding_for_idle(origin + 2_900_000), 0);
        let pad = speaker.padding_for_idle(origin + 7_000_000);
        assert_eq!(pad, 3200);
        speaker.advance(pad);
        assert_eq!(speaker.fed_ms(), 200);
        assert_eq!(speaker.padding_for_packet(origin + 2_400_000), Some(640));
    }

    #[test]
    fn packet_delayed_350_ms_does_not_overlap_synthetic_silence() {
        let origin = 10_000_000;
        let mut mic = Timeline::new(origin);
        let now = origin + 20_000_000;
        mic.advance(mic.padding_for_idle(now));
        assert_eq!(mic.padding_for_packet(now - 3_500_000), Some(2400));
    }

    #[test]
    fn overlapping_late_packet_is_not_silently_truncated() {
        let mut speaker = Timeline::new(10_000_000);
        speaker.advance(3200);
        assert_eq!(speaker.padding_for_packet(12_000_000 - 625), Some(0));
        assert_eq!(speaker.padding_for_packet(11_000_000), None);
    }
}
