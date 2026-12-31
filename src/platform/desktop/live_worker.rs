use std::{
    collections::VecDeque,
    fs::OpenOptions,
    io::{self, Write},
    sync::{
        atomic::{AtomicBool, AtomicU8, Ordering::Relaxed},
        mpsc::{self, Receiver, SyncSender, TryRecvError},
        Arc,
    },
    thread::{self, ScopedJoinHandle},
    time::{Duration, Instant},
};

use tinyasr::Event as AsrEvent;

use super::super::diagnostics;
use super::super::recording;
use super::{load, Event, LiveUpdates};
use crate::{
    core::{
        live_delivery::{capture_result, drain_tail, preserve_tail, stop_microphone, Update},
        live_time::{AudioBudget, Timeline, MIC_SILENCE_GUARD, SILENCE_GUARD},
        pcm48::{self, Decimator},
        recording::{Input, Request, RATE as RECORD_RATE},
        teams_mic::{admit_timestamp, bracket, display_state, Admission, MicRetry, State, LIMIT},
        Cue,
    },
    platform::{
        asr::{self, Language},
        asr_turn::Recognizer,
        live_capture::{
            self,
            teams::{Monitor, ProbeMetrics, Snapshot},
            CaptureEvent, Source,
        },
    },
};

const QUEUE: usize = 2048;
const MIC_BATCH: usize = 16;
const TICK: Duration = Duration::from_millis(40);
const STOP_GRACE: Duration = Duration::from_millis(750);
const MIC_STOP_GRACE: Duration = Duration::from_millis(MIC_SILENCE_GUARD / 10_000);
const MIC_PENDING_SAMPLES: usize = (MIC_SILENCE_GUARD * RECORD_RATE as u64 / 10_000_000) as usize;
const MIC_PENDING_PACKETS: usize = 1024;
const UI: Duration = Duration::from_millis(250);
const METRICS: Duration = Duration::from_secs(1);
const MAX_TEXT_BYTES: usize = 2 * 1024 * 1024;
const MAX_SESSION: Duration = Duration::from_secs(8 * 60 * 60);
const METRICS_ENV: &str = "MEETING_TRANSCRIBER_METRICS";

fn overload() -> io::Error {
    io::Error::other("Bộ chép không theo kịp âm thanh; bộ đệm đã đầy.")
}

struct Packet {
    time: u64,
    samples: Vec<i16>,
    discontinuity: bool,
    withheld: bool,
    timestamp_error: bool,
}

struct MicGate<'a> {
    monitor: Monitor,
    status: &'a AtomicU8,
    snapshot: Snapshot,
    pending: VecDeque<Packet>,
    pending_samples: usize,
    log_id: u64,
    state_changes: diagnostics::Changes<State>,
}

impl<'a> MicGate<'a> {
    fn start(status: &'a AtomicU8, metrics: Option<Arc<ProbeMetrics>>, log_id: u64) -> Self {
        Self {
            monitor: Monitor::start(metrics),
            status,
            snapshot: Snapshot::default(),
            pending: VecDeque::new(),
            pending_samples: 0,
            log_id,
            state_changes: diagnostics::Changes::default(),
        }
    }

    fn release(
        &mut self,
        now: u64,
        generation: u64,
        ending: bool,
        mut emit: impl FnMut(Packet) -> io::Result<()>,
    ) -> io::Result<bool> {
        self.monitor.read(&mut self.snapshot);
        let changed = self.snapshot.generation != generation;
        let state = self
            .snapshot
            .readings
            .back()
            .filter(|last| now.saturating_sub(last.end) < LIMIT)
            .map_or(State::Unknown, |last| last.state);
        let display = display_state(self.snapshot.readings.iter().rev().copied(), now);
        let display = if changed && matches!(display, State::Live | State::Outside) {
            State::Unknown
        } else {
            display
        };
        self.status.store(display as u8, Relaxed);
        if self.state_changes.update(display) {
            let state = match display {
                State::Unknown => "unknown",
                State::Muted => "muted",
                State::Live => "live",
                State::Outside => "outside",
                State::Ended => "ended",
                State::NoDevice => "no_device",
            };
            let reason = if display != State::Unknown {
                "-"
            } else if changed {
                "route_switch"
            } else if self
                .snapshot
                .readings
                .back()
                .is_none_or(|r| now.saturating_sub(r.end) >= LIMIT)
            {
                "probe_timeout"
            } else {
                self.snapshot.reason
            };
            diagnostics::event(
                self.log_id,
                format_args!("event=mic_state state={state} reason={reason}"),
            );
        }
        while let Some(packet) = self.pending.front() {
            let end = packet
                .time
                .saturating_add(pcm48::end_ticks(packet.samples.len() as u64));
            let decision = if changed {
                Some(Admission::Route)
            } else if !admit_timestamp(state, packet.timestamp_error) {
                Some(Admission::Timestamp)
            } else {
                bracket(
                    self.snapshot.readings.iter().copied(),
                    packet.time,
                    end,
                    now,
                )
            };
            let decision = match decision {
                Some(decision) => decision,
                None if ending => Admission::Tail,
                None if self.pending.len() >= MIC_PENDING_PACKETS
                    || self.pending_samples > MIC_PENDING_SAMPLES =>
                {
                    Admission::Capacity
                }
                None => break,
            };
            let Some(mut packet) = self.pending.pop_front() else {
                break;
            };
            self.pending_samples -= packet.samples.len();
            self.monitor.record_audio(decision, packet.samples.len());
            packet.withheld = decision != Admission::Admitted;
            pcm48::gate(&mut packet.samples, packet.withheld);
            emit(packet)?;
        }
        Ok(changed)
    }
}

