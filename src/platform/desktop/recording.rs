//! Dedicated Windows AAC writer, fed by nonblocking capture queues.
use std::{
    fs, io,
    mem::ManuallyDrop,
    path::PathBuf,
    ptr, slice,
    sync::{
        atomic::Ordering,
        mpsc::{SyncSender, TryRecvError},
    },
    thread,
    time::Duration,
};

use windows::{
    core::{Result as WinResult, GUID},
    Win32::{
        Media::MediaFoundation::*,
        System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER},
    },
};

use super::{super::live_capture, worker::Event};
use crate::core::recording::{
    mp4::Mp4, Aligned, Inbox, Output, Pcm, Request, BYTES_PER_SECOND, FRAME, RATE,
};

// wmcodecdsp.h; the Windows bindings don't expose this coclass.
const AAC_ENCODER: GUID = GUID::from_u128(0x93af0c51_2275_45d2_a35b_f2ba21caed00);
const PCM_BLOCK: usize = FRAME as usize;

pub(super) enum Update {
    Started {
        speaker: Option<PathBuf>,
    },
    Ended {
        path: Option<PathBuf>,
        warning: Option<String>,
    },
    Unavailable(String),
}

pub(super) fn run(
    request: Request,
    origin: u64,
    speaker: Inbox,
    mic: Option<Inbox>,
    tx: &SyncSender<Event>,
) {
    let report = |update| {
        let _ = tx.send(Event::Recording(update));
    };
    if let Err(error) = write_session(request, origin, speaker, mic, &report) {
        report(Update::Unavailable(error.to_string()));
    }
}

fn write_session(
    request: Request,
    origin: u64,
    speaker: Inbox,
    mic: Option<Inbox>,
    report: &impl Fn(Update),
) -> io::Result<()> {
    let _com = live_capture::Apartment::enter()?;
    // SAFETY: this is the dedicated writer thread, outside a loader callback.
    unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL) }.map_err(mf)?;
    let _runtime = Runtime;
    let speaker_encoder = Encoder::new().map_err(mf)?;
    let mic_encoder = mic
        .as_ref()
        .map(|_| Encoder::new())
        .transpose()
        .map_err(mf)?;
    let (out, mic_out) = request.open(mic.is_some())?;
    let mut speaker = Track::start(out, speaker_encoder, speaker, origin, true, report);
    let mut mic = match mic_out.zip(mic_encoder).zip(mic) {
        Some(((out, encoder), inbox)) => Track::start(out, encoder, inbox, origin, false, report),
        None => None,
    };
    while speaker.is_some() || mic.is_some() {
        let mut busy = false;
        for slot in [&mut speaker, &mut mic] {
            if let Some(track) = slot.as_mut() {
                match track.poll() {
                    Ok(Some(active)) => busy |= active,
                    stopped => {
                        if let Some(track) = slot.take() {
                            track.finish(stopped.err(), report);
                        }
                    }
                }
            }
        }
        if !busy && (speaker.is_some() || mic.is_some()) {
            thread::sleep(Duration::from_millis(20));
        }
    }
    Ok(())
}

struct Track {
    path: PathBuf,
    inbox: Inbox,
    aligned: Aligned<EncodedFile>,
}

impl Track {
    fn start(
        out: Output,
        encoder: Encoder,
        inbox: Inbox,
        origin: u64,
        speaker: bool,
        report: &impl Fn(Update),
    ) -> Option<Self> {
        let Output { path, file } = out;
        match Mp4::new(file) {
            Ok(mp4) => {
                report(Update::Started {
                    speaker: speaker.then(|| path.clone()),
                });
                Some(Self {
                    path,
                    inbox,
                    aligned: Aligned::new(origin, EncodedFile { mp4, encoder }),
                })
            }
            Err(error) => {
                let _ = fs::remove_file(&path);
                report(Update::Unavailable(format!("{}: {error}", path.display())));
                None
            }
        }
    }

