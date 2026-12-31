//! Speaker loopback and microphone streams on the shared QPC timeline.
use std::{
    io, ptr,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};

use windows::{
    core::{HRESULT, PCWSTR},
    Win32::{
        Foundation::{CloseHandle, ERROR_NOT_FOUND, HANDLE, WAIT_FAILED, WAIT_TIMEOUT},
        Media::Audio::*,
        System::{
            Com::CLSCTX_ALL,
            Threading::{CreateEventW, WaitForSingleObject},
        },
    },
};

use super::{
    notify::{self, Shared},
    Apartment, RATE,
};

/// Shared-mode buffer: event-driven loopback needs an explicit duration on some builds.
const BUFFER: i64 = 1_000_000;
const WAIT: Duration = Duration::from_millis(50);
/// 100 ns per sample at RATE.
const SAMPLE_TICKS: u64 = 10_000_000 / RATE as u64;

struct Event(HANDLE);

impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY: This wrapper owns the successfully created event handle.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

pub(in crate::platform) enum Source<'a> {
    Speaker(&'a str),
    Mic(&'a str),
}

pub(in crate::platform) enum CaptureEvent<'a> {
    Started(Option<String>),
    Tick,
    Packet {
        time: u64,
        samples: &'a [i16],
        lost: bool,
        timestamp_error: bool,
    },
}

/// Callbacks return false to close this stream without stopping the live session.
pub(in crate::platform) fn capture(
    source: Source<'_>,
    stop: &AtomicBool,
    mut event: impl FnMut(CaptureEvent<'_>) -> io::Result<bool>,
) -> io::Result<()> {
    let _apartment = Apartment::enter()?;
    let enumerator = super::enumerator().map_err(io::Error::other)?;
    let (id, flow, roles) = match source {
        Source::Speaker(id) => {
            let roles = [eConsole, eCommunications]
                .into_iter()
                .zip([notify::CONSOLE, notify::COMMUNICATIONS])
                .filter(|(role, _)| default_id(&enumerator, *role).is_some_and(|d| d == id))
                .fold(0, |roles, (_, bit)| roles | bit);
            (id, eRender, roles)
        }
        Source::Mic(id) => (id, eCapture, 0),
    };
    let wide = super::wide(id)?;
    // SAFETY: The enumerator is live on this COM thread; the identifier is a valid string.
    let endpoint = unsafe { enumerator.GetDevice(&wide) }.map_err(|error| {
        if error.code() == HRESULT::from_win32(ERROR_NOT_FOUND.0) {
            io::Error::new(io::ErrorKind::NotFound, "audio device not found")
        } else {
            io::Error::other(error)
        }
    })?;
    let shared = Arc::new(Shared {
        state: Default::default(),
        id: id.to_owned(),
        roles,
        flow,
    });
    let _notify = notify::Registered::new(&enumerator, shared.clone()).map_err(io::Error::other)?;
    let ready = Event(
        // SAFETY: Creates an unnamed auto-reset event with default security attributes.
        unsafe { CreateEventW(None, false, false, PCWSTR::null()) }.map_err(io::Error::other)?,
    );
    // SAFETY: The live endpoint supports querying its audio client.
    let client: IAudioClient =
        unsafe { endpoint.Activate(CLSCTX_ALL, None) }.map_err(stream_error)?;
    let format = WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM as u16,
        nChannels: 1,
        nSamplesPerSec: RATE,
        nAvgBytesPerSec: RATE * 2,
        nBlockAlign: 2,
        wBitsPerSample: 16,
        cbSize: 0,
    };
    let speaker = flow == eRender;
    let flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK
        | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
        | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY
        | if speaker {
            AUDCLNT_STREAMFLAGS_LOOPBACK
        } else {
            0
        };
    // SAFETY: This is a fresh client; the PCM format is valid and shared mode needs no period.
    unsafe { client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, BUFFER, 0, &format, None) }
        .map_err(stream_error)?;
    // SAFETY: The client was initialized for event callbacks; `ready` outlives it.
    unsafe { client.SetEventHandle(ready.0) }.map_err(stream_error)?;
    // SAFETY: The initialized client is configured as a capture stream.
    let stream: IAudioCaptureClient = unsafe { client.GetService() }.map_err(stream_error)?;
    if stop.load(Ordering::Relaxed) {
        return Ok(());
    }
    // SAFETY: Client, event and capture service are initialized and alive.
    unsafe { client.Start() }.map_err(stream_error)?;
    let name = if speaker {
        None
    } else {
        Some(super::devices::friendly_name(&endpoint).unwrap_or_else(|| id.to_owned()))
    };
    let outcome = event(CaptureEvent::Started(name)).and_then(|run_stream| {
        if run_stream {
            run(&stream, ready.0, stop, &shared, &mut event)
        } else {
            Ok(())
        }
    });
    // SAFETY: Start succeeded and no capture buffer remains checked out.
    let stopped = unsafe { client.Stop() }.map_err(stream_error);
    outcome.and(stopped)
}

