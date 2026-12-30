use std::{
    io,
    mem::{size_of, ManuallyDrop},
    ptr,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use windows::{
    core::{implement, Interface, Ref, HRESULT, PCWSTR},
    Win32::{
        Foundation::{
            CloseHandle, ERROR_NO_MORE_FILES, E_ACCESSDENIED, E_INVALIDARG, HANDLE, WAIT_FAILED,
            WAIT_TIMEOUT,
        },
        Media::Audio::*,
        System::{
            Com::{
                CoInitializeEx, CoUninitialize, IAgileObject, IAgileObject_Impl,
                StructuredStorage::*, BLOB, COINIT_MULTITHREADED,
            },
            Console::{SetConsoleCtrlHandler, CTRL_BREAK_EVENT, CTRL_C_EVENT},
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
                TH32CS_SNAPPROCESS,
            },
            Performance::{QueryPerformanceCounter, QueryPerformanceFrequency},
            Threading::{
                CreateEventW, OpenProcess, WaitForMultipleObjects, WaitForSingleObject,
                PROCESS_ACCESS_RIGHTS,
            },
            Variant::VT_BLOB,
        },
    },
};

pub(super) const RATE: u32 = 44_100;
const FRAME_BYTES: usize = 4;
static INTERRUPTED: AtomicBool = AtomicBool::new(false);

struct Handle(HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: This wrapper owns the successfully opened handle and closes it once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

fn process_exists(pid: u32) -> windows::core::Result<bool> {
    visit_processes(|entry| entry.th32ProcessID == pid)
}

pub(super) fn visit_processes(
    mut stop: impl FnMut(&PROCESSENTRY32W) -> bool,
) -> windows::core::Result<bool> {
    // SAFETY: Requests a system-wide process snapshot; the PID parameter is unused.
    let snapshot = Handle(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }?);
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    // SAFETY: The snapshot is live and entry is writable with dwSize set.
    let mut step = unsafe { Process32FirstW(snapshot.0, &mut entry) };
    loop {
        match step {
            Ok(()) if stop(&entry) => return Ok(true),
            Ok(()) => {
                // SAFETY: Same live snapshot and initialized entry used for enumeration.
                step = unsafe { Process32NextW(snapshot.0, &mut entry) };
            }
            Err(error) if error.code() == ERROR_NO_MORE_FILES.to_hresult() => return Ok(false),
            Err(error) => return Err(error),
        }
    }
}

fn process_error(pid: u32, error: windows::core::Error) -> io::Error {
    match error.code() {
        E_ACCESSDENIED => io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("access denied for process PID {pid}: {error}"),
        ),
        E_INVALIDARG if matches!(process_exists(pid), Ok(false)) => io::Error::new(
            io::ErrorKind::NotFound,
            format!("process not found: PID {pid}"),
        ),
        _ => io::Error::other(error),
    }
}

#[derive(Clone, Copy)]
pub(super) struct Trace(bool);

impl Trace {
    pub(super) fn from_env() -> Self {
        Self(std::env::var_os("MEETING_TRANSCRIBER_WASAPI_TRACE").is_some_and(|value| value == "1"))
    }

    pub(super) fn stage(self, stage: &str) {
        if self.0 {
            eprintln!("wasapi_stage={stage}");
        }
    }
}

pub(super) struct Apartment;
impl Apartment {
    pub(super) fn enter() -> windows::core::Result<Self> {
        // SAFETY: The CLI owns this worker thread; Drop balances each successful initialization.
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok() }?;
        Ok(Self)
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: Created only after successful COM initialization on this thread.
        unsafe { CoUninitialize() };
    }
}

pub(super) struct Ctrl;
impl Ctrl {
    pub(super) fn install() -> io::Result<Self> {
        // SAFETY: Installs a static handler that only toggles an atomic flag.
        unsafe { SetConsoleCtrlHandler(Some(interrupt), true) }.map_err(io::Error::other)?;
        Ok(Self)
    }
}
impl Drop for Ctrl {
    fn drop(&mut self) {
        // SAFETY: Unregisters the same static callback installed for this run.
        let _ = unsafe { SetConsoleCtrlHandler(Some(interrupt), false) };
    }
}

extern "system" fn interrupt(event: u32) -> windows::core::BOOL {
    let handled = matches!(event, CTRL_C_EVENT | CTRL_BREAK_EVENT);
    if handled {
        INTERRUPTED.store(true, Ordering::Relaxed);
    }
    handled.into()
}

#[implement(IActivateAudioInterfaceCompletionHandler, IAgileObject)]
struct Activation(mpsc::SyncSender<()>, Trace);

impl IAgileObject_Impl for Activation_Impl {}

impl IActivateAudioInterfaceCompletionHandler_Impl for Activation_Impl {
    fn ActivateCompleted(
        &self,
        _: Ref<IActivateAudioInterfaceAsyncOperation>,
    ) -> windows::core::Result<()> {
        self.1.stage("ActivateCompleted");
        let _ = self.0.try_send(());
        Ok(())
    }
}

