//! 48 kHz PCM clock and 3:1 anti-aliased downsampling for recognition.
const RATE: u64 = 48_000;
const QPC: u64 = 10_000_000;

pub(crate) fn ticks(samples: u64) -> u64 {
    samples * QPC / RATE
}

pub(crate) fn end_ticks(samples: u64) -> u64 {
    (samples * QPC).div_ceil(RATE)
}

pub(crate) fn gate(samples: &mut [i16], withheld: bool) {
    if withheld {
        samples.fill(0);
    }
}

pub(crate) fn samples_at(ticks: u64) -> u64 {
    (ticks * RATE + QPC / 2) / QPC
}

// Symmetric 63-tap Blackman-windowed sinc, cutoff 6.5 kHz, Q15.
const HALF: [i32; 32] = [
    0, 0, -1, -3, -5, -1, 10, 23, 21, -6, -50, -76, -45, 50, 156, 178, 50, -190, -381, -328, 37,
    537, 802, 496, -389, -1378, -1683, -631, 1860, 5084, 7809, 8874,
];
const TAPS: usize = 63;

pub(crate) struct Decimator {
    ring: [i16; 2 * TAPS],
    cursor: usize,
    phase: usize,
}

impl Default for Decimator {
    fn default() -> Self {
        Self {
            ring: [0; 2 * TAPS],
            cursor: 0,
            phase: 0,
        }
    }
}

impl Decimator {
    pub fn reset_history(&mut self) {
        self.ring.fill(0);
    }

    /// Compacts in place. Returns the input offset of the first output sample.
    pub fn process(&mut self, pcm: &mut Vec<i16>) -> usize {
        let offset = self.phase;
        let mut written = 0;
        for i in 0..pcm.len() {
            let sample = pcm[i];
            self.ring[self.cursor] = sample;
            self.ring[self.cursor + TAPS] = sample;
            self.cursor += 1;
            if self.cursor == TAPS {
                self.cursor = 0;
            }
            if self.phase == 0 {
                let window = &self.ring[self.cursor..self.cursor + TAPS];
                let mid = TAPS / 2;
                let mut acc = i64::from(window[mid]) * i64::from(HALF[mid]);
                for j in 0..mid {
                    acc += i64::from(i32::from(window[j]) + i32::from(window[TAPS - 1 - j]))
                        * i64::from(HALF[j]);
                }
                pcm[written] =
                    ((acc + 16_384) >> 15).clamp(i16::MIN as i64, i16::MAX as i64) as i16;
                written += 1;
                self.phase = 2;
            } else {
                self.phase -= 1;
            }
        }
        pcm.truncate(written);
        offset
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_10khz_alias_and_preserves_speech_band() {
        let mut peaks = Vec::new();
        for hz in [1000.0, 10000.0] {
            let mut pcm: Vec<_> = (0..4800)
                .map(|i| (12000.0 * (std::f64::consts::TAU * hz * i as f64 / 48000.0).sin()) as i16)
                .collect();
            Decimator::default().process(&mut pcm);
            peaks.push(
                pcm[64..]
                    .iter()
                    .map(|x| x.unsigned_abs())
                    .max()
                    .unwrap_or_default(),
            );
        }
        assert!(peaks[0] > 11_500);
        assert!(peaks[1] < 50);
    }

    #[test]
    fn a_muted_packet_cannot_inherit_speech_from_filter_history() {
        let mut converter = Decimator::default();
        converter.process(&mut vec![12000; 480]);
        let mut muted = vec![12000; 480];
        gate(&mut muted, true);
        converter.reset_history();
        converter.process(&mut muted);
        assert_eq!(muted, vec![0; 160]);
    }

    #[test]
    fn phase_survives_odd_packet_boundaries_and_clock_does_not_drift() {
        let mut converter = Decimator::default();
        let mut seen = 0;
        let mut total = 0;
        for len in [479, 480, 481].into_iter().cycle().take(3000) {
            let mut pcm = vec![0; len];
            let offset = converter.process(&mut pcm);
            assert_eq!(seen + offset as u64, total * 3);
            total += pcm.len() as u64;
            seen += len as u64;
        }
        assert_eq!(ticks(seen), total * 625);
        assert_eq!(end_ticks(seen), total * 625);
        assert_eq!(end_ticks(1), ticks(1) + 1);
        assert_eq!(samples_at(ticks(seen)), seen);
    }
}
