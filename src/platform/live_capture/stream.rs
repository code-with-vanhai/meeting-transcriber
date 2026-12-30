//! Speaker loopback and microphone streams on the shared QPC timeline.
use std::{
    collections::HashSet,
    io, ptr,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

use windows::{
    core::{Interface, HRESULT, PCWSTR},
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
    sessions, Apartment, RATE,
};

/// Shared-mode buffer: event-driven loopback needs an explicit duration on some builds.
const BUFFER: i64 = 1_000_000;
const WAIT: Duration = Duration::from_millis(50);
const SCAN: Duration = Duration::from_millis(250);
const REFRESH: Duration = Duration::from_secs(2);
/// Session peak that counts as audible (-46 dBFS).
const AUDIBLE: f32 = 0.005;
/// 100 ns per sample at RATE.
const SAMPLE_TICKS: u64 = 10_000_000 / RATE as u64;

struct Event(HANDLE);

impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY: This wrapper owns the successfully created event handle.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

pub(super) fn capture(
    id: Option<&str>,
    stop: &AtomicBool,
    mut on_packet: impl FnMut(u64, &[i16], bool) -> io::Result<()>,
    mut on_notice: impl FnMut(bool),
) -> io::Result<()> {
    let _apartment = Apartment::enter()?;
    let enumerator = super::enumerator().map_err(io::Error::other)?;
    let (endpoint, id, flow, roles) = match id {
        Some(id) => {
            let wide = super::wide(id)?;
            // SAFETY: The enumerator is live on this COM thread; the identifier is a valid string.
            let endpoint = unsafe { enumerator.GetDevice(&wide) }.map_err(|error| {
                if error.code() == HRESULT::from_win32(ERROR_NOT_FOUND.0) {
                    io::Error::new(io::ErrorKind::NotFound, "output device not found")
                } else {
                    io::Error::other(error)
                }
            })?;
            let roles = [eConsole, eCommunications]
                .into_iter()
                .zip([notify::CONSOLE, notify::COMMUNICATIONS])
                .filter(|(role, _)| default_id(&enumerator, *role).is_some_and(|d| d == id))
                .fold(0, |roles, (_, bit)| roles | bit);
            (endpoint, id.to_owned(), eRender, roles)
        }
        None => {
            // SAFETY: The enumerator is live on this COM thread.
            let endpoint = unsafe { enumerator.GetDefaultAudioEndpoint(eCapture, eConsole) }
                .map_err(|error| io::Error::new(io::ErrorKind::NotConnected, error))?;
            let id = super::device_id(&endpoint).map_err(io::Error::other)?;
            (endpoint, id, eCapture, notify::CONSOLE)
        }
    };
    let shared = Arc::new(Shared {
        state: Default::default(),
        id,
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
    let monitor = if speaker {
        // SAFETY: The live endpoint supports activating an audio session manager.
        unsafe { endpoint.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) }.ok()
    } else {
        None
    };
    let outcome = run(
        &stream,
        ready.0,
        stop,
        &shared,
        monitor.as_ref(),
        &mut on_packet,
        &mut on_notice,
    );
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
    monitor: Option<&IAudioSessionManager2>,
    on_packet: &mut impl FnMut(u64, &[i16], bool) -> io::Result<()>,
    on_notice: &mut impl FnMut(bool),
) -> io::Result<()> {
    let mut samples = Vec::new();
    let mut end = 0;
    let (mut teams, mut other) = (HashSet::new(), false);
    let (mut scanned, mut refreshed) = (Instant::now() - SCAN, Instant::now() - REFRESH);
    loop {
        shared.lost()?;
        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        // SAFETY: The wait uses the single valid event handle owned for the whole call.
        let state = unsafe { WaitForSingleObject(ready, WAIT.as_millis() as u32) };
        if state == WAIT_FAILED {
            return Err(io::Error::last_os_error());
        }
        // Also poll on timeout so an endpoint that stops signaling cannot hide invalidation.
        if state.0 == 0 || state == WAIT_TIMEOUT {
            drain(stream, &mut samples, &mut end, on_packet)?;
        }
        let Some(monitor) = monitor else { continue };
        if scanned.elapsed() < SCAN {
            continue;
        }
        scanned = Instant::now();
        if refreshed.elapsed() >= REFRESH {
            refreshed = Instant::now();
            if let Ok(current) = sessions::teams_pids() {
                teams = current;
            }
        }
        let audible = other_audible(monitor, &teams);
        if audible != other {
            other = audible;
            on_notice(audible);
        }
    }
}

/// Delivers every pending packet, then leaves the timeline at the end of the last one.
fn drain(
    stream: &IAudioCaptureClient,
    samples: &mut Vec<i16>,
    end: &mut u64,
    on_packet: &mut impl FnMut(u64, &[i16], bool) -> io::Result<()>,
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
        } else {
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
        let duration = frames as u64 * SAMPLE_TICKS;
        // An uncertain timestamp is placed by the clock at the packet's end; a discontinuity
        // never moves the timeline backwards.
        let start = if has(AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR) {
            super::now()?.saturating_sub(duration)
        } else {
            qpc
        }
        .max(*end);
        *end = start + duration;
        on_packet(start, samples, has(AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY))?;
    }
}

/// Whether an application other than Teams is currently rendering on the endpoint.
fn other_audible(monitor: &IAudioSessionManager2, teams: &HashSet<u32>) -> bool {
    // SAFETY: The manager is live on this COM thread.
    let Ok(sessions) = (unsafe { monitor.GetSessionEnumerator() }) else {
        return false;
    };
    // SAFETY: The enumerator is live on this COM thread.
    let Ok(count) = (unsafe { sessions.GetCount() }) else {
        return false;
    };
    (0..count).any(|index| {
        // SAFETY: The index is within the live enumerator's reported count.
        let Ok(control) = unsafe { sessions.GetSession(index) }
            .and_then(|session| session.cast::<IAudioSessionControl2>())
        else {
            return false;
        };
        sessions::active(&control)
            && sessions::pid(&control).is_some_and(|pid| !teams.contains(&pid))
            && sessions::peak(&control).is_some_and(|peak| peak > AUDIBLE)
    })
}

fn stream_error(error: windows::core::Error) -> io::Error {
    let kind = match error.code() {
        AUDCLNT_E_DEVICE_INVALIDATED | AUDCLNT_E_RESOURCES_INVALIDATED => {
            io::ErrorKind::NotConnected
        }
        _ => io::ErrorKind::Other,
    };
    io::Error::new(kind, error)
}
