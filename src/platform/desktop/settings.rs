//! Per-user preferences in HKCU and small folder/name helpers.

use std::{ffi::c_void, os::windows::ffi::OsStringExt, path::PathBuf};

use windows::{
    core::{w, PCWSTR},
    Win32::{
        Foundation::{SYSTEMTIME, WIN32_ERROR},
        System::Registry::{
            RegCloseKey, RegCreateKeyExW, RegGetValueW, RegSetValueExW, HKEY, HKEY_CURRENT_USER,
            KEY_WRITE, REG_DWORD, REG_OPTION_NON_VOLATILE, REG_SAM_FLAGS, RRF_RT_REG_DWORD,
        },
        UI::Shell::{SHGetFolderPathW, CSIDL_MYDOCUMENTS, SHGFP_TYPE_CURRENT},
    },
};

const KEY: PCWSTR = w!("Software\\MeetingTranscriber");
pub(super) const TAB: PCWSTR = w!("Tab");
pub(super) const RECORD: PCWSTR = w!("RecordAudio");
pub(super) const SUB_X: PCWSTR = w!("SubtitleX");
pub(super) const SUB_Y: PCWSTR = w!("SubtitleY");
pub(super) const SUB_W: PCWSTR = w!("SubtitleWidth");
pub(super) const SUB_H: PCWSTR = w!("SubtitleHeight");
pub(super) const SUB_SIZE: PCWSTR = w!("SubtitleSize");
pub(super) const SUB_TOPMOST: PCWSTR = w!("SubtitleTopmost");

pub(super) fn read(name: PCWSTR) -> Option<u32> {
    read_from(KEY, name)
}

pub(super) fn dark() -> bool {
    read_from(
        w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
        w!("AppsUseLightTheme"),
    ) == Some(0)
}

fn read_from(path: PCWSTR, name: PCWSTR) -> Option<u32> {
    let mut value = 0_u32;
    let mut bytes = size_of::<u32>() as u32;
    // SAFETY: the output pointer addresses a live u32 of the declared size.
    let status: WIN32_ERROR = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            path,
            name,
            RRF_RT_REG_DWORD,
            None,
            Some((&mut value as *mut u32).cast::<c_void>()),
            Some(&mut bytes),
        )
    };
    (status.is_ok() && bytes as usize == size_of::<u32>()).then_some(value)
}

pub(super) fn write(name: PCWSTR, value: u32) {
    let mut key = HKEY::default();
    // SAFETY: creates the key with a writable view; the handle is closed below.
    let opened = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            KEY,
            None,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            REG_SAM_FLAGS(KEY_WRITE.0),
            None,
            &mut key,
            None,
        )
    };
    if opened.is_err() {
        return;
    }
    // SAFETY: key is open and the byte slice matches REG_DWORD.
    unsafe {
        let _ = RegSetValueExW(key, name, None, REG_DWORD, Some(&value.to_ne_bytes()));
        let _ = RegCloseKey(key);
    }
}

pub(super) fn documents() -> Option<PathBuf> {
    let mut path = [0_u16; 260];
    // SAFETY: SHGetFolderPathW writes at most MAX_PATH UTF-16 units into the buffer.
    unsafe {
        SHGetFolderPathW(
            None,
            CSIDL_MYDOCUMENTS as i32,
            None,
            SHGFP_TYPE_CURRENT.0 as u32,
            &mut path,
        )
    }
    .ok()?;
    let len = path.iter().position(|&c| c == 0).unwrap_or(path.len());
    Some(PathBuf::from(std::ffi::OsString::from_wide(&path[..len])))
}

windows_core::link!("kernel32.dll" "system" fn GetLocalTime(lpsystemtime: *mut SYSTEMTIME));

/// `live-yyyymmdd-hhmm` in local time, the spec's proposed file name for a session.
pub(super) fn live_name() -> String {
    let mut now = SYSTEMTIME::default();
    // SAFETY: writes one SYSTEMTIME into a live local.
    unsafe { GetLocalTime(&mut now) };
    format!(
        "live-{:04}{:02}{:02}-{:02}{:02}",
        now.wYear, now.wMonth, now.wDay, now.wHour, now.wMinute
    )
}
