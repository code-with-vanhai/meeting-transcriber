#[path = "live_worker/capture.rs"]
mod capture;
#[path = "live_worker/metrics.rs"]
mod metrics;

use capture::{Channel, ChannelSource, MicGate, Packet};
use metrics::{Metrics, SessionStats};

use std::{
    io::{self, Write},
    sync::{
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc::{self, SyncSender, TryRecvError},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

use tinyasr::Event as AsrEvent;

use super::super::diagnostics;
use super::super::recording;
use super::{load, Event, LiveUpdates};
use crate::{
    core::{
        live_delivery::{capture_result, preserve_tail, stop_microphone, Update},
        live_time::{AudioBudget, Timeline, MIC_SILENCE_GUARD, SILENCE_GUARD},
        recording::{Input, Request},
        Cue,
    },
    platform::{
        asr::{self, Language},
        asr_turn::Recognizer,
        live_capture::{self, teams::ProbeMetrics},
    },
};

const MIC_BATCH: usize = 16;
const TICK: Duration = Duration::from_millis(40);
const STOP_GRACE: Duration = Duration::from_millis(750);
const MIC_STOP_GRACE: Duration = Duration::from_millis(MIC_SILENCE_GUARD / 10_000);
const UI: Duration = Duration::from_millis(250);
const METRICS: Duration = Duration::from_secs(1);
const MAX_TEXT_BYTES: usize = 2 * 1024 * 1024;
const MAX_SESSION: Duration = Duration::from_secs(8 * 60 * 60);
struct Feed<'a> {
    engine: Recognizer<'a>,
    time: Timeline,
    partial: Option<Cue>,
    ready: Vec<Cue>,
    mono: Vec<f32>,
    last_end: u64,
    changed: bool,
    inference: Duration,
    prefix: &'static str,
    packets: u64,
    gaps: u64,
    admitted: bool,
    switched: bool,
    last_gap: Option<(u64, &'static str)>,
}

impl<'a> Feed<'a> {
    fn new(engine: Recognizer<'a>, origin: u64, prefix: &'static str) -> Self {
        Self {
            engine,
            time: Timeline::new(origin),
            prefix,
            partial: None,
            ready: Vec::new(),
            mono: Vec::new(),
            last_end: 0,
            changed: false,
            inference: Duration::ZERO,
            packets: 0,
            gaps: 0,
            admitted: false,
            switched: false,
            last_gap: None,
        }
    }

    fn packet(&mut self, packet: Packet) -> io::Result<()> {
        if packet.withheld && std::mem::take(&mut self.admitted) {
            self.flush()?;
        }
        if packet.samples.is_empty() {
            self.switched = true;
            return Ok(());
        }
        let lost = packet.discontinuity && self.packets != 0;
        let (pad, trim, gap) = self.time.align_mic(
            packet.time,
            packet.samples.len(),
            lost,
            packet.withheld,
            self.switched,
        );
        if gap {
            self.gaps += 1;
            self.last_gap = Some((
                self.time.position_ms(packet.time),
                if lost { "wasapi" } else { "timeline-overlap" },
            ));
        }
        if trim == packet.samples.len() {
            return Ok(());
        }
        self.packets += 1;
        if packet.withheld {
            return self.silence(pad + (packet.samples.len() - trim) as u64);
        }
        self.admitted = true;
        self.switched = false;
        self.silence(pad)?;
        self.mono.clear();
        self.mono.extend(
            packet.samples[trim..]
                .iter()
                .map(|&s| f32::from(s) / 32768.0),
        );
        let start = Instant::now();
        let mut events = Vec::new();
        let result = self
            .engine
            .push(&self.mono, |event, offset| events.push((event, offset)));
        self.inference += start.elapsed();
        self.time.advance(self.mono.len() as u64);
        self.apply(events);
        result
    }

    fn silence(&mut self, count: u64) -> io::Result<()> {
        if count == 0 {
            return Ok(());
        }
        let start = Instant::now();
        let mut events = Vec::new();
        self.engine
            .silence(count, |event, offset| events.push((event, offset)))?;
        self.inference += start.elapsed();
        self.time.advance(count);
        self.apply(events);
        Ok(())
    }

    fn apply(&mut self, events: Vec<(AsrEvent, i64)>) {
        for (event, offset) in events {
            match event {
                AsrEvent::Commit(words) => {
                    self.changed |= self.partial.take().is_some();
                    if let Some(mut cue) = asr::cue(words.iter(), offset) {
                        cue.start_ms = cue.start_ms.max(self.last_end);
                        cue.end_ms = cue.end_ms.min(self.time.fed_ms());
                        if cue.end_ms > cue.start_ms && !cue.text.is_empty() {
                            self.last_end = cue.end_ms;
                            cue.text.insert_str(0, self.prefix);
                            self.ready.push(cue);
                            self.changed = true;
                        }
                    }
                }
                AsrEvent::Partial { open, tail } => {
                    let next = asr::cue(open.iter().chain(&tail), offset)
                        .filter(|cue| !cue.text.is_empty())
                        .map(|mut cue| {
                            cue.text.insert_str(0, self.prefix);
                            cue
                        });
                    let same = self.partial.as_ref().map(|cue| &cue.text)
                        == next.as_ref().map(|cue| &cue.text);
                    self.changed |= !same;
                    self.partial = next;
                }
                _ => {}
            }
        }
        if !self.engine.active() {
            self.changed |= self.partial.take().is_some();
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        let mut events = Vec::new();
        self.engine
            .finish(|event, offset| events.push((event, offset)))?;
        self.changed |= self.partial.take().is_some();
        self.apply(events);
        Ok(())
    }
}

pub(in crate::platform::desktop) fn run_live(
    id: &str,
    lang: Language,
    stop: &AtomicBool,
    tx: &SyncSender<Event>,
    updates: &LiveUpdates,
    recording: Option<Request>,
    log_id: u64,
) {
    let result = recognize(id, lang, stop, updates, recording, tx, log_id);
    let (cues, result, user_stopped) =
        result.unwrap_or_else(|error| (Vec::new(), Err(error), false));
    let _ = tx.send(Event::Finished(cues, result, user_stopped));
}

type Outcome = (Vec<Cue>, io::Result<()>, bool);

fn recognize(
    id: &str,
    lang: Language,
    stop: &AtomicBool,
    updates: &LiveUpdates,
    recording: Option<Request>,
    tx: &SyncSender<Event>,
    log_id: u64,
) -> io::Result<Outcome> {
    let models = load(lang)?;
    let recording_enabled = recording.is_some();
    let mut metrics = Metrics::open(recording_enabled)?;
    let probe = metrics
        .as_ref()
        .and_then(|metrics| metrics.mic.clone())
        .or_else(|| (recording_enabled && diagnostics::available()).then(Arc::default));
    let mut stats = SessionStats::default();
    let origin = live_capture::now()?;
    if let Some(metrics) = &mut metrics {
        writeln!(metrics.file, "audio_origin_qpc_100ns={origin}")?;
    }
    let mut speaker_feed = Feed::new(Recognizer::new(&models, lang, true)?, origin, "");
    let mut mic_feed = recording
        .as_ref()
        .map(|_| Recognizer::new(&models, lang, true))
        .transpose()?
        .map(|engine| Feed::new(engine, origin, "Tôi: "));
    if stop.load(Relaxed) {
        return Ok((Vec::new(), Ok(()), true));
    }
    let (speaker_queued, mic_queued) = (AudioBudget::default(), AudioBudget::default());
    let mut cues = Vec::new();
    let (wake, ready) = mpsc::sync_channel(1);
    let result = thread::scope(|scope| {
        // Only a successfully started speaker can arm the writer or release the mic input.
        let (speaker_started, wait_for_speaker) = mpsc::sync_channel(1);
        let speaker = Channel::start(
            scope,
            ChannelSource::Speaker(id, recording_enabled),
            stop,
            &speaker_queued,
            &wake,
            move || {
                if stop.load(Relaxed) {
                    return Input::default();
                }
                let (speaker_input, mic_input) =
                    recording::start(scope, recording, origin, tx, log_id);
                let _ = speaker_started.send(mic_input);
                speaker_input
            },
        );
        let Ok(mic_input) = wait_for_speaker.recv() else {
            let result = speaker.join().result;
            let stopped = result.is_ok() && stop.load(Relaxed);
            return (result, stopped);
        };
        let mut microphone = mic_feed.as_ref().map(|_| {
            Channel::start(
                scope,
                ChannelSource::Mic(
                    MicGate::start(&updates.mic_state, probe.clone(), log_id),
                    tx,
                ),
                stop,
                &mic_queued,
                &wake,
                move || mic_input,
            )
        });
        let mut live = Live {
            updates,
            cues: &mut cues,
            bytes: 0,
            last_ui: Instant::now() - METRICS,
            gaps: 0,
        };
        let mut ended = false;
        let started = Instant::now();
        stats.next_ms = 60_000;
        let run = (|| loop {
            if stop.load(Relaxed) {
                break Ok(());
            }
            if started.elapsed() >= MAX_SESSION {
                diagnostics::event(log_id, format_args!("event=live_limit reason=max_duration"));
                break Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Đã đạt giới hạn 8 giờ cho một phiên.",
                ));
            }
            if speaker.is_finished() {
                ended = true;
                break Ok(());
            }
            let mut received = false;
            match speaker.inbox.try_recv() {
                Ok(packet) => {
                    received = true;
                    if diagnostics::available() || metrics.is_some() {
                        if let Ok(now) = live_capture::now() {
                            let delay = now.saturating_sub(packet.time) / 10_000;
                            stats.delay(delay, speaker.queued_ms());
                            if let Some(metrics) = metrics.as_mut() {
                                metrics.lag_max_ms = metrics.lag_max_ms.max(delay);
                            }
                        }
                    }
                    speaker.accept(&mut speaker_feed, packet)?;
                }
                Err(TryRecvError::Empty) => {
                    speaker_feed.silence(
                        speaker_feed
                            .time
                            .padding_for_idle(live_capture::now()?, SILENCE_GUARD),
                    )?;
                }
                Err(TryRecvError::Disconnected) => {
                    ended = true;
                    break Ok(());
                }
            }
            if let Some(feed) = mic_feed.as_mut() {
                // Drain a lost microphone independently; the speaker stays live.
                let mic_ended = microphone.as_ref().is_some_and(Channel::is_finished);
                let skipped = stop_microphone(
                    &mut microphone,
                    mic_ended,
                    feed,
                    |channel, feed| {
                        let deadline = Instant::now() + MIC_STOP_GRACE;
                        let tail = channel.join();
                        if let Err(error) = &tail.result {
                            report_mic_loss(tx, error, log_id);
                        }
                        let preserve = preserve_tail(true, &[&tail.result]);
                        let (decode, skipped) = tail.finish(
                            feed,
                            if preserve { deadline } else { Instant::now() },
                            &updates.closing,
                        );
                        let flush = preserve && decode.is_ok() && !updates.closing.load(Relaxed);
                        (tail.result.and(decode), skipped, flush)
                    },
                    Feed::flush,
                );
                feed.gaps += u64::from(skipped);
            }
            if let Some((channel, feed)) = microphone.as_ref().zip(mic_feed.as_mut()) {
                for _ in 0..MIC_BATCH {
                    if stop.load(Relaxed) {
                        break;
                    }
                    match channel.inbox.try_recv() {
                        Ok(packet) => {
                            received = true;
                            stats.queue_max[1] = stats.queue_max[1].max(channel.queued_ms());
                            channel.accept(feed, packet)?;
                        }
                        Err(TryRecvError::Empty) => {
                            feed.silence(
                                feed.time
                                    .padding_for_idle(live_capture::now()?, MIC_SILENCE_GUARD),
                            )?;
                            break;
                        }
                        Err(TryRecvError::Disconnected) => break,
                    }
                }
            }
            let elapsed = started.elapsed().as_millis() as u64;
            live.publish(&mut speaker_feed, mic_feed.as_mut(), elapsed)?;
            stats.report_gaps(log_id, &speaker_feed, mic_feed.as_ref());
            if elapsed >= stats.next_ms {
                stats.report(
                    log_id,
                    elapsed,
                    &speaker_feed,
                    mic_feed.as_ref(),
                    probe.as_deref(),
                    false,
                );
            }
            if let Some(metrics) = metrics.as_mut().filter(|m| m.last.elapsed() >= METRICS) {
                metrics.write(
                    elapsed,
                    &speaker,
                    &speaker_feed,
                    microphone.as_ref().zip(mic_feed.as_ref()),
                )?;
            }
            if !received {
                let _ = ready.recv_timeout(TICK);
            }
        })();
        let user_stopped = !ended && run.is_ok() && stop.load(Relaxed);
        stop.store(true, Relaxed);
        let stopped_at = Instant::now();
        let speaker = speaker.join();
        let microphone = microphone.map(Channel::join);
        if let Some(Err(error)) = microphone.as_ref().map(|tail| &tail.result) {
            report_mic_loss(tx, error, log_id);
        }
        let preserve = run.is_ok() && preserve_tail(user_stopped, &[&speaker.result]);
        let deadline = stopped_at + if preserve { STOP_GRACE } else { Duration::ZERO };
        let (speaker_decode, speaker_skipped) =
            speaker.finish(&mut speaker_feed, deadline, &updates.closing);
        let (mic_decode, mic_skipped) = match microphone.as_ref().zip(mic_feed.as_mut()) {
            Some((tail, feed)) => {
                let mic_deadline = stopped_at
                    + if preserve {
                        MIC_STOP_GRACE
                    } else {
                        Duration::ZERO
                    };
                tail.finish(feed, mic_deadline, &updates.closing)
            }
            None => (Ok(()), false),
        };
        let flush = if preserve && !updates.closing.load(Relaxed) {
            let speaker_final = speaker_feed.flush();
            let mic_final = mic_feed.as_mut().map_or(Ok(()), Feed::flush);
            speaker_final.and(mic_final)
        } else if speaker_feed.packets != 0 && speaker_feed.engine.active()
            || mic_feed
                .as_ref()
                .is_some_and(|feed| feed.packets != 0 && feed.engine.active())
        {
            Err(io::Error::other(
                "Đoạn âm thanh đang chép chưa được hoàn tất.",
            ))
        } else {
            Ok(())
        };
        cues.extend(take_ready(&mut speaker_feed, mic_feed.as_mut()));
        stats.report_gaps(log_id, &speaker_feed, mic_feed.as_ref());
        stats.report(
            log_id,
            started.elapsed().as_millis() as u64,
            &speaker_feed,
            mic_feed.as_ref(),
            probe.as_deref(),
            true,
        );
        let metrics_result = metrics.as_mut().map_or(Ok(()), Metrics::mic_tail);
        let result = capture_result(
            [
                run,
                speaker.result,
                speaker_decode,
                mic_decode,
                flush,
                metrics_result,
            ],
            speaker_skipped || mic_skipped,
        );
        (result, user_stopped)
    });
    Ok((cues, result.0, result.1))
}

fn report_mic_loss(tx: &SyncSender<Event>, error: &io::Error, log_id: u64) {
    diagnostics::event(
        log_id,
        format_args!(
            "event=mic_unavailable error_code={} kind={:?}",
            diagnostics::error_code(error),
            error.kind()
        ),
    );
    let _ = tx.send(Event::Recording(recording::Update::MicUnavailable(
        error.to_string(),
    )));
}

struct Live<'a> {
    updates: &'a LiveUpdates,
    cues: &'a mut Vec<Cue>,
    bytes: usize,
    last_ui: Instant,
    gaps: u64,
}

