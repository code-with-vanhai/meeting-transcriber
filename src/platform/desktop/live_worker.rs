use std::{
    fs::OpenOptions,
    io::{self, Write},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError},
    },
    thread::{self, ScopedJoinHandle},
    time::{Duration, Instant},
};

use tinyasr::{Event as AsrEvent, Session};

use super::{load, Event};
use crate::{
    core::{live_time::Timeline, Cue},
    platform::{
        asr::{self, Language},
        live_capture,
    },
};

const RATE: u64 = tinyasr::SAMPLE_RATE as u64;
const QUEUE: usize = 128;
const TICK: Duration = Duration::from_millis(40);
const UI: Duration = Duration::from_millis(250);
const METRICS: Duration = Duration::from_secs(1);
const MAX_TEXT_BYTES: usize = 2 * 1024 * 1024;
const MAX_SESSION: Duration = Duration::from_secs(8 * 60 * 60);
const METRICS_ENV: &str = "MEETING_TRANSCRIBER_METRICS";

struct Packet {
    time: u64,
    samples: Vec<i16>,
    discontinuity: bool,
}

struct Channel<'scope> {
    inbox: Receiver<Packet>,
    handle: ScopedJoinHandle<'scope, io::Result<()>>,
    queued: &'scope AtomicU64,
    audible: &'scope AtomicBool,
}

impl<'scope> Channel<'scope> {
    fn start(
        scope: &'scope thread::Scope<'scope, '_>,
        id: Option<&'scope str>,
        stop: &'scope AtomicBool,
        queued: &'scope AtomicU64,
        audible: &'scope AtomicBool,
    ) -> Self {
        let (send, inbox) = mpsc::sync_channel(QUEUE);
        let handle = scope.spawn(move || {
            live_capture::capture(
                id,
                stop,
                |time, samples, discontinuity| {
                    queued.fetch_add(samples.len() as u64, Relaxed);
                    send.try_send(Packet {
                        time,
                        samples: samples.to_vec(),
                        discontinuity,
                    })
                    .map_err(|error| {
                        queued.fetch_sub(samples.len() as u64, Relaxed);
                        match error {
                            mpsc::TrySendError::Full(_) => {
                                io::Error::other("Bộ chép không theo kịp âm thanh; bộ đệm đã đầy.")
                            }
                            mpsc::TrySendError::Disconnected(_) => {
                                io::Error::new(io::ErrorKind::Interrupted, "Phiên chép đã đóng.")
                            }
                        }
                    })
                },
                |playing| audible.store(playing, Relaxed),
            )
        });
        Self {
            inbox,
            handle,
            queued,
            audible,
        }
    }

    fn accept(&self, feed: &mut Feed<'_>, packet: Packet) -> io::Result<()> {
        self.queued.fetch_sub(packet.samples.len() as u64, Relaxed);
        feed.packet(packet)
    }

    fn queued_ms(&self) -> u64 {
        self.queued.load(Relaxed) * 1000 / RATE
    }

    fn finish(self, feed: &mut Feed<'_>) -> io::Result<()> {
        let mut result = Ok(());
        while let Ok(packet) = self.inbox.recv() {
            if result.is_ok() {
                result = self.accept(feed, packet);
            }
        }
        let capture = self
            .handle
            .join()
            .map_err(|_| io::Error::other("Luồng thu âm dừng bất ngờ."))?;
        result.and(capture)
    }
}

struct Feed<'a> {
    engine: Session<'a>,
    time: Timeline,
    partial: Option<Cue>,
    ready: Vec<Cue>,
    mono: Vec<f32>,
    last_end: u64,
    changed: bool,
    inference: Duration,
    suffix: &'static str,
    packets: u64,
    gaps: u64,
}

impl<'a> Feed<'a> {
    fn new(engine: Session<'a>, origin: u64, suffix: &'static str) -> Self {
        Self {
            engine,
            time: Timeline::new(origin),
            suffix,
            partial: None,
            ready: Vec::new(),
            mono: Vec::new(),
            last_end: 0,
            changed: false,
            inference: Duration::ZERO,
            packets: 0,
            gaps: 0,
        }
    }

