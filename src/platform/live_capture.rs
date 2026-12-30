//! Live WASAPI audio on one absolute QPC timeline (100 ns units): render endpoint
//! enumeration with Teams preference, speaker loopback, and microphone capture.
mod devices;
mod notify;
mod sessions;
mod stream;

use std::{
    io,
    sync::{atomic::AtomicBool, LazyLock},
};

use windows::{
    core::{Result, HSTRING},
    Win32::{
        Media::Audio::{IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator},
        System::{
            Com::{
                CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED,
            },
            Performance::{QueryPerformanceCounter, QueryPerformanceFrequency},
        },
    },
};

/// Capture rate in Hz; every stream is mono 16-bit PCM at this rate.
pub(super) const RATE: u32 = 16_000;

/// An active render endpoint. `preferred` marks the unique active Teams output
/// or the system default; `headphones` comes from the
/// endpoint form factor (headphones or headset), `false` when the factor is unknown.
pub(super) struct Device {
    pub id: String,
    pub name: String,
    pub preferred: bool,
    pub headphones: bool,
}

/// Lists active render endpoints, preferred ones first.
pub(super) fn devices() -> io::Result<Vec<Device>> {
    devices::devices()
}

/// Captures until `stop` is set or the source is lost.
///
/// `Some(id)` captures the speaker endpoint loopback; `None` the default microphone.
/// `on_packet` receives absolute QPC 100 ns timestamps, mono 16 kHz samples and the
/// WASAPI discontinuity flag. It may
/// error to abort (bounded queue overflow). `on_notice` reports changes of whether an
/// application other than Teams is audible on the speaker endpoint.
pub(super) fn capture(
    id: Option<&str>,
    stop: &AtomicBool,
    on_packet: impl FnMut(u64, &[i16], bool) -> io::Result<()>,
    on_notice: impl FnMut(bool),
) -> io::Result<()> {
    stream::capture(id, stop, on_packet, on_notice)
}

/// QueryPerformanceCounter on the 100 ns timeline of capture timestamps.
pub(super) fn now() -> io::Result<u64> {
    static FREQUENCY: LazyLock<io::Result<i64>> = LazyLock::new(|| {
        let mut frequency = 0;
        // SAFETY: The output is a writable i64.
        unsafe { QueryPerformanceFrequency(&mut frequency) }.map_err(io::Error::other)?;
        Ok(frequency)
    });
    let frequency = match FREQUENCY.as_ref() {
        Ok(frequency) => *frequency,
        Err(error) => return Err(io::Error::other(error)),
    };
    let mut counter = 0;
    // SAFETY: The output is a writable i64.
    unsafe { QueryPerformanceCounter(&mut counter) }.map_err(io::Error::other)?;
    Ok((i128::from(counter) * 10_000_000 / i128::from(frequency)) as u64)
}

/// A multithreaded apartment for the calling thread, or nothing when COM is already
/// initialized on it with another model.
pub(super) struct Apartment(bool);

impl Apartment {
    pub(super) fn enter() -> io::Result<Self> {
        // SAFETY: Drop balances each successful initialization, including S_FALSE.
        let status = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if status.is_ok() {
            return Ok(Self(true));
        }
        if status == windows::Win32::Foundation::RPC_E_CHANGED_MODE {
            return Ok(Self(false));
        }
        Err(io::Error::other(windows::core::Error::from(status)))
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: Set only after successful initialization on this thread.
            unsafe { CoUninitialize() };
        }
    }
}

pub(super) fn enumerator() -> Result<IMMDeviceEnumerator> {
    // SAFETY: COM is initialized on this thread; the CLSID implements IMMDeviceEnumerator.
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
}

pub(super) fn device_id(device: &IMMDevice) -> Result<String> {
    // SAFETY: A live endpoint returns its identifier on success.
    let id = unsafe { device.GetId() }?;
    // SAFETY: The identifier is NUL-terminated; it is copied before its allocation is freed.
    unsafe {
        let text = id.to_string();
        windows::Win32::System::Com::CoTaskMemFree(Some(id.0.cast()));
        Ok(text?)
    }
}

/// Converts an endpoint identifier into a COM string, rejecting embedded NULs.
pub(super) fn wide(id: &str) -> io::Result<HSTRING> {
    if id.is_empty() || id.contains('\0') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "output device identifier is empty or contains NUL",
        ));
    }
    Ok(HSTRING::from(id))
}
