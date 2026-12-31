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

use super::live_time::{SILENCE_GUARD, TICKS_PER_SAMPLE};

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
                if let Some(flag) = &self.overflow {
                    flag.store(matches!(error, TrySendError::Full(_)), Ordering::Release);
                }
                self.sender = None;
            }
        }
    }
}

struct Source {
    inbox: Inbox,
    pending: Option<(u64, Vec<i16>)>,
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
        if let Some((start, samples)) = &self.pending {
            let end = start + samples.len() as u64;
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
                    let start = sample_at(origin, packet.time);
                    let end = start + packet.samples.len() as u64;
                    if end > cursor {
                        self.pending = Some((start, packet.samples));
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
        self.pending.as_ref().map_or(0, |(start, pcm)| {
            if at < *start {
                0
            } else {
                i32::from(pcm[(at - start) as usize])
            }
        })
    }
}

fn sample_at(origin: u64, time: u64) -> u64 {
    time.saturating_sub(origin) / TICKS_PER_SAMPLE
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
    pub(crate) fn poll(&mut self, now: u64, mute_at: u64, block: &mut [i16]) -> Option<usize> {
        let idle = sample_at(self.origin, now.saturating_sub(SILENCE_GUARD));
        let mic_end = if mute_at == 0 {
            u64::MAX
        } else {
            sample_at(self.origin, mute_at)
        };
        let mut written = 0;
        while written < block.len() {
            let speaker = self.speaker.limit(self.origin, self.cursor, idle);
            let mic = self.mic.limit(self.origin, self.cursor, idle);
            if self.speaker.closed && self.mic.closed {
                return (written != 0).then_some(written);
            }
            // Never render future PCM: a mute click can race this poll but
            // cannot predate the clock sampled before reading the mute cutoff.
            let limit = speaker.min(mic).min(sample_at(self.origin, now));
            let count = limit
                .saturating_sub(self.cursor)
                .min((block.len() - written) as u64) as usize;
            if count == 0 {
                break;
            }
            for dst in &mut block[written..written + count] {
                let speaker = self.speaker.sample(self.cursor);
                let mic = if self.cursor < mic_end {
                    self.mic.sample(self.cursor)
                } else {
                    0
                };
                // Fixed gain leaves headroom even for two in-phase full-scale sources.
                *dst = ((speaker + mic) * 3 / 8) as i16;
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
