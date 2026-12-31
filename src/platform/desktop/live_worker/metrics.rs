//! Daily session summaries and opt-in detailed metrics.
use std::fs::OpenOptions;

use super::capture::Channel;
use super::{diagnostics, io, Arc, Feed, Instant, ProbeMetrics, Write};

const METRICS_ENV: &str = "MEETING_TRANSCRIBER_METRICS";

#[derive(Default)]
pub(super) struct SessionStats {
    pub(super) next_ms: u64,
    delay_sum: u64,
    delay_samples: u64,
    delay_max: u64,
    pub(super) queue_max: [u64; 2],
    gaps: [u64; 2],
}

impl SessionStats {
    pub(super) fn delay(&mut self, ms: u64, queue: u64) {
        self.delay_sum += ms;
        self.delay_samples += 1;
        self.delay_max = self.delay_max.max(ms);
        self.queue_max[0] = self.queue_max[0].max(queue);
    }

    pub(super) fn report(
        &mut self,
        id: u64,
        elapsed: u64,
        speaker: &Feed<'_>,
        mic: Option<&Feed<'_>>,
        probe: Option<&ProbeMetrics>,
        final_row: bool,
    ) {
        self.next_ms = elapsed + 60_000;
        let mut probe_fields = Vec::new();
        if let Some(probe) = probe {
            let _ = probe.write(&mut probe_fields);
        }
        diagnostics::event(id, format_args!(
            "event=live_summary final={final_row} elapsed_ms={elapsed} delay_max_ms={} delay_mean_ms={} speaker_queue_max_ms={} mic_queue_max_ms={} speaker_packets={} mic_packets={} speaker_inference_ms={} mic_inference_ms={} speaker_gaps={} mic_gaps={}{}",
            self.delay_max, self.delay_sum.checked_div(self.delay_samples).unwrap_or(0),
            self.queue_max[0], self.queue_max[1], speaker.packets, mic.map_or(0, |f| f.packets),
            speaker.inference.as_millis(), mic.map_or(0, |f| f.inference.as_millis()), speaker.gaps, mic.map_or(0, |f| f.gaps),
            std::str::from_utf8(&probe_fields).unwrap_or_default()
        ));
    }

    pub(super) fn report_gaps(&mut self, id: u64, speaker: &Feed<'_>, mic: Option<&Feed<'_>>) {
        for (i, (channel, feed)) in [("speaker", Some(speaker)), ("mic", mic)]
            .into_iter()
            .enumerate()
        {
            if let Some(feed) = feed.filter(|feed| feed.gaps != self.gaps[i]) {
                self.gaps[i] = feed.gaps;
                let (at, reason) = feed.last_gap.unwrap_or((0, "tail_skipped"));
                diagnostics::event(id, format_args!("event=discontinuity channel={channel} count={} audio_ms={at} reason={reason}", feed.gaps));
            }
        }
    }
}

pub(super) struct Metrics {
    pub(super) file: io::BufWriter<std::fs::File>,
    pub(super) last: Instant,
    pub(super) lag_max_ms: u64,
    pub(super) mic: Option<Arc<ProbeMetrics>>,
}

impl Metrics {
    pub(super) fn open(recording: bool) -> io::Result<Option<Self>> {
        let Some(path) = std::env::var_os(METRICS_ENV).filter(|path| !path.is_empty()) else {
            return Ok(None);
        };
        let file = OpenOptions::new().write(true).create_new(true).open(path)?;
        Ok(Some(Self {
            file: io::BufWriter::new(file),
            last: Instant::now(),
            lag_max_ms: 0,
            mic: recording.then(|| Arc::new(ProbeMetrics::detailed())),
        }))
    }

    pub(super) fn write(
        &mut self,
        elapsed: u64,
        speaker: &Channel<'_>,
        audio: &Feed<'_>,
        mic: Option<(&Channel<'_>, &Feed<'_>)>,
    ) -> io::Result<()> {
        self.last = Instant::now();
        if let Some(mic) = &self.mic {
            mic.trace(&mut self.file)?;
        }
        write!(self.file, "elapsed_ms={elapsed} queued_ms={} capture_age_max_ms={} inference_ms={} packets={} discontinuities={}",
            speaker.queued_ms(), std::mem::take(&mut self.lag_max_ms), audio.inference.as_millis(), audio.packets, audio.gaps)?;
        if let Some((channel, feed)) = mic {
            write!(
                self.file,
                " mic_queued_ms={} mic_inference_ms={} mic_packets={} mic_discontinuities={}",
                channel.queued_ms(),
                feed.inference.as_millis(),
                feed.packets,
                feed.gaps
            )?;
        }
        for (channel, gap) in [
            ("speaker", audio.last_gap),
            ("mic", mic.and_then(|(_, feed)| feed.last_gap)),
        ] {
            if let Some((at, reason)) = gap {
                write!(
                    self.file,
                    " {channel}_last_gap_ms={at} {channel}_last_gap_reason={reason}"
                )?;
            }
        }
        if let Some(mic) = &self.mic {
            mic.write(&mut self.file)?;
        }
        writeln!(self.file)?;
        self.file.flush()
    }

    pub(super) fn mic_tail(&mut self) -> io::Result<()> {
        if let Some(mic) = &self.mic {
            mic.trace(&mut self.file)?;
            write!(self.file, "mic_final")?;
            mic.write(&mut self.file)?;
            writeln!(self.file)?;
            self.file.flush()?;
        }
        Ok(())
    }
}