    fn poll(&mut self) -> io::Result<Option<bool>> {
        // Read the clock before checking for an empty queue. The timeline's
        // guard leaves in-flight capture packets room before committing silence.
        let now = live_capture::now()?;
        for _ in 0..16 {
            match self.inbox.receiver.try_recv() {
                Ok(packet) => self.aligned.packet(packet)?,
                Err(TryRecvError::Empty) => {
                    self.aligned.idle(now)?;
                    return Ok(Some(false));
                }
                Err(TryRecvError::Disconnected) => return Ok(None),
            }
        }
        Ok(Some(true))
    }

    fn finish(self, error: Option<io::Error>, report: &impl Fn(Update)) {
        let Self {
            path,
            aligned,
            inbox,
        } = self;
        let overflow = inbox.overflow.load(Ordering::Acquire);
        drop(inbox);
        let EncodedFile {
            mut mp4,
            mut encoder,
        } = aligned.output;
        let encode = if error.is_none() {
            encoder.finish(&mut mp4)
        } else {
            Ok(())
        };
        let finalize = mp4.finish();
        let has_audio = mp4.has_audio();
        drop(mp4);
        let error = error
            .or_else(|| encode.err())
            .or_else(|| finalize.err())
            .or_else(|| {
                overflow
                    .then(|| io::Error::other("Bộ đệm lưu bản ghi đã đầy; chỉ giữ phần trước đó."))
            });
        if !has_audio {
            let _ = fs::remove_file(&path);
        }
        report(Update::Ended {
            warning: error
                .map(|e| format!("{}: {e}", path.display()))
                .or_else(|| (!has_audio).then(|| "Không có âm thanh để lưu.".into())),
            path: has_audio.then_some(path),
        });
    }
}

struct Runtime;
impl Drop for Runtime {
    fn drop(&mut self) {
        // SAFETY: startup succeeded on this thread, and the transforms dropped.
        let _ = unsafe { MFShutdown() };
    }
}

fn mf(error: windows::core::Error) -> io::Error {
    io::Error::other(format!("Bộ mã hóa AAC của Windows: {error}"))
}

struct EncodedFile {
    mp4: Mp4,
    encoder: Encoder,
}

impl Pcm for EncodedFile {
    fn write(&mut self, input: &[i16]) -> io::Result<()> {
        self.encoder.write(input, &mut self.mp4)
    }
}

struct Encoder {
    transform: IMFTransform,
    out_buffer: Option<IMFSample>,
    pcm: Vec<i16>,
    prev: i32,
    sent: i64,
}

