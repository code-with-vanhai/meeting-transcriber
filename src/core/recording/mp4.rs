//! AAC-LC in an ISO BMFF file. During recording, append and sync complete
//! moof+mdat pairs without rewriting the initialization segment. At orderly
//! shutdown, publish the total duration for players that do not infer it.
use std::{
    fs::File,
    io::{self, Seek, SeekFrom, Write},
};

use super::{BYTES_PER_SECOND, FRAME, RATE};

// Round up to whole AAC access units: roughly two seconds of audio per fragment.
const FRAMES: usize = (2 * RATE).div_ceil(FRAME) as usize;

pub(crate) struct Mp4 {
    file: File,
    bytes: Vec<u8>,
    sizes: Vec<u32>,
    seq: u32,
    frames: u64,
    committed: u64,
    duration_offset: u64,
}

impl Mp4 {
    pub(crate) fn new(mut file: File) -> io::Result<Self> {
        let (init, duration_offset) = header();
        file.write_all(&init)?;
        file.sync_data()?;
        Ok(Self {
            file,
            bytes: Vec::with_capacity(2 * BYTES_PER_SECOND as usize),
            sizes: Vec::with_capacity(FRAMES),
            seq: 1,
            frames: 0,
            committed: init.len() as u64,
            duration_offset,
        })
    }

    pub(crate) fn frame(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.sizes.push(bytes.len() as u32);
        self.bytes.extend_from_slice(bytes);
        if self.sizes.len() == FRAMES {
            self.flush()?;
        }
        Ok(())
    }

    pub(crate) fn has_audio(&self) -> bool {
        self.frames != 0
    }

    pub(crate) fn finish(&mut self) -> io::Result<()> {
        let flush = self.flush();
        // If flushing failed, the count still describes the previous synced
        // fragments. Try to publish that duration without masking the error.
        let duration = self.publish_duration();
        flush.and(duration)
    }

    fn duration(&self) -> u64 {
        self.frames * u64::from(FRAME)
    }

    fn publish_duration(&mut self) -> io::Result<()> {
        if !self.has_audio() {
            return Ok(());
        }
        // mvhd version 0 at 48 kHz supports >24 hours; Live is limited to 8.
        let duration = u32::try_from(self.duration()).map_err(io::Error::other)?;
        self.file.seek(SeekFrom::Start(self.duration_offset))?;
        self.file.write_all(&duration.to_be_bytes())?;
        self.file.sync_data()
    }

    fn flush(&mut self) -> io::Result<()> {
        self.flush_with(File::sync_data)
    }

    fn flush_with(&mut self, sync: impl FnOnce(&File) -> io::Result<()>) -> io::Result<()> {
        if self.sizes.is_empty() {
            return Ok(());
        }
        let moof = fragment(self.seq, self.duration(), &self.sizes);
        let mdat_size = (self.bytes.len() as u32 + 8).to_be_bytes();
        let result = (|| {
            self.file.write_all(&moof)?;
            self.file.write_all(&mdat_size)?;
            self.file.write_all(b"mdat")?;
            self.file.write_all(&self.bytes)?;
            sync(&self.file)
        })();
        if let Err(error) = result {
            // Keep the previous playable prefix when the filesystem allows it.
            let _ = self
                .file
                .set_len(self.committed)
                .and_then(|()| self.file.sync_data());
            self.sizes.clear();
            self.bytes.clear();
            return Err(error);
        }
        self.committed += moof.len() as u64 + self.bytes.len() as u64 + 8;
        self.frames += self.sizes.len() as u64;
        self.seq += 1;
        self.sizes.clear();
        self.bytes.clear();
        Ok(())
    }
}

#[derive(Default)]
struct Boxes(Vec<u8>);

impl Boxes {
    fn raw(&mut self, bytes: &[u8]) {
        self.0.extend_from_slice(bytes);
    }
    fn u16(&mut self, n: u16) {
        self.raw(&n.to_be_bytes());
    }
    fn u32(&mut self, n: u32) {
        self.raw(&n.to_be_bytes());
    }
    fn zero(&mut self, n: usize) {
        self.0.resize(self.0.len() + n, 0);
    }
    fn box_(&mut self, name: &[u8; 4], body: impl FnOnce(&mut Self)) {
        let start = self.0.len();
        self.u32(0);
        self.raw(name);
        body(self);
        let size = (self.0.len() - start) as u32;
        self.0[start..start + 4].copy_from_slice(&size.to_be_bytes());
    }
    fn full(&mut self, name: &[u8; 4], version_flags: u32, body: impl FnOnce(&mut Self)) {
        self.box_(name, |b| {
            b.u32(version_flags);
            body(b);
        });
    }
    fn matrix(&mut self) {
        for n in [0x10000, 0, 0, 0, 0x10000, 0, 0, 0, 0x40000000] {
            self.u32(n);
        }
    }
}