    fn packet(&mut self, packet: Packet) -> io::Result<()> {
        let pad = self
            .time
            .padding_for_packet(packet.time)
            .ok_or_else(|| io::Error::other("Âm thanh đến quá muộn để giữ đúng mốc thời gian."))?;
        if packet.discontinuity && self.packets != 0 {
            self.gaps += 1;
        }
        self.packets += 1;
        self.silence(pad);
        self.mono.clear();
        self.mono
            .extend(packet.samples.into_iter().map(|s| f32::from(s) / 32768.0));
        let start = Instant::now();
        let events = self.engine.push(&self.mono);
        self.inference += start.elapsed();
        self.time.advance(self.mono.len() as u64);
        self.apply(events);
        Ok(())
    }

    fn silence(&mut self, mut count: u64) {
        const ZERO: [f32; 1600] = [0.0; 1600];
        while count != 0 {
            let n = count.min(ZERO.len() as u64) as usize;
            let start = Instant::now();
            let events = self.engine.push(&ZERO[..n]);
            self.inference += start.elapsed();
            self.time.advance(n as u64);
            self.apply(events);
            count -= n as u64;
        }
    }

    fn apply(&mut self, events: Vec<AsrEvent>) {
        for event in events {
            match event {
                AsrEvent::Commit(words) => {
                    self.changed |= self.partial.take().is_some();
                    if let Some(mut cue) = asr::cue(words.iter()) {
                        cue.start_ms = cue.start_ms.max(self.last_end);
                        cue.end_ms = cue.end_ms.min(self.time.fed_ms());
                        if cue.end_ms > cue.start_ms {
                            self.last_end = cue.end_ms;
                            cue.text.push_str(self.suffix);
                            self.ready.push(cue);
                            self.changed = true;
                        }
                    }
                }
                AsrEvent::Partial { open, tail } => {
                    let next = asr::cue(open.iter().chain(&tail)).map(|mut cue| {
                        cue.text.push_str(self.suffix);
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
    }

    fn flush(&mut self) {
        let events = self.engine.finish();
        self.apply(events);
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
    mic: Option<&AtomicBool>,
    lang: Language,
    stop: &AtomicBool,
    tx: &SyncSender<Event>,
) {
    let result = recognize(id, mic, lang, stop, tx);
    let (cues, result, user_stopped) =
        result.unwrap_or_else(|error| (Vec::new(), Err(error), false));
    let _ = tx.send(Event::Finished(cues, result, user_stopped));
}

type Outcome = (Vec<Cue>, io::Result<()>, bool);

fn recognize(
    id: &str,
    mic: Option<&AtomicBool>,
    lang: Language,
    stop: &AtomicBool,
    tx: &SyncSender<Event>,
) -> io::Result<Outcome> {
    let models = load(lang)?;
    let mut metrics = Metrics::open()?;
    let origin = live_capture::now()?;
    let mut speaker_feed = Feed::new(asr::live_session(&models, lang)?, origin, "");
    let mut mic_feed = mic
        .map(|_| asr::live_session(&models, lang))
        .transpose()?
        .map(|engine| Feed::new(engine, origin, " (micro)"));
    if stop.load(Relaxed) {
        return Ok((Vec::new(), Ok(()), true));
    }
    let (speaker_queued, mic_queued) = (AtomicU64::new(0), AtomicU64::new(0));
    let audible = AtomicBool::new(false);
    let mut cues = Vec::new();
    let result = thread::scope(|scope| {
        let speaker = Channel::start(scope, Some(id), stop, &speaker_queued, &audible);
        let mut microphone =
            mic.map(|stop| Channel::start(scope, None, stop, &mic_queued, &audible));
        let mut live = Live {
            tx,
            cues: &mut cues,
            bytes: 0,
            last_ui: Instant::now() - METRICS,
            audible: false,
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
            match speaker.inbox.recv_timeout(TICK) {
                Ok(packet) => {
                    if let Some(metrics) = metrics.as_mut() {
                        metrics.lag_max_ms = metrics
                            .lag_max_ms
                            .max(live_capture::now()?.saturating_sub(packet.time) / 10_000);
                    }
                    speaker.accept(&mut speaker_feed, packet)?;
                }
                Err(RecvTimeoutError::Timeout) => {
                    speaker_feed.silence(speaker_feed.time.padding_for_idle(live_capture::now()?));
                }
                Err(RecvTimeoutError::Disconnected) => {
                    ended = true;
                    break Ok(());
                }
            }
            let mut mic_closed = false;
            if let Some((channel, feed)) = microphone.as_ref().zip(mic_feed.as_mut()) {
                for _ in 0..QUEUE {
                    match channel.inbox.try_recv() {
                        Ok(packet) => channel.accept(feed, packet)?,
                        Err(TryRecvError::Empty) => {
                            feed.silence(feed.time.padding_for_idle(live_capture::now()?));
                            break;
                        }
                        Err(TryRecvError::Disconnected) => {
                            mic_closed = true;
                            break;
                        }
                    }
                }
            }
            if mic_closed {
                if !mic.is_some_and(|stop| stop.load(Relaxed)) {
                    ended = true;
                    break Ok(());
                }
                if let Some((channel, feed)) = microphone.take().zip(mic_feed.as_mut()) {
                    channel.finish(feed)?;
                    feed.flush();
                }
            }
            let elapsed = started.elapsed().as_millis() as u64;
            live.publish(
                &mut speaker_feed,
                mic_feed.as_mut(),
                elapsed,
                speaker.audible.load(Relaxed),
            )?;
            if let Some(metrics) = metrics.as_mut().filter(|m| m.last.elapsed() >= METRICS) {
                metrics.write(
                    elapsed,
                    &speaker,
                    &speaker_feed,
                    microphone.as_ref().zip(mic_feed.as_ref()),
                )?;
            }
        })();
        let user_stopped = !ended && run.is_ok() && stop.load(Relaxed);
        stop.store(true, Relaxed);
        if let Some(mic_stop) = mic {
            mic_stop.store(true, Relaxed);
        }
        let speaker_result = speaker.finish(&mut speaker_feed);
        let mic_result = match microphone.zip(mic_feed.as_mut()) {
            Some((channel, feed)) => channel.finish(feed),
            None => Ok(()),
        };
        if let Some(feed) = mic_feed.as_mut() {
            feed.flush();
        }
        speaker_feed.flush();
        cues.extend(take_ready(&mut speaker_feed, mic_feed.as_mut()));
        (run.and(speaker_result).and(mic_result), user_stopped)
    });
    Ok((cues, result.0, result.1))
}

struct Live<'a> {
    tx: &'a SyncSender<Event>,
    cues: &'a mut Vec<Cue>,
    bytes: usize,
    last_ui: Instant,
    audible: bool,
    gaps: u64,
}

impl Live<'_> {
    fn publish(
        &mut self,
        speaker: &mut Feed<'_>,
        mut mic: Option<&mut Feed<'_>>,
        elapsed: u64,
        audible: bool,
    ) -> io::Result<()> {
        let gaps = speaker.gaps + mic.as_ref().map_or(0, |feed| feed.gaps);
        let changed = speaker.changed
            || mic.as_ref().is_some_and(|feed| feed.changed)
            || audible != self.audible
            || gaps != self.gaps;
        if self.last_ui.elapsed() < UI || (!changed && self.last_ui.elapsed() < METRICS) {
            return Ok(());
        }
        let partial = speaker
            .partial
            .as_ref()
            .or_else(|| mic.as_ref().and_then(|feed| feed.partial.as_ref()))
            .cloned();
        let fresh = take_ready(speaker, mic.as_deref_mut());
        self.bytes += fresh.iter().map(|cue| cue.text.len() + 32).sum::<usize>();
        self.cues.extend(fresh.iter().cloned());
        speaker.changed = false;
        if let Some(feed) = mic {
            feed.changed = false;
        }
        self.audible = audible;
        self.gaps = gaps;
        self.last_ui = Instant::now();
        self.tx
            .send(Event::Live(partial, fresh, elapsed, audible, gaps))
            .map_err(io::Error::other)?;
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