impl Encoder {
    fn new() -> WinResult<Self> {
        // SAFETY: the thread owns COM/MF initialization and all transform objects.
        unsafe {
            let transform: IMFTransform =
                CoCreateInstance(&AAC_ENCODER, None, CLSCTX_INPROC_SERVER)?;
            let input = media_type(&MFAudioFormat_PCM)?;
            input.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 2)?;
            input.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, RATE * 2)?;
            transform.SetInputType(0, &input, 0)?;
            let output = media_type(&MFAudioFormat_AAC)?;
            output.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, BYTES_PER_SECOND)?;
            output.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0)?;
            output.SetUINT32(&MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION, 0x29)?;
            transform.SetOutputType(0, &output, 0)?;
            let info = transform.GetOutputStreamInfo(0)?;
            let out_buffer = if info.dwFlags
                & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0)
                    as u32
                == 0
            {
                let sample = MFCreateSample()?;
                let buffer =
                    MFCreateAlignedMemoryBuffer(info.cbSize, info.cbAlignment.saturating_sub(1))?;
                sample.AddBuffer(&buffer)?;
                Some(sample)
            } else {
                None
            };
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(Self {
                transform,
                out_buffer,
                pcm: Vec::with_capacity(PCM_BLOCK),
                prev: 0,
                sent: 0,
            })
        }
    }

    fn write(&mut self, input: &[i16], mp4: &mut Mp4) -> io::Result<()> {
        // Exact 3:1 upsampling with continuous linear interpolation; phase and
        // frame counts do not depend on packet/fragment boundaries.
        for &sample in input {
            let current = i32::from(sample);
            for value in [
                (2 * self.prev + current) / 3,
                (self.prev + 2 * current) / 3,
                current,
            ] {
                self.pcm.push(value as i16);
                if self.pcm.len() == PCM_BLOCK {
                    self.submit(mp4)?;
                }
            }
            self.prev = current;
        }
        Ok(())
    }

    fn submit(&mut self, mp4: &mut Mp4) -> io::Result<()> {
        let size = (self.pcm.len() * 2) as u32;
        let ticks = |samples: i64| samples * 10_000_000 / i64::from(RATE);
        let end = self.sent + self.pcm.len() as i64;
        // SAFETY: the newly allocated lock has `size` writable bytes. PCM i16
        // is little-endian on Windows, and the copy is disjoint.
        unsafe {
            (|| -> WinResult<()> {
                let buffer = MFCreateMemoryBuffer(size)?;
                let mut bytes = ptr::null_mut();
                buffer.Lock(&mut bytes, None, None)?;
                ptr::copy_nonoverlapping(self.pcm.as_ptr().cast::<u8>(), bytes, size as usize);
                buffer.Unlock()?;
                buffer.SetCurrentLength(size)?;
                let sample = MFCreateSample()?;
                sample.AddBuffer(&buffer)?;
                sample.SetSampleTime(ticks(self.sent))?;
                sample.SetSampleDuration(ticks(end) - ticks(self.sent))?;
                self.transform.ProcessInput(0, &sample, 0)
            })()
            .map_err(mf)?;
        }
        self.pcm.clear();
        self.sent = end;
        self.pull(mp4)
    }

    fn pull(&self, mp4: &mut Mp4) -> io::Result<()> {
        loop {
            let mut output = MFT_OUTPUT_DATA_BUFFER {
                pSample: ManuallyDrop::new(self.out_buffer.clone()),
                ..Default::default()
            };
            let mut status = 0;
            // SAFETY: one live output descriptor for stream zero. The two COM
            // fields are owned by the caller after return, even on failure.
            let result = unsafe {
                self.transform
                    .ProcessOutput(0, slice::from_mut(&mut output), &mut status)
            };
            let events = ManuallyDrop::into_inner(output.pEvents);
            let sample = ManuallyDrop::into_inner(output.pSample);
            drop(events);
            match result {
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(()),
                Err(e) => return Err(mf(e)),
                Ok(()) => {}
            }
            if output.dwStatus & MFT_OUTPUT_DATA_BUFFER_NO_SAMPLE.0 as u32
                == MFT_OUTPUT_DATA_BUFFER_NO_SAMPLE.0 as u32
            {
                continue;
            }
            let sample =
                sample.ok_or_else(|| io::Error::other("Bộ mã hóa không trả dữ liệu AAC."))?;
            // SAFETY: the buffer stays locked and live for the borrowed byte slice.
            unsafe {
                let buffer = sample.ConvertToContiguousBuffer().map_err(mf)?;
                let mut bytes = ptr::null_mut();
                let mut len = 0;
                buffer.Lock(&mut bytes, None, Some(&mut len)).map_err(mf)?;
                let result = if len == 0 {
                    Err(io::Error::other("Khung AAC trống."))
                } else {
                    mp4.frame(slice::from_raw_parts(bytes, len as usize))
                };
                let unlock = buffer
                    .Unlock()
                    .and_then(|()| buffer.SetCurrentLength(0))
                    .map_err(mf);
                result.and(unlock)?;
            }
        }
    }

    fn finish(&mut self, mp4: &mut Mp4) -> io::Result<()> {
        if !self.pcm.is_empty() {
            self.pcm.resize(PCM_BLOCK, 0);
            self.submit(mp4)?;
        }
        if self.sent != 0 {
            // SAFETY: this transform has started and will receive no more input.
            unsafe {
                self.transform
                    .ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0)
                    .map_err(mf)?;
                self.transform
                    .ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0)
                    .map_err(mf)?;
            }
            self.pull(mp4)?;
        }
        Ok(())
    }
}

unsafe fn media_type(subtype: &GUID) -> WinResult<IMFMediaType> {
    // SAFETY: callers hold MF startup; the new type and GUIDs are live.
    unsafe {
        let ty = MFCreateMediaType()?;
        ty.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        ty.SetGUID(&MF_MT_SUBTYPE, subtype)?;
        ty.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 1)?;
        ty.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
        ty.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, RATE)?;
        Ok(ty)
    }
}
