use std::{
    io,
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
};

use windows::{
    core::{w, PCWSTR, PWSTR},
    Win32::{
        Foundation::{GlobalFree, HANDLE, HWND},
        System::{DataExchange::*, Memory::*},
        UI::{
            Controls::{
                Dialogs::*, TaskDialogIndirect, TASKDIALOGCONFIG, TASKDIALOG_BUTTON,
                TDF_ALLOW_DIALOG_CANCELLATION,
            },
            Shell::*,
        },
    },
};

pub(super) fn file(window: HWND, save: Option<(&Path, bool)>) -> io::Result<Option<PathBuf>> {
    let mut name = vec![0_u16; 32768];
    let directory: Vec<u16> = save
        .and_then(|(source, _)| source.parent())
        .map_or_else(Vec::new, |path| {
            path.as_os_str().encode_wide().chain(Some(0)).collect()
        });
    let (filter, extension, flags) = match save {
        Some((source, srt)) => {
            let ext = if srt { "srt" } else { "txt" };
            let proposed = source.with_extension(ext);
            if let Some(base) = proposed.file_name() {
                for (dst, value) in name.iter_mut().take(32767).zip(base.encode_wide()) {
                    *dst = value;
                }
            }
            let (filter, ext) = if srt {
                (w!("SubRip (*.srt)\0*.srt\0"), w!("srt"))
            } else {
                (w!("Văn bản (*.txt)\0*.txt\0"), w!("txt"))
            };
            (filter, ext, OFN_OVERWRITEPROMPT)
        }
        None => (
            w!("Âm thanh và video (*.wav;*.mp4)\0*.wav;*.mp4\0"),
            PCWSTR::null(),
            OFN_FILEMUSTEXIST,
        ),
    };
    let mut options = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: window,
        lpstrFilter: filter,
        nFilterIndex: 1,
        lpstrFile: PWSTR(name.as_mut_ptr()),
        nMaxFile: name.len() as u32,
        lpstrInitialDir: if directory.is_empty() {
            PCWSTR::null()
        } else {
            PCWSTR(directory.as_ptr())
        },
        lpstrDefExt: extension,
        Flags: flags | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR | OFN_EXPLORER,
        ..Default::default()
    };
    // SAFETY: all buffers in options are correctly sized and live across the synchronous dialog.
    unsafe {
        if (if save.is_some() {
            GetSaveFileNameW(&mut options)
        } else {
            GetOpenFileNameW(&mut options)
        })
        .as_bool()
        {
            let len = name.iter().position(|&c| c == 0).unwrap_or(name.len());
            return Ok(Some(std::ffi::OsString::from_wide(&name[..len]).into()));
        }
        let code = CommDlgExtendedError();
        if code.0 == 0 {
            Ok(None)
        } else {
            Err(io::Error::other(format!("Hộp thoại tệp: 0x{:X}", code.0)))
        }
    }
}

pub(super) fn unsaved(window: HWND) -> Option<bool> {
    let buttons = [
        TASKDIALOG_BUTTON {
            nButtonID: 101,
            pszButtonText: w!("Xuất TXT…"),
        },
        TASKDIALOG_BUTTON {
            nButtonID: 102,
            pszButtonText: w!("Bỏ"),
        },
        TASKDIALOG_BUTTON {
            nButtonID: 103,
            pszButtonText: w!("Hủy"),
        },
    ];
    let config = TASKDIALOGCONFIG {
        cbSize: size_of::<TASKDIALOGCONFIG>() as u32,
        hwndParent: window,
        dwFlags: TDF_ALLOW_DIALOG_CANCELLATION,
        pszWindowTitle: w!("Bản chép chưa xuất"),
        pszMainInstruction: w!("Bạn muốn giữ bản chép này?"),
        cButtons: buttons.len() as u32,
        pButtons: buttons.as_ptr(),
        nDefaultButton: 103,
        ..Default::default()
    };
    let mut selected = 0;
    // SAFETY: static labels, live button array, valid owner and writable selection.
    unsafe { TaskDialogIndirect(&config, Some(&mut selected), None, None) }.ok()?;
    match selected {
        101 => Some(true),
        102 => Some(false),
        _ => None,
    }
}

pub(super) fn dropped(handle: HDROP) -> Option<PathBuf> {
    // SAFETY: WM_DROPFILES transfers this valid drop handle to us; release it exactly once.
    unsafe {
        let count = DragQueryFileW(handle, u32::MAX, None);
        let path = if count == 1 {
            let len = DragQueryFileW(handle, 0, None) as usize;
            let mut data = vec![0; len + 1];
            (DragQueryFileW(handle, 0, Some(&mut data)) != 0)
                .then(|| std::ffi::OsString::from_wide(&data[..len]).into())
        } else {
            None
        };
        DragFinish(handle);
        path
    }
}

pub(super) fn copy(window: HWND, text: &str) -> windows::core::Result<()> {
    let data: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
    let bytes = std::mem::size_of_val(data.as_slice());
    // SAFETY: GMEM_MOVEABLE is required for clipboard transfer. The locked block has
    // room for every UTF-16 unit, including NUL. Ownership transfers only on success.
    unsafe {
        let memory = GlobalAlloc(GMEM_MOVEABLE, bytes)?;
        let result = (|| {
            let destination = GlobalLock(memory).cast::<u16>();
            if destination.is_null() {
                return Err(windows::core::Error::from_thread());
            }
            destination.copy_from_nonoverlapping(data.as_ptr(), data.len());
            let _ = GlobalUnlock(memory);
            OpenClipboard(Some(window))?;
            let result = EmptyClipboard().and_then(|()| {
                SetClipboardData(
                    u32::from(windows::Win32::System::Ole::CF_UNICODETEXT.0),
                    Some(HANDLE(memory.0)),
                )
                .map(|_| ())
            });
            let _ = CloseClipboard();
            result
        })();
        if result.is_err() {
            let _ = GlobalFree(Some(memory));
        }
        result
    }
}
