//! Bounded recording queues and one exclusively created output per session.
use std::{
    fs::{self, File},
    io,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError},
        Arc,
    },
};

use super::{
    live_time::{MIC_SILENCE_GUARD, SILENCE_GUARD},
    pcm48,
};

pub(crate) mod mp4;

const QUEUE: usize = 1600; // 16 seconds at one packet every 10 ms, per source.
pub(crate) const RATE: u32 = 48_000;
pub(crate) const BYTES_PER_SECOND: u32 = 12_000;
pub(crate) const FRAME: u32 = 1024;

pub(crate) struct Request {
    pub(crate) folder: Option<PathBuf>,
    pub(crate) stem: String,
}

pub(crate) fn arm(
    request: Option<Request>,
    start: impl FnOnce(Request, Inbox, Inbox) -> io::Result<()>,
) -> io::Result<(Input, Input)> {
    let Some(request) = request else {
        return Ok((Input::default(), Input::default()));
    };
    let (speaker, speaker_inbox) = Input::queue();
    let (mic, mic_inbox) = Input::queue();
    start(request, speaker_inbox, mic_inbox)?;
    Ok((speaker, mic))
}

struct Packet {
    time: u64,
    samples: Vec<i16>,
}

#[derive(Default)]
pub(crate) struct Input {
    sender: Option<SyncSender<Packet>>,
    overflow: Option<Arc<AtomicBool>>,
}

pub(crate) struct Inbox {
    receiver: Receiver<Packet>,
    overflow: Arc<AtomicBool>,
}

impl Input {
    fn queue() -> (Self, Inbox) {
        let (sender, receiver) = mpsc::sync_channel(QUEUE);
        let overflow = Arc::new(AtomicBool::new(false));
        (
            Self {
                sender: Some(sender),
                overflow: Some(Arc::clone(&overflow)),
            },
            Inbox { receiver, overflow },
        )
    }

    pub(crate) fn packet(&mut self, time: u64, samples: &[i16]) {
        if let Some(sender) = &self.sender {
            if let Err(error) = sender.try_send(Packet {
                time,
                samples: samples.to_vec(),
            }) {
                match error {
                    TrySendError::Full(_) => {
                        if let Some(flag) = &self.overflow {
                            flag.store(true, Ordering::Release);
                        }
                    }
                    TrySendError::Disconnected(_) => self.sender = None,
                }
            }
        }
    }
}

struct Source {
    inbox: Inbox,
    pending: Option<(u64, usize, Vec<i16>)>,
    closed: bool,
}

impl Source {
    fn new(inbox: Inbox) -> Self {
        Self {
            inbox,
            pending: None,
            closed: false,
        }
    }

    // Returns the first sample at which this source must be polled again.
    // Empty queues do not hold back the other source beyond the QPC guard.
    fn limit(&mut self, origin: u64, cursor: u64, idle: u64) -> u64 {
        if let Some((start, trim, samples)) = &self.pending {
            let end = start + (samples.len() - trim) as u64;
            if end > cursor {
                return end;
            }
        }
        self.pending = None;
        if self.closed {
            return u64::MAX;
        }
        // Bound work even after a suspend leaves a queue full of stale packets.
        for _ in 0..16 {
            match self.inbox.receiver.try_recv() {
                Ok(packet) => {
                    let trim = (origin.saturating_sub(packet.time) * u64::from(RATE))
                        .div_ceil(10_000_000)
                        .min(packet.samples.len() as u64) as usize;
                    let start = sample_at(origin, packet.time + pcm48::ticks(trim as u64));
                    let end = start + (packet.samples.len() - trim) as u64;
                    if trim < packet.samples.len() && end > cursor {
                        self.pending = Some((start, trim, packet.samples));
                        return end;
                    }
                }
                Err(TryRecvError::Empty) => return idle,
                Err(TryRecvError::Disconnected) => {
                    self.closed = true;
                    return u64::MAX;
                }
            }
        }
        cursor
    }

    fn sample(&self, at: u64) -> i32 {
        self.pending.as_ref().map_or(0, |(start, trim, pcm)| {
            if at < *start {
                0
            } else {
                i32::from(pcm[trim + (at - start) as usize])
            }
        })
    }
}

