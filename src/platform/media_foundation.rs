use std::{io, os::windows::ffi::OsStrExt, path::Path, ptr, slice};
use windows::{
    core::PCWSTR,
    Win32::{
        Media::MediaFoundation::*,
        System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED},
    },
};

use super::Pcm;

const AUDIO: u32 = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;

struct Com;
impl Drop for Com {
    fn drop(&mut self) {
        // SAFETY: this guard exists only after successful initialization on this thread.
        unsafe { CoUninitialize() };
    }
}
struct MediaFoundation;
impl Drop for MediaFoundation {
    fn drop(&mut self) {
        // SAFETY: startup succeeded and the reader and all samples have been released.
        let _ = unsafe { MFShutdown() };
    }
}

pub(super) fn decode(input: &Path, consume: &mut dyn FnMut(&[f32])) -> io::Result<()> {
    let extension = input
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default();
    let wav = extension.eq_ignore_ascii_case("wav");
    if !wav && !extension.eq_ignore_ascii_case("mp4") {
        return Err(unsupported("expected PCM WAV or MP4 with AAC audio"));
    }
    let path = std::path::absolute(input)?;
    let path: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    decode_local(&path, wav, consume)
}

fn decode_local(path: &[u16], wav: bool, consume: &mut dyn FnMut(&[f32])) -> io::Result<()> {
    let mf = |error: windows::core::Error| io::Error::other(format!("Media Foundation: {error}"));
    // SAFETY: CLI owns this thread; the guard balances even the S_FALSE success case.
    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok() }.map_err(mf)?;
    let _com = Com;
    // SAFETY: outside loader callbacks, with matching shutdown after COM objects drop.
    unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL) }.map_err(mf)?;
    let _runtime = MediaFoundation;
    // SAFETY: path is an absolute filesystem path checked by the CLI, NUL-terminated
    // and live for the call. No callback attributes means a synchronous reader.
    let reader =
        unsafe { MFCreateSourceReaderFromURL(PCWSTR(path.as_ptr()), None::<&IMFAttributes>) }
            .map_err(mf)?;
    // SAFETY: all-streams and first-audio indexes are documented reader selectors.
    let native = unsafe {
        reader
            .SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)
            .and_then(|()| reader.SetStreamSelection(AUDIO, true))
            .and_then(|()| reader.GetNativeMediaType(AUDIO, 0))
    }
    .map_err(|error| unsupported(format!("no usable audio track: {error}")))?;
    // SAFETY: native is a live audio media type and the key is static.
    let subtype = unsafe { native.GetGUID(&MF_MT_SUBTYPE) }.map_err(mf)?;
    if (wav && subtype != MFAudioFormat_PCM) || (!wav && subtype != MFAudioFormat_AAC) {
        return Err(unsupported(
            "unsupported audio codec; expected PCM in WAV or AAC in MP4",
        ));
    }
    if !wav {
        // SAFETY: valid synchronous reader and fresh media type; all keys/values are static.
        unsafe {
            MFCreateMediaType().and_then(|pcm| {
                pcm.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
                pcm.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
                reader.SetCurrentMediaType(AUDIO, None, &pcm)
            })
        }
        .map_err(mf)?;
    }
    // SAFETY: first audio was selected above; attributes are queried on a live type.
    let (rate, channels, bits, alignment) = unsafe {
        reader.GetCurrentMediaType(AUDIO).and_then(|format| {
            Ok((
                format.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND)?,
                format.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS)?,
                format.GetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE)?,
                format.GetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT)?,
            ))
        })
    }
    .map_err(mf)?;
    if !matches!(bits, 8 | 16 | 24 | 32)
        || !(1..=32).contains(&channels)
        || alignment != channels * (bits / 8)
    {
        return Err(unsupported("invalid or unsupported decoded PCM format"));
    }
    let mut pcm = Pcm::new(rate, consume)?;
    let width = (bits / 8) as usize;
    let scale = (1_u64 << (bits - 1)) as f32 * channels as f32;
    let mut frames = 0_u64;
    loop {
        let (mut flags, mut timestamp, mut sample) = (0, 0, None);
        // SAFETY: synchronous reader and writable out parameters with the required types.
        unsafe {
            reader.ReadSample(
                AUDIO,
                0,
                None,
                Some(&mut flags),
                Some(&mut timestamp),
                Some(&mut sample),
            )
        }
        .map_err(mf)?;
        if flags & (MF_SOURCE_READERF_ERROR.0 | MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0) as u32
            != 0
        {
            return Err(unsupported(
                "audio decoding failed or the PCM format changed mid-file",
            ));
        }
        if let Some(sample) = sample {
            // SAFETY: this is an owned sample from the synchronous reader.
            let buffer = unsafe { sample.ConvertToContiguousBuffer() }.map_err(mf)?;
            let mut data = ptr::null_mut();
            let mut len = 0;
            // SAFETY: writable out parameters; on success the buffer stays locked through the copy-free read.
            unsafe { buffer.Lock(&mut data, None, Some(&mut len)) }.map_err(mf)?;
            let lock = BufferLock(&buffer);
            if len % alignment != 0
                || len as u64 > isize::MAX as u64
                || (data.is_null() && len != 0)
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid decoded PCM buffer",
                ));
            }
            let at =
                ((timestamp.max(0) as u128 * u128::from(rate) + 5_000_000) / 10_000_000) as u64;
            // Allow one frame of rounding jitter in the media clock. Preserve larger gaps for subtitle alignment.
            if at > frames.saturating_add(1) {
                if at - frames > u64::from(rate) * 60 {
                    return Err(unsupported(
                        "audio timeline has a gap greater than 60 seconds",
                    ));
                }
                for _ in frames..at {
                    pcm.frame(0.0);
                }
                frames = at;
            }
            if len != 0 {
                // SAFETY: the lock supplies len initialized contiguous bytes and remains held throughout iteration.
                let bytes = unsafe { slice::from_raw_parts(data, len as usize) };
                let skip = frames.saturating_sub(at);
                let skip = if skip <= 1 {
                    0
                } else {
                    skip.min(u64::from(len / alignment)) as usize
                };
                for frame in bytes.chunks_exact(alignment as usize).skip(skip) {
                    let sum: f32 = frame
                        .chunks_exact(width)
                        .map(|value| sample_value(value) as f32)
                        .sum();
                    pcm.frame(sum / scale);
                    frames += 1;
                }
            }
            drop(lock);
        }
        if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
            break;
        }
    }
    pcm.flush();
    Ok(())
}

struct BufferLock<'a>(&'a IMFMediaBuffer);
impl Drop for BufferLock<'_> {
    fn drop(&mut self) {
        // SAFETY: the guard is constructed only for one successful lock on this live buffer.
        let _ = unsafe { self.0.Unlock() };
    }
}

fn sample_value(bytes: &[u8]) -> i32 {
    match *bytes {
        [a] => i32::from(a) - 128,
        [a, b] => i32::from(i16::from_le_bytes([a, b])),
        [a, b, c] => i32::from_le_bytes([0, a, b, c]) >> 8,
        [a, b, c, d] => i32::from_le_bytes([a, b, c, d]),
        _ => unreachable!("PCM width validated during negotiation"),
    }
}

fn unsupported(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, message.into())
}