fn default_id(enumerator: &IMMDeviceEnumerator, role: ERole) -> Option<String> {
    // SAFETY: The enumerator is live on this COM thread.
    let endpoint = unsafe { enumerator.GetDefaultAudioEndpoint(eRender, role) }.ok()?;
    super::device_id(&endpoint).ok()
}

fn run(
    stream: &IAudioCaptureClient,
    ready: HANDLE,
    stop: &AtomicBool,
    shared: &Shared,
    event: &mut impl FnMut(CaptureEvent<'_>) -> io::Result<bool>,
) -> io::Result<()> {
    let mut samples = Vec::new();
    let mut previous = (0, false);
    loop {
        if stop.load(Ordering::Relaxed) || !event(CaptureEvent::Tick)? {
            return Ok(());
        }
        shared.lost()?;
        // SAFETY: The wait uses the single valid event handle owned for the whole call.
        let state = unsafe { WaitForSingleObject(ready, WAIT.as_millis() as u32) };
        if state == WAIT_FAILED {
            return Err(io::Error::last_os_error());
        }
        // Also poll on timeout so an endpoint that stops signaling cannot hide invalidation.
        if state.0 == 0 || state == WAIT_TIMEOUT {
            drain(stream, &mut samples, &mut previous, event)?;
        }
    }
}

/// Delivers every pending packet, then leaves the timeline at the end of the last one.
fn drain(
    stream: &IAudioCaptureClient,
    samples: &mut Vec<i16>,
    previous: &mut (u64, bool),
    event: &mut impl FnMut(CaptureEvent<'_>) -> io::Result<bool>,
) -> io::Result<()> {
    loop {
        // SAFETY: This is the single capture consumer and no packet is checked out.
        if unsafe { stream.GetNextPacketSize() }.map_err(stream_error)? == 0 {
            return Ok(());
        }
        let (mut data, mut frames, mut flags, mut qpc) = (ptr::null_mut::<u8>(), 0, 0, 0);
        // SAFETY: All provided out pointers are writable; ReleaseBuffer follows successful reads.
        unsafe { stream.GetBuffer(&mut data, &mut frames, &mut flags, None, Some(&mut qpc)) }
            .map_err(stream_error)?;
        if frames == 0 {
            return Ok(());
        }
        let has = |flag: _AUDCLNT_BUFFERFLAGS| flags & flag.0 as u32 != 0;
        samples.clear();
        if has(AUDCLNT_BUFFERFLAGS_SILENT) {
            samples.resize(frames as usize, 0);
        } else if !data.is_null() {
            // SAFETY: A non-silent packet supplies frames of initialized mono 16-bit PCM
            // until ReleaseBuffer; the stream converts to that format.
            let bytes = unsafe { std::slice::from_raw_parts(data, frames as usize * 2) };
            samples.extend(
                bytes
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .copied()
                    .map(i16::from_le_bytes),
            );
        }
        // SAFETY: GetBuffer above acquired exactly these frames on the same thread.
        unsafe { stream.ReleaseBuffer(frames) }.map_err(stream_error)?;
        if samples.is_empty() {
            return Err(io::Error::other(
                "Thiết bị trả về gói âm thanh không có dữ liệu.",
            ));
        }
        let duration = frames as u64 * SAMPLE_TICKS;
        // Trust a valid device QPC rather than chaining nominal frame durations:
        // a faster device clock would otherwise move that source progressively late.
        let timestamp_error = has(AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR);
        let start = if timestamp_error {
            super::now()?.saturating_sub(duration).max(previous.0)
        } else {
            qpc
        };
        let audible =
            !has(AUDCLNT_BUFFERFLAGS_SILENT) && samples.iter().any(|s| s.unsigned_abs() > 1);
        let lost = crate::core::live_time::confirmed_gap(
            start.saturating_sub(previous.0),
            previous.1,
            audible,
            has(AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY) && !timestamp_error,
        );
        *previous = (start + duration, audible);
        if !event(CaptureEvent::Packet {
            time: start,
            samples,
            lost,
            timestamp_error,
        })? {
            return Ok(());
        }
    }
}

fn stream_error(error: windows::core::Error) -> io::Error {
    let kind = match error.code() {
        AUDCLNT_E_DEVICE_INVALIDATED
        | AUDCLNT_E_RESOURCES_INVALIDATED
        | AUDCLNT_E_SERVICE_NOT_RUNNING => io::ErrorKind::NotConnected,
        _ => io::ErrorKind::Other,
    };
    io::Error::new(kind, error)
}
