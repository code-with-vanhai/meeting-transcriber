use std::{
    collections::VecDeque,
    fs::OpenOptions,
    io::{self, Write},
    sync::{
        atomic::{AtomicBool, AtomicU8, Ordering::Relaxed},
        mpsc::{self, Receiver, SyncSender, TryRecvError},
    },
    thread::{self, ScopedJoinHandle},
    time::{Duration, Instant},
};

use tinyasr::Event as AsrEvent;

use super::super::recording;
use super::{load, Event, LiveUpdates};
use crate::{
    core::{
        live_delivery::{capture_result, drain_tail, preserve_tail, stop_microphone, Update},
        live_time::{AudioBudget, Timeline, TICKS_PER_SAMPLE},
        recording::{Input, Request},
        teams_mic::{bracket, Reading, State, LIMIT},
        Cue,
    },
    platform::{
        asr::{self, Language},
        asr_turn::Recognizer,
        live_capture::{self, teams::Monitor},
    },
};

const QUEUE: usize = 2048;
const MIC_BATCH: usize = 16;
const TICK: Duration = Duration::from_millis(40);
const STOP_GRACE: Duration = Duration::from_millis(750);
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
}

struct MicGate<'a> {
    monitor: Monitor,
    status: &'a AtomicU8,
    readings: VecDeque<Reading>,
    pending: VecDeque<Packet>,
}

impl<'a> MicGate<'a> {
    fn start(status: &'a AtomicU8) -> Self {
        Self {
            monitor: Monitor::start(),
            status,
            readings: VecDeque::new(),
            pending: VecDeque::new(),
        }
    }

    fn release(
        &mut self,
        now: u64,
        ending: bool,
        mut emit: impl FnMut(Packet) -> io::Result<()>,
    ) -> io::Result<()> {
        self.monitor.read(&mut self.readings);
        let state = self
            .readings
            .back()
            .filter(|last| now.saturating_sub(last.end) < LIMIT)
            .map_or(State::Unknown, |last| last.state);
        self.status.store(state as u8, Relaxed);
        while let Some(packet) = self.pending.front() {
            let end = packet
                .time
                .saturating_add(packet.samples.len() as u64 * TICKS_PER_SAMPLE);
            let decision = bracket(self.readings.iter().copied(), packet.time, end, now);
            // Bound both time and packet count, even if timestamps are discontinuous.
            if decision.is_none() && !ending && self.pending.len() < 128 {
                break;
            }
            let Some(mut packet) = self.pending.pop_front() else {
                break;
            };
            packet.withheld = decision != Some(true);
            if packet.withheld {
                packet.samples.fill(0);
            }
            emit(packet)?;
        }
        Ok(())
    }
}

struct Channel<'scope> {
    inbox: Receiver<Packet>,
    handle: ScopedJoinHandle<'scope, io::Result<()>>,
    queued: &'scope AudioBudget,
}