fn activate(pid: u32, trace: Trace) -> io::Result<IAudioClient> {
    trace.stage("activation_parameters");
    let mut params = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: pid,
                ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
            },
        },
    };
    // Like the Microsoft loopback sample, this VT_BLOB borrows stack storage.
    // The projection's outer Drop calls PropVariantClear, which would free that storage.
    let variant = ManuallyDrop::new(PROPVARIANT {
        Anonymous: PROPVARIANT_0 {
            Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
                vt: VT_BLOB,
                Anonymous: PROPVARIANT_0_0_0 {
                    blob: BLOB {
                        cbSize: size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
                        pBlobData: ptr::from_mut(&mut params).cast(),
                    },
                },
                ..Default::default()
            }),
        },
    });
    let (send, receive) = mpsc::sync_channel(1);
    let handler: IActivateAudioInterfaceCompletionHandler = Activation(send, trace).into();
    trace.stage("ActivateAudioInterfaceAsync");
    // SAFETY: The MTA is initialized; the virtual endpoint expects this VT_BLOB pointing to live
    // activation parameters for the call. The COM handler is agile and retained by the operation.
    let operation = unsafe {
        ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some(&*variant),
            &handler,
        )
    }
    .map_err(|error| process_error(pid, error))?;
    trace.stage("activation_wait");
    receive
        .recv_timeout(Duration::from_secs(10))
        .map_err(io::Error::other)?;
    let mut status = HRESULT(0);
    let mut client = None;
    trace.stage("GetActivateResult");
    // SAFETY: Completion has been signaled and both outputs are initialized writable storage.
    unsafe { operation.GetActivateResult(&mut status, &mut client) }
        .map_err(|error| process_error(pid, error))?;
    status.ok().map_err(|error| process_error(pid, error))?;
    trace.stage("QueryInterface_IAudioClient");
    let audio = client
        .ok_or_else(|| io::Error::other("activation returned no audio client"))?
        .cast()
        .map_err(io::Error::other)?;
    trace.stage("activation_cleanup");
    Ok(audio)
}

pub(super) struct Clock(i64);
impl Clock {
    pub(super) fn new() -> io::Result<Self> {
        let mut frequency = 0;
        // SAFETY: The output is a writable i64.
        unsafe { QueryPerformanceFrequency(&mut frequency) }.map_err(io::Error::other)?;
        Ok(Self(frequency))
    }

    pub(super) fn now(&self) -> io::Result<u64> {
        let mut counter = 0;
        // SAFETY: The output is a writable i64.
        unsafe { QueryPerformanceCounter(&mut counter) }.map_err(io::Error::other)?;
        Ok((i128::from(counter) * 10_000_000 / i128::from(self.0)) as u64)
    }
}

pub(super) struct Packet {
    pub data: Vec<u8>,
    pub frames: u32,
    pub time: Option<u64>,
}