fn header() -> (Vec<u8>, u64) {
    let mut b = Boxes::default();
    let mut duration_offset = 0;
    b.box_(b"ftyp", |b| {
        b.raw(b"M4A ");
        b.u32(0);
        b.raw(b"M4A isomiso6mp41");
    });
    b.box_(b"moov", |b| {
        b.full(b"mvhd", 0, |b| {
            b.zero(8);
            b.u32(RATE);
            duration_offset = b.0.len() as u64;
            b.u32(0);
            b.u32(0x10000);
            b.u16(0x100);
            b.zero(10);
            b.matrix();
            b.zero(24);
            b.u32(2);
        });
        b.box_(b"trak", |b| {
            b.full(b"tkhd", 3, |b| {
                b.zero(8);
                b.u32(1);
                b.zero(16);
                b.u16(0);
                b.u16(0);
                b.u16(0x100);
                b.u16(0);
                b.matrix();
                b.zero(8);
            });
            b.box_(b"mdia", |b| {
                b.full(b"mdhd", 0, |b| {
                    b.zero(8);
                    b.u32(RATE);
                    b.u32(0);
                    b.u16(0x55c4);
                    b.u16(0);
                });
                b.full(b"hdlr", 0, |b| {
                    b.u32(0);
                    b.raw(b"soun");
                    b.zero(12);
                    b.raw(b"Sound\0");
                });
                b.box_(b"minf", |b| {
                    b.full(b"smhd", 0, |b| b.u32(0));
                    b.box_(b"dinf", |b| {
                        b.full(b"dref", 0, |b| {
                            b.u32(1);
                            b.full(b"url ", 1, |_| {});
                        });
                    });
                    b.box_(b"stbl", |b| {
                        b.full(b"stsd", 0, |b| {
                            b.u32(1);
                            b.box_(b"mp4a", |b| {
                                b.zero(6);
                                b.u16(1);
                                b.zero(8);
                                b.u16(1);
                                b.u16(16);
                                b.u32(0);
                                b.u32(RATE << 16);
                                b.full(b"esds", 0, |b| {
                                    // ES descriptor, MPEG-4 audio decoder, AAC-LC / 48 kHz / mono.
                                    b.raw(&[3, 25, 0, 1, 0, 4, 17, 0x40, 0x15, 0, 0, 0]);
                                    b.u32(8 * BYTES_PER_SECOND);
                                    b.u32(8 * BYTES_PER_SECOND);
                                    b.raw(&[5, 2, 0x11, 0x88, 6, 1, 2]);
                                });
                            });
                        });
                        for name in [b"stts", b"stsc", b"stco"] {
                            b.full(name, 0, |b| b.u32(0));
                        }
                        b.full(b"stsz", 0, |b| b.zero(8));
                    });
                });
            });
        });
        b.box_(b"mvex", |b| {
            b.full(b"trex", 0, |b| {
                for n in [1, 1, FRAME, 0, 0] {
                    b.u32(n);
                }
            });
        });
    });
    (b.0, duration_offset)
}

