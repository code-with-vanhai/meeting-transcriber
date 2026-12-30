use std::{
    io,
    path::Path,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use super::{
    asr::{self, Language},
    audio::Pcm,
    loopback::{self, Clock, Packet, RATE},
    render_sessions,
    signal::Signal,
};
use crate::core::{Cue, Transcript};

pub(super) fn run(
    pid: u32,
    seconds: u32,
    model_dir: &Path,
    lang: Language,
) -> io::Result<(Vec<Cue>, io::Result<()>)> {
    let start = Instant::now();
    let models = asr::models(model_dir, lang)?;
    let mut engine = asr::session(&models, lang)?;
    let clock = Clock::new()?;
    eprintln!(
        "model_load_ms={:.2}",
        start.elapsed().as_secs_f64() * 1000.0
    );
    let mut transcript = Transcript::default();
    let mut telemetry = Telemetry::default();
    let mut frames = 0;
    let mut samples = 0u64;
    let endpoint = std::env::var_os("MEETING_TRANSCRIBER_PROBE_ENDPOINT_ID");
    let diagnostics = endpoint.is_some()
        || std::env::var_os("MEETING_TRANSCRIBER_PROBE_DIAGNOSTICS")
            .is_some_and(|value| value == "1");
    let mut signal = diagnostics.then(|| Signal::new(RATE));
    // Bind the consumer's timestamp to each packet without resetting resampler phase.
    let stamp = std::cell::Cell::new(None);
    let error = std::cell::RefCell::new(None);
    let mut feed = |chunk: &[f32]| {
        samples += chunk.len() as u64;
        let events = engine.push(chunk);
        match clock.now() {
            Ok(now) => telemetry.observe_packet(stamp.get(), now, events, &mut transcript),
            Err(e) => *error.borrow_mut() = Some(e),
        }
    };
    let trace = loopback::Trace::from_env();
    trace.stage("pcm_setup");
    let mut pcm = Pcm::new(RATE, &mut feed)?;
    trace.stage("worker_setup");
    const QUEUE_PACKETS: usize = 128;
    let outcome = thread::scope(|scope| {
        let _stop_monitor = signal.as_ref().map(|_| {
            let (stop, stopped) = mpsc::channel();
            let clock = &clock;
            scope.spawn(move || render_sessions::monitor(pid, stopped, clock, endpoint.as_deref()));
            stop
        });
        let (send, receive) = mpsc::sync_channel::<Packet>(QUEUE_PACKETS);
        let (recycle, free) = mpsc::sync_channel(QUEUE_PACKETS);
        let diagnostic_clock = diagnostics.then_some(&clock);
        let capture = scope.spawn(move || {
            loopback::capture(
                pid,
                Duration::from_secs(u64::from(seconds)),
                trace,
                diagnostic_clock,
                || free.try_recv().unwrap_or_default(),
                |packet| {
                    send.try_send(packet).map_err(|error| match error {
                        mpsc::TrySendError::Full(_) => {
                            io::Error::other("queue_overflow_count=1; transcript stops before gap")
                        }
                        mpsc::TrySendError::Disconnected(_) => {
                            io::Error::other("ASR consumer disconnected")
                        }
                    })
                },
            )
        });
        for packet in receive {
            stamp.set(packet.time.map(|first| {
                let origin = first.saturating_sub(frame_ticks(frames));
                (origin, first + frame_ticks(u64::from(packet.frames)))
            }));
            frames += u64::from(packet.frames);
            if let Some(signal) = &mut signal {
                signal.begin_packet(packet.time);
            }
            if packet.data.is_empty() {
                if let Some(signal) = &mut signal {
                    signal.silence(packet.frames);
                }
                for _ in 0..packet.frames {
                    pcm.frame(0.0);
                }
            } else {
                for frame in packet.data.as_chunks::<4>().0 {
                    let left = f32::from(i16::from_le_bytes([frame[0], frame[1]]));
                    let right = f32::from(i16::from_le_bytes([frame[2], frame[3]]));
                    let mono = (left + right) / 65_536.0;
                    if let Some(signal) = &mut signal {
                        signal.frame(mono);
                    }
                    pcm.frame(mono);
                }
            }
            pcm.flush();
            let _ = recycle.try_send(packet.data);
            if let Some(error) = error.borrow_mut().take() {
                return Err(error);
            }
        }
        capture
            .join()
            .map_err(|_| io::Error::other("capture worker panicked"))?
    })?;
    match &outcome {
        Ok(reason) => eprintln!("status=stopped reason={reason}"),
        Err(error) if error.kind() == io::ErrorKind::NotConnected => {
            eprintln!("status=source_lost reason={error}")
        }
        Err(error) => eprintln!("status=capture_error reason={error}"),
    }
    // Keep flushed finals, but do not include forced finalization in the natural-final latency sample.
    asr::apply(&mut transcript, engine.finish(), |finalized, _| {
        if finalized {
            telemetry.flush_final += 1;
        }
    });
    if let Some(signal) = signal {
        signal.finish();
    }
    let audio_ms = samples * 1000 / u64::from(tinyasr::SAMPLE_RATE);
    telemetry.report(audio_ms);
    Ok((transcript.finish(audio_ms), outcome.map(|_| ())))
}

fn frame_ticks(frames: u64) -> u64 {
    frames * 10_000_000 / u64::from(RATE)
}

#[derive(Default)]
struct Telemetry {
    partial_seen: bool,
    partial: Vec<u64>,
    final_delay: Vec<u64>,
    flush_final: u64,
    missing_clock: u64,
    negative_delay: u64,
    backlog_max: u64,
    backlog_window: u64,
    next_report: u64,
}

impl Telemetry {
    fn observe_packet(
        &mut self,
        stamp: Option<(u64, u64)>,
        now: u64,
        events: Vec<tinyasr::Event>,
        transcript: &mut Transcript,
    ) {
        if let Some((_, packet_end)) = stamp {
            let backlog = now.saturating_sub(packet_end) / 10_000;
            self.backlog_max = self.backlog_max.max(backlog);
            self.backlog_window = self.backlog_window.max(backlog);
            if self.next_report == 0 {
                self.next_report = now + 50_000_000;
            } else if now >= self.next_report {
                eprintln!("backlog_window_max_ms={}", self.backlog_window);
                self.backlog_window = 0;
                self.next_report = now + 50_000_000;
            }
        } else {
            self.missing_clock += 1;
        }
        asr::apply(transcript, events, |finalized, cue| {
            let (boundary, values) = if finalized {
                self.partial_seen = false;
                (cue.end_ms, &mut self.final_delay)
            } else if !self.partial_seen && !cue.text.is_empty() {
                self.partial_seen = true;
                (cue.start_ms, &mut self.partial)
            } else {
                return;
            };
            if let Some((origin, _)) = stamp {
                if let Some(delay) = now.checked_sub(origin + boundary * 10_000) {
                    values.push(delay / 10_000);
                } else {
                    self.negative_delay += 1;
                }
            }
        });
    }

    fn report(mut self, audio_ms: u64) {
        let partial = super::telemetry::p95(&mut self.partial);
        let final_delay = super::telemetry::p95(&mut self.final_delay);
        eprintln!("audio_ms={audio_ms} first_partial_n={} first_partial_p95_ms={partial:?} natural_final_n={} natural_final_p95_ms={final_delay:?} forced_final_n={} backlog_max_ms={} missing_clock_chunks={} negative_delay_samples={}", self.partial.len(), self.final_delay.len(), self.flush_final, self.backlog_max, self.missing_clock, self.negative_delay);
    }
}
