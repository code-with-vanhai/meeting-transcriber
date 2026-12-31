//! Bounded recording input and paired, exclusively created output paths.
use std::{
    fs::{self, File},
    io,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender, TrySendError},
        Arc,
    },
};

use super::live_time::Timeline;

pub(crate) mod mp4;

const QUEUE: usize = 256;
pub(crate) const RATE: u32 = 48_000;
pub(crate) const BYTES_PER_SECOND: u32 = 12_000;
pub(crate) const FRAME: u32 = 1024;

pub(crate) struct Request {
    pub(crate) folder: Option<PathBuf>,
    pub(crate) stem: String,
}

pub(crate) fn arm(
    request: Option<Request>,
    mic: bool,
    start: impl FnOnce(Request, Inbox, Option<Inbox>) -> io::Result<()>,
) -> io::Result<(Input, Input)> {
    let Some(request) = request else {
        return Ok((Input::default(), Input::default()));
    };
    let (speaker, inbox) = Input::queue();
    let (mic, mic_inbox) = mic.then(Input::queue).unzip();
    start(request, inbox, mic_inbox)?;
    Ok((speaker, mic.unwrap_or_default()))
}

pub(crate) struct Packet {
    pub(crate) time: u64,
    pub(crate) samples: Vec<i16>,
}

#[derive(Default)]
pub(crate) struct Input {
    sender: Option<SyncSender<Packet>>,
    overflow: Option<Arc<AtomicBool>>,
}

pub(crate) struct Inbox {
    pub(crate) receiver: Receiver<Packet>,
    pub(crate) overflow: Arc<AtomicBool>,
}