impl<'scope> Channel<'scope> {
    fn start(
        scope: &'scope thread::Scope<'scope, '_>,
        id: Option<&'scope str>,
        stop: &'scope AtomicBool,
        queued: &'scope AudioBudget,
        wake: &'scope SyncSender<()>,
        gate: Option<MicGate<'scope>>,
        on_started: impl FnOnce() -> Input + Send + 'scope,
    ) -> Self {
        let (send, inbox) = mpsc::sync_channel(QUEUE);
        let handle = scope.spawn(move || {
            let enqueue = |recording: &mut Input, packet: Packet| {
                let n = packet.samples.len() as u64;
                if !queued.reserve(n) {
                    return Err(overload());
                }
                recording.packet(packet.time, &packet.samples);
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
            let result = live_capture::capture(
                id,
                stop,
                || (on_started(), gate),
                |(recording, gate), time, samples, discontinuity| {
                    let packet = Packet {
                        time,
                        samples: samples.to_vec(),
                        discontinuity,
                        withheld: false,
                    };
                    if let Some(gate) = gate {
                        gate.pending.push_back(packet);
                        gate.release(live_capture::now()?, false, |packet| {
                            enqueue(recording, packet)
                        })
                    } else {
                        enqueue(recording, packet)
                    }
                },
                |(mut recording, gate)| {
                    if let Some(mut gate) = gate {
                        gate.release(live_capture::now()?, true, |packet| {
                            enqueue(&mut recording, packet)
                        })?;
                    }
                    Ok(())
                },
            );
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
        }
    }

    fn packet(&mut self, packet: Packet) -> io::Result<()> {
        let (pad, trim, gap) = self.time.align_packet(
            packet.time,
            packet.samples.len(),
            packet.discontinuity && self.packets != 0,
        );
        self.gaps += u64::from(gap);
        if trim == packet.samples.len() {
            return Ok(());
        }
        self.packets += 1;
        if packet.withheld {
            if std::mem::take(&mut self.admitted) {
                self.flush()?;
            }
            return self.silence(pad + (packet.samples.len() - trim) as u64);
        }
        self.admitted = true;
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

struct Metrics {
    file: io::BufWriter<std::fs::File>,
    last: Instant,
    lag_max_ms: u64,
}

impl Metrics {
    fn open() -> io::Result<Option<Self>> {
        let Some(path) = std::env::var_os(METRICS_ENV).filter(|path| !path.is_empty()) else {
            return Ok(None);
        };
        let file = OpenOptions::new().write(true).create_new(true).open(path)?;
        Ok(Some(Self {
            file: io::BufWriter::new(file),
            last: Instant::now(),
            lag_max_ms: 0,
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
        writeln!(self.file)?;
        self.file.flush()
    }
}

pub(in crate::platform::desktop) fn run_live(
    id: &str,
    lang: Language,
    stop: &AtomicBool,
    tx: &SyncSender<Event>,
    updates: &LiveUpdates,
    recording: Option<Request>,
) {
    let result = recognize(id, lang, stop, updates, recording, tx);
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
) -> io::Result<Outcome> {
    let models = load(lang)?;
    let mut metrics = Metrics::open()?;
    let origin = live_capture::now()?;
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
            Some(id),
            stop,
            &speaker_queued,
            &wake,
            None,
            move || {
                if stop.load(Relaxed) {
                    return Input::default();
                }
                let (speaker_input, mic_input) = recording::start(scope, recording, origin, tx);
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
                None,
                stop,
                &mic_queued,
                &wake,
                Some(MicGate::start(&updates.mic_state)),
                move || {
                    let _ = tx.send(Event::MicStarted);
                    mic_input
                },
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
        let run = (|| loop {
            if stop.load(Relaxed) {
                break Ok(());
            }
            if started.elapsed() >= MAX_SESSION {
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
                    if let Some(metrics) = metrics.as_mut() {
                        metrics.lag_max_ms = metrics
                            .lag_max_ms
                            .max(live_capture::now()?.saturating_sub(packet.time) / 10_000);
                    }
                    speaker.accept(&mut speaker_feed, packet)?;
                }
                Err(TryRecvError::Empty) => {
                    speaker_feed
                        .silence(speaker_feed.time.padding_for_idle(live_capture::now()?))?;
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
                        let deadline = Instant::now() + STOP_GRACE;
                        let tail = channel.join();
                        if let Err(error) = &tail.result {
                            report_mic_loss(tx, error);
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
                            channel.accept(feed, packet)?;
                        }
                        Err(TryRecvError::Empty) => {
                            feed.silence(feed.time.padding_for_idle(live_capture::now()?))?;
                            break;
                        }
                        Err(TryRecvError::Disconnected) => break,
                    }
                }
            }
            let elapsed = started.elapsed().as_millis() as u64;
            live.publish(&mut speaker_feed, mic_feed.as_mut(), elapsed)?;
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
            report_mic_loss(tx, error);
        }
        let preserve = run.is_ok() && preserve_tail(user_stopped, &[&speaker.result]);
        let deadline = stopped_at + if preserve { STOP_GRACE } else { Duration::ZERO };
        let (speaker_decode, speaker_skipped) =
            speaker.finish(&mut speaker_feed, deadline, &updates.closing);
        let (mic_decode, mic_skipped) = match microphone.as_ref().zip(mic_feed.as_mut()) {
            Some((tail, feed)) => tail.finish(feed, deadline, &updates.closing),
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
        let result = capture_result(
            [run, speaker.result, speaker_decode, mic_decode, flush],
            speaker_skipped || mic_skipped,
        );
        (result, user_stopped)
    });
    Ok((cues, result.0, result.1))
}

fn report_mic_loss(tx: &SyncSender<Event>, error: &io::Error) {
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