fn capture_mic(
    mut gate: MicGate<'_>,
    stop: &AtomicBool,
    tx: &SyncSender<Event>,
    mut emit: impl FnMut(Packet) -> io::Result<()>,
) -> io::Result<()> {
    let started = Instant::now();
    let mut retry = MicRetry::default();
    while !stop.load(Relaxed) {
        let now = live_capture::now()?;
        let generation = gate.snapshot.generation;
        gate.release(now, generation, false, &mut emit)?;
        let generation = gate.snapshot.generation;
        let route = gate.snapshot.route.as_ref().filter(|_| {
            gate.snapshot.readings.back().is_some_and(|read| {
                read.state != State::NoDevice && now.saturating_sub(read.end) < LIMIT
            })
        });
        let ready = retry.ready(generation, started.elapsed());
        let Some(route) = route.filter(|_| ready).cloned() else {
            thread::sleep(TICK);
            continue;
        };
        let mut name = None;
        let mut delivered = false;
        let mut pipeline_error = None;
        let result = live_capture::capture(Source::Mic(&route), RECORD_RATE, stop, |event| {
            match event {
                CaptureEvent::Started(device) => name = device,
                CaptureEvent::Packet {
                    time,
                    samples,
                    lost,
                    timestamp_error,
                } => {
                    retry.delivered();
                    delivered = true;
                    if let Some(name) = name.take() {
                        diagnostics::event(
                            gate.log_id,
                            format_args!("event=mic_device name={}", diagnostics::Field(&name)),
                        );
                        let _ = tx.send(Event::MicDevice(Some(name)));
                    }
                    gate.pending_samples += samples.len();
                    gate.pending.push_back(Packet {
                        time,
                        samples: samples.to_vec(),
                        discontinuity: lost,
                        withheld: false,
                        timestamp_error,
                    });
                }
                CaptureEvent::Tick => {}
            }
            // A QPC or queue failure belongs to our pipeline, not the device.
            // Do not treat it as a recoverable endpoint error.
            match live_capture::now()
                .and_then(|now| gate.release(now, generation, false, &mut emit))
            {
                Ok(changed) => Ok(!changed),
                Err(error) => {
                    pipeline_error = Some(error);
                    Ok(false)
                }
            }
        });
        if let Some(error) = pipeline_error {
            return Err(error);
        }
        let now = live_capture::now()?;
        let switched = gate.release(now, generation, true, &mut emit)?;
        if stop.load(Relaxed) {
            break;
        }
        if delivered {
            diagnostics::event(gate.log_id, format_args!("event=mic_device name=none"));
            let _ = tx.send(Event::MicDevice(None));
            // Finalize speech before moving to another stream, even if it starts with no packets.
            emit(Packet {
                time: now,
                samples: Vec::new(),
                discontinuity: false,
                withheld: true,
                timestamp_error: false,
            })?;
        }
        if !switched {
            if let Err(error) = result {
                if retry.failed(started.elapsed()) {
                    report_mic_loss(tx, &error, gate.log_id);
                }
            }
        }
    }
    Ok(())
}

enum ChannelSource<'a> {
    Speaker(&'a str, bool),
    Mic(MicGate<'a>, &'a SyncSender<Event>),
}

struct Channel<'scope> {
    inbox: Receiver<Packet>,
    handle: ScopedJoinHandle<'scope, io::Result<()>>,
    queued: &'scope AudioBudget,
}

