const SILENCE_PEAK: f32 = 0.001; // -60 dBFS

#[derive(Default)]
pub(super) struct Window {
    frames: u32,
    energy: f64,
    peak: f32,
}

impl Window {
    fn level(&self) -> (f64, f32, bool) {
        (
            (self.energy / f64::from(self.frames)).sqrt(),
            self.peak,
            self.peak <= SILENCE_PEAK,
        )
    }
}

pub(super) struct Signal {
    rate: u32,
    window: Window,
    frames: u64,
    quiet_frames: u64,
    windows: u64,
    quiet_windows: u64,
}

impl Signal {
    pub(super) fn new(rate: u32) -> Self {
        Self {
            rate,
            window: Window::default(),
            frames: 0,
            quiet_frames: 0,
            windows: 0,
            quiet_windows: 0,
        }
    }

    pub(super) fn frame(&mut self, sample: f32) {
        let sample64 = f64::from(sample);
        self.window.energy += sample64 * sample64;
        self.window.peak = self.window.peak.max(sample.abs());
        self.advance(1);
    }

    pub(super) fn silence(&mut self, mut frames: u32) {
        while frames != 0 {
            let count = frames.min(self.rate - self.window.frames);
            self.advance(count);
            frames -= count;
        }
    }

    fn advance(&mut self, frames: u32) {
        self.window.frames += frames;
        if self.window.frames == self.rate {
            self.report_window();
        }
    }

    fn report_window(&mut self) {
        let (rms, peak, quiet) = self.window.level();
        let start_ms = self.frames * 1000 / u64::from(self.rate);
        let frames = u64::from(self.window.frames);
        self.frames += frames;
        self.windows += 1;
        if quiet {
            self.quiet_windows += 1;
            self.quiet_frames += frames;
        }
        eprintln!(
            "signal_start_ms={start_ms} signal_frames={frames} rms_fs={rms:.6} peak_fs={peak:.6} quiet={quiet}"
        );
        self.window = Window::default();
    }

    pub(super) fn finish(mut self) {
        if self.window.frames != 0 {
            self.report_window();
        }
        eprintln!(
            "signal_total_frames={} signal_windows={} signal_quiet_frames={} signal_quiet_windows={} quiet_peak_threshold_fs={SILENCE_PEAK}",
            self.frames, self.windows, self.quiet_frames, self.quiet_windows
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn independent_signed_tone_and_silence_have_distinct_levels() {
        let mut signal = Signal::new(4);
        signal.frame(-0.5);
        signal.frame(0.5);
        signal.silence(1);
        let (rms, peak, quiet) = signal.window.level();
        assert!((rms - (0.5_f64 / 3.0).sqrt()).abs() < 1e-12);
        assert_eq!(peak, 0.5);
        assert!(!quiet);
        signal.silence(6);
        assert_eq!(
            (signal.frames, signal.quiet_frames, signal.quiet_windows),
            (8, 4, 1)
        );
        assert_eq!(signal.window.level(), (0.0, 0.0, true));
        signal.report_window();
        assert_eq!(
            (signal.frames, signal.quiet_frames, signal.quiet_windows),
            (9, 5, 2)
        );
        Signal::new(4).finish();
    }
}
