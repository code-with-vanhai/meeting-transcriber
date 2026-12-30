const TICKS_PER_SAMPLE: u64 = 625; // 16 kHz on the WASAPI 100 ns clock.
const SILENCE_GUARD: u64 = 3_000_000; // Leave 300 ms for a packet still in flight.
const TIMESTAMP_JITTER: u64 = 32; // 2 ms; keep samples rather than trimming them.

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
    use super::Timeline;

    #[test]
    fn speaker_and_mic_keep_offsets_from_the_same_start_through_silence() {
        let origin = 10_000_000;
        let mut speaker = Timeline::new(origin);
        let mic = Timeline::new(origin);
        assert_eq!(speaker.padding_for_packet(origin + 625), Some(1));
        assert_eq!(mic.padding_for_packet(origin + 400_000), Some(640));
        assert_eq!(speaker.padding_for_idle(origin + 2_900_000), 0);
        let pad = speaker.padding_for_idle(origin + 5_000_000);
        assert_eq!(pad, 3200);
        speaker.advance(pad);
        assert_eq!(speaker.fed_ms(), 200);
        assert_eq!(speaker.padding_for_packet(origin + 2_400_000), Some(640));
    }

    #[test]
    fn overlapping_late_packet_is_not_silently_truncated() {
        let mut speaker = Timeline::new(10_000_000);
        speaker.advance(3200);
        assert_eq!(speaker.padding_for_packet(12_000_000 - 625), Some(0));
        assert_eq!(speaker.padding_for_packet(11_000_000), None);
    }
}