impl Live<'_> {
    fn publish(
        &mut self,
        speaker: &mut Feed<'_>,
        mut mic: Option<&mut Feed<'_>>,
        elapsed: u64,
    ) -> io::Result<()> {
        let gaps = speaker.gaps + mic.as_ref().map_or(0, |feed| feed.gaps);
        let changed =
            speaker.changed || mic.as_ref().is_some_and(|feed| feed.changed) || gaps != self.gaps;
        if self.last_ui.elapsed() < UI || (!changed && self.last_ui.elapsed() < METRICS) {
            return Ok(());
        }
        let partial = [
            speaker.partial.clone(),
            mic.as_ref().and_then(|feed| feed.partial.clone()),
        ];
        let fresh = take_ready(speaker, mic.as_deref_mut());
        self.bytes += fresh.iter().map(|cue| cue.text.len() + 32).sum::<usize>();
        self.cues.extend(fresh.iter().cloned());
        speaker.changed = false;
        if let Some(feed) = mic {
            feed.changed = false;
        }
        self.gaps = gaps;
        self.last_ui = Instant::now();
        self.updates.mailbox.publish(Update {
            partial,
            finals: fresh,
            elapsed,
            gaps,
        });
        if self.bytes >= MAX_TEXT_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                "Bản chép đã đạt giới hạn dung lượng của phiên.",
            ));
        }
        Ok(())
    }
}

fn take_ready(speaker: &mut Feed<'_>, mic: Option<&mut Feed<'_>>) -> Vec<Cue> {
    let mut fresh = std::mem::take(&mut speaker.ready);
    if let Some(feed) = mic {
        fresh.append(&mut feed.ready);
        fresh.sort_by_key(|cue| cue.start_ms);
    }
    fresh
}
