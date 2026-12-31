//! Capture queues, microphone admission, and capture tail delivery.
use std::{
    collections::VecDeque,
    sync::{atomic::AtomicU8, mpsc::Receiver},
    thread::ScopedJoinHandle,
};

use super::{
    diagnostics, io, live_capture, mpsc, report_mic_loss, thread, Arc, AtomicBool, AudioBudget,
    Event, Feed, Instant, Relaxed, SyncSender, MIC_SILENCE_GUARD, TICK,
};
use crate::{
    core::{
        live_delivery::drain_tail,
        pcm48::{self, Decimator},
        recording::{Input, RATE as RECORD_RATE},
        teams_mic::{admit_timestamp, bracket, display_state, Admission, MicRetry, State, LIMIT},
    },
    platform::live_capture::{
        teams::{Monitor, ProbeMetrics, Snapshot},
        CaptureEvent, Source,
    },
};

const QUEUE: usize = 2048;
const MIC_PENDING_SAMPLES: usize = (MIC_SILENCE_GUARD * RECORD_RATE as u64 / 10_000_000) as usize;
const MIC_PENDING_PACKETS: usize = 1024;

fn overload() -> io::Error {
    io::Error::new(
        io::ErrorKind::WouldBlock,
        "Bộ chép không theo kịp âm thanh; bộ đệm đã đầy.",
    )
}

pub(super) struct Packet {
    pub(super) time: u64,
    pub(super) samples: Vec<i16>,
    pub(super) discontinuity: bool,
    pub(super) withheld: bool,
    pub(super) timestamp_error: bool,
}

pub(super) struct MicGate<'a> {
    monitor: Monitor,
    status: &'a AtomicU8,
    snapshot: Snapshot,
    pending: VecDeque<Packet>,
    pending_samples: usize,
    log_id: u64,
    state_changes: diagnostics::Changes<(State, &'static str)>,
}

impl<'a> MicGate<'a> {
    pub(super) fn start(
        status: &'a AtomicU8,
        metrics: Option<Arc<ProbeMetrics>>,
        log_id: u64,
    ) -> Self {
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
        if self.state_changes.update((display, reason)) {
            let state = match display {
                State::Unknown => "unknown",
                State::Muted => "muted",
                State::Live => "live",
                State::Outside => "outside",
                State::Ended => "ended",
                State::NoDevice => "no_device",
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

pub(super) enum ChannelSource<'a> {
    Speaker(&'a str, bool),
    Mic(MicGate<'a>, &'a SyncSender<Event>),
}

pub(super) struct Channel<'scope> {
    pub(super) inbox: Receiver<Packet>,
    handle: ScopedJoinHandle<'scope, io::Result<()>>,
    queued: &'scope AudioBudget,
}

impl<'scope> Channel<'scope> {
    pub(super) fn start(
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

    pub(super) fn accept(&self, feed: &mut Feed<'_>, packet: Packet) -> io::Result<()> {
        self.queued.release(packet.samples.len() as u64);
        feed.packet(packet)
    }

    pub(super) fn is_finished(&self) -> bool {
        self.handle.is_finished()
    }

    pub(super) fn queued_ms(&self) -> u64 {
        self.queued.queued_ms()
    }

    pub(super) fn join(self) -> Tail<'scope> {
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

pub(super) struct Tail<'a> {
    pub(super) inbox: Receiver<Packet>,
    queued: &'a AudioBudget,
    pub(super) result: io::Result<()>,
}

impl Tail<'_> {
    pub(super) fn finish(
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