impl Input {
    pub(crate) fn queue() -> (Self, Inbox) {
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

pub(crate) trait Pcm {
    fn write(&mut self, input: &[i16]) -> io::Result<()>;
}

pub(crate) struct Aligned<T> {
    time: Timeline,
    pub(crate) output: T,
}

impl<T: Pcm> Aligned<T> {
    pub(crate) fn new(origin: u64, output: T) -> Self {
        Self {
            time: Timeline::new(origin),
            output,
        }
    }

    pub(crate) fn packet(&mut self, packet: Packet) -> io::Result<()> {
        let pad = self.time.padding_for_packet(packet.time).ok_or_else(|| {
            io::Error::other("Gói âm thanh đến quá muộn để giữ đúng mốc thời gian.")
        })?;
        self.silence(pad)?;
        self.output.write(&packet.samples)?;
        self.time.advance(packet.samples.len() as u64);
        Ok(())
    }

    pub(crate) fn idle(&mut self, now: u64) -> io::Result<()> {
        self.silence(self.time.padding_for_idle(now))
    }

    fn silence(&mut self, mut samples: u64) -> io::Result<()> {
        static ZERO: [i16; 1600] = [0; 1600];
        while samples != 0 {
            let n = samples.min(ZERO.len() as u64);
            self.output.write(&ZERO[..n as usize])?;
            self.time.advance(n);
            samples -= n;
        }
        Ok(())
    }
}

pub(crate) struct Output {
    pub(crate) path: PathBuf,
    pub(crate) file: File,
}

impl Request {
    pub(crate) fn open(&self, mic: bool) -> io::Result<(Output, Option<Output>)> {
        let folder = self
            .folder
            .as_deref()
            .ok_or_else(|| io::Error::other("Không tìm thấy thư mục Documents."))?;
        open(folder, &self.stem, mic).map_err(|error| {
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

pub(crate) fn open(folder: &Path, stem: &str, mic: bool) -> io::Result<(Output, Option<Output>)> {
    fs::create_dir_all(folder)?;
    for n in 1_u32.. {
        let base = if n == 1 {
            stem.to_owned()
        } else {
            format!("{stem}-{n}")
        };
        let speaker_path = folder.join(format!("{base}.m4a"));
        let mic_path = folder.join(format!("{base}-mic.m4a"));
        // Do not pair with a transcript or orphan microphone file from another run.
        if folder.join(format!("{base}.txt")).try_exists()?
            || folder.join(format!("{base}.srt")).try_exists()?
            || mic_path.try_exists()?
        {
            continue;
        }
        let speaker = match File::create_new(&speaker_path) {
            Ok(file) => Output {
                path: speaker_path,
                file,
            },
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        };
        if !mic {
            return Ok((speaker, None));
        }
        match File::create_new(&mic_path) {
            Ok(file) => {
                return Ok((
                    speaker,
                    Some(Output {
                        path: mic_path,
                        file,
                    }),
                ))
            }
            Err(e) => {
                let Output { path, file } = speaker;
                drop(file);
                fs::remove_file(path)?;
                if e.kind() != io::ErrorKind::AlreadyExists {
                    return Err(e);
                }
            }
        }
    }
    unreachable!("recording name space exhausted")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unchecked_session_leaves_even_a_missing_recording_folder_untouched() -> io::Result<()> {
        let folder = unique_folder("disabled")?;
        let request = Request {
            folder: Some(folder.clone()),
            stem: "live".into(),
        };
        let start =
            |request: Request, _: Inbox, mic: Option<Inbox>| request.open(mic.is_some()).map(drop);
        let (mut speaker, mut mic) = arm(None, true, start)?;
        speaker.packet(500, &[1, 2, 3]);
        mic.packet(500, &[4, 5, 6]);
        assert!(!folder.try_exists()?);
        let result = arm(Some(request), true, start).map(|_| {
            assert!(folder.join("live.m4a").is_file());
            assert!(folder.join("live-mic.m4a").is_file());
        });
        result.and(fs::remove_dir_all(folder))
    }

    fn unique_folder(label: &str) -> io::Result<PathBuf> {
        let time = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(io::Error::other)?;
        Ok(std::env::temp_dir().join(format!(
            "meeting-recording-{label}-{}-{}",
            std::process::id(),
            time.as_nanos()
        )))
    }

    #[test]
    fn markers_keep_their_positions_after_silence_over_an_hour() -> io::Result<()> {
        struct Markers(u64, Vec<u64>);
        impl Pcm for Markers {
            fn write(&mut self, input: &[i16]) -> io::Result<()> {
                if input.first() == Some(&1) {
                    self.1.push(self.0);
                }
                self.0 += input.len() as u64;
                Ok(())
            }
        }
        let start = 9_000_000;
        let mut aligned = Aligned::new(start, Markers(0, Vec::new()));
        for seconds in [1, 100, 3601] {
            let time = start + seconds * 10_000_000;
            aligned.idle(time)?;
            aligned.packet(Packet {
                time,
                samples: vec![1],
            })?;
        }
        assert_eq!(aligned.output.1, [16_000, 1_600_000, 57_616_000]);
        Ok(())
    }

    #[test]
    fn queue_overload_preserves_prefix_and_does_not_error_on_capture() {
        let (mut input, rx) = Input::queue();
        for n in 0..=QUEUE {
            input.packet(n as u64, &[1]);
        }
        assert!(rx.overflow.load(Ordering::Acquire));
        assert_eq!(
            rx.receiver.iter().map(|p| p.time).collect::<Vec<_>>(),
            (0..QUEUE as u64).collect::<Vec<_>>()
        );
    }

    #[test]
    fn folder_failure_disconnects_only_the_writer_queue() -> io::Result<()> {
        let path = unique_folder("blocked")?;
        fs::write(&path, "not a folder")?;
        let (mut input, rx) = Input::queue();
        let request = Request {
            folder: Some(path.clone()),
            stem: "live".into(),
        };
        let result = request.open(false);
        drop(rx.receiver);
        input.packet(1, &[8]);
        input.packet(2, &[9]);
        assert!(!rx.overflow.load(Ordering::Acquire));
        let error = result
            .err()
            .ok_or_else(|| io::Error::other("unexpected recording file"))?;
        let message = error.to_string();
        assert!(message.starts_with("Không tạo được bản ghi âm trong thư mục"));
        assert!(message.contains(&*path.to_string_lossy()));
        assert_eq!(fs::read(&path)?, b"not a folder");
        fs::remove_file(path)
    }

    #[test]
    fn files_are_paired_without_overwriting_audio_or_transcript() -> io::Result<()> {
        let folder = unique_folder("names")?;
        fs::create_dir(&folder)?;
        let result = (|| -> io::Result<()> {
            fs::write(folder.join("live.txt"), "old text")?;
            fs::write(folder.join("live-2.m4a"), "old audio")?;
            fs::write(folder.join("live-3-mic.m4a"), "old mic")?;
            let (speaker, mic) = open(&folder, "live", true)?;
            assert_eq!(speaker.path, folder.join("live-4.m4a"));
            assert_eq!(mic.map(|m| m.path), Some(folder.join("live-4-mic.m4a")));
            assert_eq!(fs::read(folder.join("live-2.m4a"))?, b"old audio");
            Ok(())
        })();
        let cleanup = fs::remove_dir_all(folder);
        result.and(cleanup)
    }
}