fn fragment(seq: u32, decode_time: u64, sizes: &[u32]) -> Vec<u8> {
    let mut b = Boxes::default();
    b.box_(b"moof", |b| {
        b.full(b"mfhd", 0, |b| b.u32(seq));
        b.box_(b"traf", |b| {
            b.full(b"tfhd", 0x020000, |b| b.u32(1)); // offset relative to moof
            b.full(b"tfdt", 0x01000000, |b| b.raw(&decode_time.to_be_bytes()));
            b.full(b"trun", 0x201, |b| {
                b.u32(sizes.len() as u32);
                // All intervening box headers are complete, plus the mdat header.
                b.u32((b.0.len() + 4 * (1 + sizes.len()) + 8) as u32);
                for size in sizes {
                    b.u32(*size);
                }
            });
        });
    });
    b.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fragment_offsets_point_to_audio_and_use_64_bit_decode_time() {
        let time = 9_u64 << 32;
        let bytes = fragment(7, time, &[100, 200]);
        let tfdt = bytes.windows(4).position(|s| s == b"tfdt");
        let trun = bytes.windows(4).position(|s| s == b"trun");
        assert!(tfdt.is_some() && trun.is_some());
        if let (Some(t), Some(r)) = (tfdt, trun) {
            assert_eq!(&bytes[t + 8..t + 16], &time.to_be_bytes());
            assert_eq!(
                &bytes[r + 12..r + 16],
                &(bytes.len() as u32 + 8).to_be_bytes()
            );
            assert_eq!(&bytes[r + 16..], &[0, 0, 0, 100, 0, 0, 0, 200]);
        }
    }

    fn with_file(test: impl FnOnce(Mp4, &std::path::Path) -> io::Result<()>) -> io::Result<()> {
        use std::fs;
        let folder = std::env::temp_dir().join(format!(
            "meeting-mp4-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(io::Error::other)?
                .as_nanos()
        ));
        let (out, _) = super::super::open(&folder, "test", false)?;
        let result = Mp4::new(out.file).and_then(|writer| test(writer, &out.path));
        result.and(fs::remove_dir_all(folder))
    }

    fn movie_duration(bytes: &[u8]) -> io::Result<u32> {
        let kind = bytes
            .windows(4)
            .position(|x| x == b"mvhd")
            .ok_or_else(|| io::Error::other("missing movie header"))?;
        Ok(u32::from_be_bytes(
            bytes[kind + 20..kind + 24]
                .try_into()
                .map_err(io::Error::other)?,
        ))
    }

    #[test]
    fn complete_fragments_store_their_duration_without_touching_the_header() -> io::Result<()> {
        with_file(|mut writer, path| {
            let init = std::fs::read(path)?;
            for fragment in 0..3 {
                for _ in 0..FRAMES {
                    writer.frame(&[10, 20, 30])?;
                }
                let data = std::fs::read(path)?;
                assert_eq!(&data[..init.len()], &init);
                let offset = fragment * FRAMES;
                let entries = &data[init.len()..];
                let tfdt = entries
                    .windows(4)
                    .rposition(|x| x == b"tfdt")
                    .ok_or_else(|| io::Error::other("missing fragment decode time"))?;
                let trun = entries
                    .windows(4)
                    .rposition(|x| x == b"trun")
                    .ok_or_else(|| io::Error::other("missing fragment frame count"))?;
                let start = u64::from_be_bytes(
                    entries[tfdt + 8..tfdt + 16]
                        .try_into()
                        .map_err(io::Error::other)?,
                );
                let count = u32::from_be_bytes(
                    entries[trun + 8..trun + 12]
                        .try_into()
                        .map_err(io::Error::other)?,
                );
                assert_eq!(start, offset as u64 * u64::from(FRAME));
                assert_eq!(count as usize, FRAMES);
                assert_eq!(
                    start + u64::from(count) * u64::from(FRAME),
                    writer.duration()
                );
            }
            let prefix = std::fs::read(path)?;
            writer.frame(&[40, 50, 60])?;
            drop(writer);
            assert_eq!(std::fs::read(path)?, prefix);
            Ok(())
        })
    }

    #[test]
    fn clean_end_publishes_duration_including_the_short_final_fragment() -> io::Result<()> {
        with_file(|mut writer, path| {
            for _ in 0..FRAMES + 3 {
                writer.frame(&[10, 20, 30])?;
            }
            writer.finish()?;
            let data = std::fs::read(path)?;
            assert_eq!(movie_duration(&data)?, (FRAMES as u32 + 3) * FRAME);
            assert!(data.ends_with(&[10, 20, 30].repeat(3)));
            Ok(())
        })
    }

    #[test]
    fn write_failure_rolls_back_fragment_and_publishes_only_saved_frames() -> io::Result<()> {
        with_file(|mut writer, path| {
            for _ in 0..FRAMES {
                writer.frame(&[10, 20, 30])?;
            }
            let prefix = std::fs::read(path)?;
            writer.frame(&[40, 50, 60])?;
            assert!(writer
                .flush_with(|_| Err(io::Error::other("injected sync failure")))
                .is_err());
            assert_eq!(std::fs::read(path)?, prefix);
            writer.finish()?;
            let data = std::fs::read(path)?;
            assert_eq!(movie_duration(&data)?, FRAMES as u32 * FRAME);
            assert_eq!(data.len(), prefix.len());
            assert!(data.ends_with(&[10, 20, 30]));
            Ok(())
        })
    }
}
