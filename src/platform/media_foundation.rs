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
    decode_controlled(input, consume, || false, None::<fn(Option<u64>)>)
}

pub(in crate::platform) fn decode_controlled(
    input: &Path,
    consume: &mut dyn FnMut(&[f32]),
    stopped: impl Fn() -> bool,
    duration: Option<impl FnOnce(Option<u64>)>,
) -> io::Result<()> {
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
    decode_local(&path, wav, consume, stopped, duration)
}

fn decode_local(
    path: &[u16],
    wav: bool,
    consume: &mut dyn FnMut(&[f32]),
    stopped: impl Fn() -> bool,
    duration: Option<impl FnOnce(Option<u64>)>,
) -> io::Result<()> {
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
    if let Some(duration) = duration {
        // SAFETY: the reader is live and the duration key has static storage.
        duration(
            unsafe {
                reader.GetPresentationAttribute(
                    MF_SOURCE_READER_MEDIASOURCE.0 as u32,
                    &MF_PD_DURATION,
                )
            }
            .ok()
            .and_then(|value| {
                // SAFETY: conversion borrows the initialized variant; clear releases its owned contents.
                unsafe {
                    use windows::Win32::System::Com::StructuredStorage::{
                        PropVariantClear, PropVariantToUInt64,
                    };
                    let mut value = value;
                    let ms = PropVariantToUInt64(&value).ok().map(|ticks| ticks / 10_000);
                    let _ = PropVariantClear(&mut value);
                    ms.filter(|&ms| ms != 0)
                }
            }),
        );
    }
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
    let mut format = PcmFormat::read(&reader)
        .map_err(|error| io::Error::new(error.kind(), format!("initial PCM type: {error}")))?;
    let mut pcm = Pcm::new(format.rate, consume)?;
    let mut frames = 0_u64;
    while !stopped() {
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
        .map_err(|error| {
            io::Error::other(format!(
                "Media Foundation ReadSample: HRESULT {}, flags {flags:#010x}: {error}",
                error.code()
            ))
        })?;
        if flags & MF_SOURCE_READERF_ERROR.0 as u32 != 0 {
            // The reader is unusable after this flag, even when ReadSample returned S_OK.
            return Err(io::Error::other(format!(
                "Media Foundation ReadSample: error flag set (flags {flags:#010x})"
            )));
        }
        if flags & MF_SOURCE_READERF_NEWSTREAM.0 as u32 != 0 {
            return Err(unsupported(format!(
                "Media Foundation ReadSample: dynamic stream topology (flags {flags:#010x})"
            )));
        }
        if flags
            & (MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0
                | MF_SOURCE_READERF_NATIVEMEDIATYPECHANGED.0) as u32
            != 0
        {
            // A notification can accompany the first sample, and need not change
            // the output layout. Query before interpreting any bytes from this call.
            let next = PcmFormat::read(&reader).map_err(|error| {
                io::Error::new(
                    error.kind(),
                    format!("Media Foundation PCM type change (flags {flags:#010x}): {error}"),
                )
            })?;
            if next.rate != format.rate {
                if frames != 0 {
                    return Err(unsupported(format!(
                        "PCM sample rate changed mid-file: {} to {} Hz (flags {flags:#010x})",
                        format.rate, next.rate
                    )));
                }
                drop(pcm);
                pcm = Pcm::new(next.rate, consume)?;
            }
            format = next;
        }
        // No application transforms were installed. Stream ticks have no sample;
        // the next nonempty sample's timestamp accounts for the gap.
        if let Some(sample) = sample {
            let PcmFormat {
                rate,
                channels,
                bits,
                alignment,
            } = format;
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
            if len != 0 {
                let at =
                    ((timestamp.max(0) as u128 * u128::from(rate) + 5_000_000) / 10_000_000) as u64;
                // Allow one frame of rounding jitter. Preserve larger gaps for subtitle alignment.
                if at > frames.saturating_add(1) {
                    if at - frames > u64::from(rate) * 60 {
                        return Err(unsupported(
                            "audio timeline has a gap greater than 60 seconds",
                        ));
                    }
                    for (index, _) in (frames..at).enumerate() {
                        if index % 1024 == 0 && stopped() {
                            return Ok(());
                        }
                        pcm.frame(0.0);
                    }
                    frames = at;
                }
                let width = (bits / 8) as usize;
                let scale = (1_u64 << (bits - 1)) as f32 * channels as f32;
                // SAFETY: the lock supplies len initialized contiguous bytes and remains held throughout iteration.
                let bytes = unsafe { slice::from_raw_parts(data, len as usize) };
                let skip = frames.saturating_sub(at);
                let skip = if skip <= 1 {
                    0
                } else {
                    skip.min(u64::from(len / alignment)) as usize
                };
                for (index, frame) in bytes
                    .chunks_exact(alignment as usize)
                    .skip(skip)
                    .enumerate()
                {
                    if index % 1024 == 0 && stopped() {
                        return Ok(());
                    }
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
    if !stopped() {
        pcm.flush();
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct PcmFormat {
    rate: u32,
    channels: u32,
    bits: u32,
    alignment: u32,
}

impl PcmFormat {
    fn read(reader: &IMFSourceReader) -> io::Result<Self> {
        let mf = |error: windows::core::Error| io::Error::other(format!("{error}"));
        // SAFETY: the reader is live, first audio is selected, and attribute keys are static.
        let (subtype, pcm) = unsafe {
            reader.GetCurrentMediaType(AUDIO).and_then(|format| {
                Ok((
                    format.GetGUID(&MF_MT_SUBTYPE)?,
                    Self {
                        rate: format.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND)?,
                        channels: format.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS)?,
                        bits: format.GetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE)?,
                        alignment: format.GetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT)?,
                    },
                ))
            })
        }
        .map_err(mf)?;
        if subtype != MFAudioFormat_PCM
            || !matches!(pcm.bits, 8 | 16 | 24 | 32)
            || !(1..=32).contains(&pcm.channels)
            || pcm.alignment != pcm.channels * (pcm.bits / 8)
        {
            return Err(unsupported(format!(
                "invalid decoded PCM: subtype {subtype:?}, {} Hz, {} channels, {} bits, alignment {}",
                pcm.rate, pcm.channels, pcm.bits, pcm.alignment
            )));
        }
        Ok(pcm)
    }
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
