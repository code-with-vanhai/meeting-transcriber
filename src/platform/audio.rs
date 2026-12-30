use std::{io, path::Path};

#[cfg(windows)]
#[path = "media_foundation.rs"]
pub(super) mod decoder;
#[cfg(not(windows))]
#[path = "wav.rs"]
mod decoder;

pub(super) fn stream(input: &Path, mut consume: impl FnMut(&[f32])) -> io::Result<()> {
    decoder::decode(input, &mut consume)
}

// Integrate each source frame over its overlap with a target frame. Integer clock
// units keep the conversion continuous across decoder buffers and avoid drift.
pub(super) struct Pcm<'a> {
    rate: u32,
    remaining: u32,
    sum: f32,
    output: Vec<f32>,
    consume: &'a mut dyn FnMut(&[f32]),
}

impl<'a> Pcm<'a> {
    pub(super) fn new(rate: u32, consume: &'a mut dyn FnMut(&[f32])) -> io::Result<Self> {
        if !(8000..=192_000).contains(&rate) {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "unsupported PCM sample rate (expected 8–192 kHz)",
            ));
        }
        Ok(Self {
            rate,
            remaining: rate,
            sum: 0.0,
            output: Vec::with_capacity(8000),
            consume,
        })
    }

    pub(super) fn frame(&mut self, mono: f32) {
        let mut ticks = tinyasr::SAMPLE_RATE;
        while ticks != 0 {
            let take = ticks.min(self.remaining);
            self.sum += mono * take as f32;
            self.remaining -= take;
            ticks -= take;
            if self.remaining == 0 {
                self.output.push(self.sum / self.rate as f32);
                self.sum = 0.0;
                self.remaining = self.rate;
                if self.output.len() == self.output.capacity() {
                    self.flush();
                }
            }
        }
    }

    pub(super) fn flush(&mut self) {
        if !self.output.is_empty() {
            (self.consume)(&self.output);
            self.output.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downsampling_averages_frames_without_losing_timeline_at_buffer_boundary() -> io::Result<()> {
        let mut got = Vec::new();
        let mut collect = |data: &[f32]| got.extend_from_slice(data);
        let mut pcm = Pcm::new(48_000, &mut collect)?;
        for _ in 0..8001 {
            for value in [1.0, 0.5, 0.0] {
                pcm.frame(value);
            }
        }
        pcm.flush();
        assert_eq!(got, vec![0.5; 8001]);
        Ok(())
    }
}