impl<'scope> Channel<'scope> {
    fn start(
        scope: &'scope thread::Scope<'scope, '_>,
        source: ChannelSource<'scope>,
        stop: &'scope AtomicBool,
        queued: &'scope AudioBudget,
        wake: &'scope SyncSender<()>,
        on_started: impl FnOnce() -> Input + Send + 'scope,
    ) -> Self {
        let (send, inbox) = mpsc::sync_channel(QUEUE);
        let handle = scope.spawn(move || {
            let mut converter = match &source {
                ChannelSource::Speaker(_, false) => None,
                _ => Some(Decimator::default()),
            };
            let mut enqueue = |recording: &mut Input, mut packet: Packet| {
                if let Some(converter) = &mut converter {
                    if packet.samples.is_empty() {
                        *converter = Decimator::default();
                    } else {
                        // The original, already-gated 48 kHz PCM goes only to the writer.
                        recording.packet(packet.time, &packet.samples);
                        if packet.withheld || packet.discontinuity {
                            converter.reset_history();
                        }
                        let first = converter.process(&mut packet.samples);
                        if packet.samples.is_empty() {
                            return Ok(());
                        }
                        packet.time += pcm48::ticks(first as u64);
                    }
                }
                let n = packet.samples.len() as u64;
                if !queued.reserve(n) {
                    return Err(overload());
                }
                send.try_send(packet).map_err(|error| {
                    queued.release(n);
                    match error {
                        mpsc::TrySendError::Full(_) => overload(),
                        mpsc::TrySendError::Disconnected(_) => {
                            io::Error::new(io::ErrorKind::Interrupted, "Phiên chép đã đóng.")
                        }
                    }
                })?;
                let _ = wake.try_send(());
                Ok(())
            };
            let result = match source {
                ChannelSource::Mic(gate, tx) => {
                    let mut recording = on_started();
                    capture_mic(gate, stop, tx, |packet| enqueue(&mut recording, packet))
                }
                ChannelSource::Speaker(id, recording_enabled) => {
                    let mut start = Some(on_started);
                    let mut recording = Input::default();
                    let rate = if recording_enabled {
                        RECORD_RATE
                    } else {
                        live_capture::RATE
                    };
                    live_capture::capture(Source::Speaker(id), rate, stop, |event| {
                        match event {
                            CaptureEvent::Started(_) => {
                                if let Some(start) = start.take() {
                                    recording = start();
                                }
                            }
                            CaptureEvent::Packet {
                                time,
                                samples,
                                lost,
                                timestamp_error,
                            } => {
                                enqueue(
                                    &mut recording,
                                    Packet {
                                        time,
                                        samples: samples.to_vec(),
                                        discontinuity: lost,
                                        withheld: false,
                                        timestamp_error,
                                    },
                                )?;
                            }
                            CaptureEvent::Tick => {}
                        }
                        Ok(true)
                    })
                }
            };
            drop(send);
            let _ = wake.try_send(());
            result
        });
        Self {
            inbox,
            handle,
            queued,
        }
    }

    fn accept(&self, feed: &mut Feed<'_>, packet: Packet) -> io::Result<()> {
        self.queued.release(packet.samples.len() as u64);
        feed.packet(packet)
    }

    fn queued_ms(&self) -> u64 {
        self.queued.queued_ms()
    }

    fn join(self) -> Tail<'scope> {
        let result = self
            .handle
            .join()
            .map_err(|_| io::Error::other("Luồng thu âm dừng bất ngờ."))
            .and_then(|result| result);
        Tail {
            inbox: self.inbox,
            queued: self.queued,
            result,
        }
    }
}

struct Tail<'a> {
    inbox: Receiver<Packet>,
    queued: &'a AudioBudget,
    result: io::Result<()>,
}

impl Tail<'_> {
    fn finish(
        &self,
        feed: &mut Feed<'_>,
        deadline: Instant,
        closing: &AtomicBool,
    ) -> (io::Result<()>, bool) {
        let packets = self.inbox.try_iter().inspect(|packet| {
            self.queued.release(packet.samples.len() as u64);
        });
        drain_tail(
            packets,
            Ok(()),
            || !closing.load(Relaxed) && Instant::now() < deadline,
            |packet| feed.packet(packet),
        )
    }
}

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

#[derive(Default)]
struct SessionStats {
    next_ms: u64,
    delay_sum: u64,
    delay_samples: u64,
    delay_max: u64,
    queue_max: [u64; 2],
    gaps: [u64; 2],
}

impl SessionStats {
    fn delay(&mut self, ms: u64, queue: u64) {
        self.delay_sum += ms;
        self.delay_samples += 1;
        self.delay_max = self.delay_max.max(ms);
        self.queue_max[0] = self.queue_max[0].max(queue);
    }

    fn report(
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

    fn report_gaps(&mut self, id: u64, speaker: &Feed<'_>, mic: Option<&Feed<'_>>) {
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

struct Metrics {
    file: io::BufWriter<std::fs::File>,
    last: Instant,
    lag_max_ms: u64,
    mic: Option<Arc<ProbeMetrics>>,
}

impl Metrics {
    fn open(recording: bool) -> io::Result<Option<Self>> {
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

    fn write(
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

    fn mic_tail(&mut self) -> io::Result<()> {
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
                break Err(io::Error::other("Đã đạt giới hạn 8 giờ cho một phiên."));
            }
            if speaker.handle.is_finished() {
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
                let mic_ended = microphone
                    .as_ref()
                    .is_some_and(|channel| channel.handle.is_finished());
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
            return Err(io::Error::other(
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