pub(super) fn capture(
    pid: u32,
    duration: Duration,
    trace: Trace,
    diagnostic_clock: Option<&Clock>,
    mut take_buffer: impl FnMut() -> Vec<u8>,
    mut consume: impl FnMut(Packet) -> io::Result<()>,
) -> io::Result<io::Result<&'static str>> {
    trace.stage("CoInitializeEx");
    let _apartment = Apartment::enter().map_err(io::Error::other)?;
    trace.stage("OpenProcess");
    // SAFETY: Opens a non-inheritable process handle with only SYNCHRONIZE access.
    let process = Handle(
        unsafe { OpenProcess(PROCESS_ACCESS_RIGHTS(0x0010_0000), false, pid) }
            .map_err(|error| process_error(pid, error))?,
    );
    trace.stage("CreateEventW");
    // SAFETY: Creates an unnamed auto-reset event with default security attributes.
    let ready = Handle(
        unsafe { CreateEventW(None, false, false, PCWSTR::null()) }.map_err(io::Error::other)?,
    );
    let client = activate(pid, trace).map_err(|e| {
        io::Error::new(
            e.kind(),
            format!("process loopback activation (Windows build 20348 or later): {e}"),
        )
    })?;
    let format = WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM as u16,
        nChannels: 2,
        nSamplesPerSec: RATE,
        nAvgBytesPerSec: RATE * FRAME_BYTES as u32,
        nBlockAlign: FRAME_BYTES as u16,
        wBitsPerSample: 16,
        cbSize: 0,
    };
    trace.stage("IAudioClient_Initialize");
    // SAFETY: This is a fresh client; the PCM format is valid and shared mode needs no period or session GUID.
    unsafe {
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_LOOPBACK
                | AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
            0,
            0,
            &format,
            None,
        )
    }
    .map_err(io::Error::other)?;
    trace.stage("SetEventHandle");
    // SAFETY: Client was initialized for event callbacks; ready outlives client and capture.
    unsafe { client.SetEventHandle(ready.0) }.map_err(io::Error::other)?;
    trace.stage("GetService_IAudioCaptureClient");
    // SAFETY: The initialized client is configured as a capture stream.
    let capture: IAudioCaptureClient = unsafe { client.GetService() }.map_err(io::Error::other)?;
    trace.stage("WaitForSingleObject");
    // SAFETY: process owns a live waitable handle with SYNCHRONIZE access.
    let state = unsafe { WaitForSingleObject(process.0, 0) };
    if state != WAIT_TIMEOUT {
        return Err(io::Error::other(
            "target process exited or became unreadable before capture",
        ));
    }
    if INTERRUPTED.load(Ordering::Relaxed) {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "stopped before capture",
        ));
    }
    trace.stage("IAudioClient_Start");
    // SAFETY: Client and its event and capture service are initialized and alive.
    unsafe { client.Start() }.map_err(io::Error::other)?;
    let begin = Instant::now();
    if let Some(clock) = diagnostic_clock {
        match clock.now() {
            Ok(qpc) => eprintln!("capture_start_qpc_100ns={qpc}"),
            Err(error) => eprintln!("capture_clock_error={error}"),
        }
    }
    eprintln!("status=capturing pid={pid} scope=process_tree microphone=off");
    let mut packets = 0u64;
    let outcome = (|| loop {
        if INTERRUPTED.load(Ordering::Relaxed) {
            break Ok("ctrl_c");
        }
        let remaining = duration.saturating_sub(begin.elapsed());
        if remaining.is_zero() {
            break Ok("duration");
        }
        // SAFETY: Both distinct wait handles are valid and owned for the entire call.
        let result = unsafe {
            WaitForMultipleObjects(
                &[process.0, ready.0],
                false,
                remaining.as_millis().clamp(1, 100) as u32,
            )
        };
        match result.0 {
            0 => {
                break Err(io::Error::new(
                    io::ErrorKind::NotConnected,
                    "target PID exited",
                ))
            }
            1 => {
                while !INTERRUPTED.load(Ordering::Relaxed) && begin.elapsed() < duration {
                    let Some(packet) = next_packet(&capture, &mut take_buffer, packets != 0)?
                    else {
                        break;
                    };
                    consume(packet).map_err(|error| {
                        io::Error::other(format!(
                            "packet={} capture_elapsed_ms={} {error}",
                            packets + 1,
                            begin.elapsed().as_millis()
                        ))
                    })?;
                    packets += 1;
                    // SAFETY: The original process handle remains valid even after that process exits.
                    let state = unsafe { WaitForSingleObject(process.0, 0) };
                    if state != WAIT_TIMEOUT {
                        return Err(if state == WAIT_FAILED {
                            io::Error::last_os_error()
                        } else {
                            io::Error::new(io::ErrorKind::NotConnected, "target PID exited")
                        });
                    }
                }
            }
            _ if result == WAIT_TIMEOUT => {}
            _ if result == WAIT_FAILED => break Err(io::Error::last_os_error()),
            _ => break Err(io::Error::other("unexpected audio wait result")),
        }
    })();
    // SAFETY: Start succeeded, and no capture buffer remains checked out.
    let stopped = unsafe { client.Stop() }.map_err(io::Error::other);
    Ok(outcome.and_then(|reason| stopped.map(|()| reason)))
}

fn next_packet(
    client: &IAudioCaptureClient,
    take_buffer: &mut impl FnMut() -> Vec<u8>,
    seen_packet: bool,
) -> io::Result<Option<Packet>> {
    let classify = |error: windows::core::Error| {
        let kind = match error.code() {
            AUDCLNT_E_DEVICE_INVALIDATED | AUDCLNT_E_RESOURCES_INVALIDATED => {
                io::ErrorKind::NotConnected
            }
            _ => io::ErrorKind::Other,
        };
        io::Error::new(kind, error)
    };
    // SAFETY: This is the single capture consumer and no packet is checked out.
    let pending = unsafe { client.GetNextPacketSize() }.map_err(classify)?;
    if pending == 0 {
        return Ok(None);
    }
    let (mut ptr, mut frames, mut flags, mut qpc) = (ptr::null_mut(), 0, 0, 0);
    // SAFETY: All provided out pointers are writable; ReleaseBuffer below follows successful reads.
    unsafe { client.GetBuffer(&mut ptr, &mut frames, &mut flags, None, Some(&mut qpc)) }
        .map_err(classify)?;
    if frames == 0 {
        return Ok(None);
    }
    let has = |flag: _AUDCLNT_BUFFERFLAGS| flags & flag.0 as u32 != 0;
    let mut data = take_buffer();
    data.clear();
    if !has(AUDCLNT_BUFFERFLAGS_SILENT) {
        // SAFETY: A non-silent packet supplies frames of initialized interleaved PCM until release.
        data.extend_from_slice(unsafe {
            std::slice::from_raw_parts(ptr, frames as usize * FRAME_BYTES)
        });
    }
    // SAFETY: GetBuffer above acquired exactly these frames on the same thread.
    unsafe { client.ReleaseBuffer(frames) }.map_err(classify)?;
    if seen_packet && has(AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY) {
        return Err(io::Error::other(format!(
            "audio_discontinuity_count=1 packet_qpc_100ns={qpc}; transcript stops before gap"
        )));
    }
    Ok(Some(Packet {
        data,
        frames,
        time: (!has(AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR)).then_some(qpc),
    }))
}