fn sample_at(origin: u64, time: u64) -> u64 {
    pcm48::samples_at(time.saturating_sub(origin))
}

pub(crate) struct Mixer {
    origin: u64,
    cursor: u64,
    speaker: Source,
    mic: Source,
}

impl Mixer {
    pub(crate) fn new(origin: u64, speaker: Inbox, mic: Inbox) -> Self {
        Self {
            origin,
            cursor: 0,
            speaker: Source::new(speaker),
            mic: Source::new(mic),
        }
    }

    // At most one caller-sized PCM block per poll. The clock is sampled before
    // inspecting the queues, so delayed packets cannot shift committed audio.
    pub(crate) fn poll(&mut self, now: u64, block: &mut [i16]) -> Option<usize> {
        let idle = sample_at(self.origin, now.saturating_sub(SILENCE_GUARD));
        let mic_idle = sample_at(self.origin, now.saturating_sub(MIC_SILENCE_GUARD));
        let mut written = 0;
        while written < block.len() {
            let speaker = self.speaker.limit(self.origin, self.cursor, idle);
            let mic = self.mic.limit(self.origin, self.cursor, mic_idle);
            if self.speaker.closed && self.mic.closed {
                return (written != 0).then_some(written);
            }
            // Capture timestamps can lead QPC briefly; do not fill ahead of it.
            let limit = speaker.min(mic).min(sample_at(self.origin, now));
            let count = limit
                .saturating_sub(self.cursor)
                .min((block.len() - written) as u64) as usize;
            if count == 0 {
                break;
            }
            for dst in &mut block[written..written + count] {
                *dst = mix(
                    self.speaker.sample(self.cursor),
                    self.mic.sample(self.cursor),
                );
                self.cursor += 1;
            }
            written += count;
        }
        Some(written)
    }

    pub(crate) fn overflowed(&self) -> bool {
        [&self.speaker, &self.mic]
            .iter()
            .any(|source| source.inbox.overflow.load(Ordering::Acquire))
    }
}

// A memoryless soft knee for loud same-polarity overlap. A single source and
// ordinary-level overlap stay bit-exact. No shared gain envelope or wrap.
fn mix(a: i32, b: i32) -> i16 {
    const KNEE: i32 = 24_576;
    let sum = a + b;
    let excess = sum.abs() - KNEE;
    if excess <= 0 || a == 0 || b == 0 || a.signum() != b.signum() {
        return sum as i16;
    }
    let ceiling = if sum < 0 { 32_768 } else { 32_767 };
    let room = ceiling - KNEE;
    let compressed = KNEE + excess * room / (excess + room);
    (sum.signum() * compressed.max(a.abs()).max(b.abs())) as i16
}

pub(crate) struct Output {
    pub(crate) path: PathBuf,
    pub(crate) file: File,
}

impl Request {
    pub(crate) fn open(&self) -> io::Result<Output> {
        let folder = self
            .folder
            .as_deref()
            .ok_or_else(|| io::Error::other("Không tìm thấy thư mục Documents."))?;
        open(folder, &self.stem).map_err(|error| {
            io::Error::new(
                error.kind(),
                format!(
                    "Không tạo được bản ghi âm trong thư mục “{}”. Chi tiết hệ thống: {error}",
                    folder.display()
                ),
            )
        })
    }
}

fn open(folder: &Path, stem: &str) -> io::Result<Output> {
    fs::create_dir_all(folder)?;
    for n in 1_u32.. {
        let base = if n == 1 {
            stem.to_owned()
        } else {
            format!("{stem}-{n}")
        };
        let path = folder.join(format!("{base}.m4a"));
        // Don't reuse a session name from an older transcript or mic-only file.
        if folder.join(format!("{base}.txt")).try_exists()?
            || folder.join(format!("{base}.srt")).try_exists()?
            || folder.join(format!("{base}-mic.m4a")).try_exists()?
        {
            continue;
        }
        match File::create_new(&path) {
            Ok(file) => return Ok(Output { path, file }),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    unreachable!("recording name space exhausted")
}

#[cfg(test)]
mod tests;
