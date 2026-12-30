//! Process and audio-session helpers shared by enumeration and monitoring.
use std::{
    collections::{HashMap, HashSet},
    io,
    mem::size_of,
};

use windows::{
    core::{Interface, Result},
    Win32::{
        Foundation::{CloseHandle, HANDLE},
        Media::Audio::{Endpoints::IAudioMeterInformation, *},
        System::{
            Com::CLSCTX_ALL,
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
                TH32CS_SNAPPROCESS,
            },
        },
    },
};

const TEAMS: [&[u8]; 3] = [b"ms-teams.exe", b"msteams.exe", b"teams.exe"];

struct Snapshot(HANDLE);

impl Drop for Snapshot {
    fn drop(&mut self) {
        // SAFETY: This wrapper owns the successfully opened snapshot handle.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// Teams clients and their descendant processes, including WebView2 audio hosts.
pub(super) fn teams_pids() -> io::Result<HashSet<u32>> {
    // SAFETY: Requests a system-wide process snapshot; the PID parameter is unused.
    let snapshot = Snapshot(
        unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }.map_err(io::Error::other)?,
    );
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    // SAFETY: The snapshot is live and entry is writable with dwSize set.
    let mut step = unsafe { Process32FirstW(snapshot.0, &mut entry) };
    let mut pids = HashSet::new();
    let mut children = HashMap::<u32, Vec<u32>>::new();
    loop {
        match step {
            Ok(()) => {
                let name = entry
                    .szExeFile
                    .split(|&unit| unit == 0)
                    .next()
                    .unwrap_or(&[]);
                if TEAMS.iter().any(|expected| {
                    name.len() == expected.len()
                        && name.iter().zip(*expected).all(|(&actual, &expected)| {
                            u8::try_from(actual).is_ok_and(|ch| ch.eq_ignore_ascii_case(&expected))
                        })
                }) {
                    pids.insert(entry.th32ProcessID);
                }
                children
                    .entry(entry.th32ParentProcessID)
                    .or_default()
                    .push(entry.th32ProcessID);
                // SAFETY: Same live snapshot and initialized entry used for enumeration.
                step = unsafe { Process32NextW(snapshot.0, &mut entry) };
            }
            Err(error)
                if error.code() == windows::Win32::Foundation::ERROR_NO_MORE_FILES.to_hresult() =>
            {
                let mut scan: Vec<_> = pids.iter().copied().collect();
                while let Some(pid) = scan.pop() {
                    if let Some(descendants) = children.remove(&pid) {
                        scan.extend(descendants.into_iter().filter(|child| pids.insert(*child)));
                    }
                }
                return Ok(pids);
            }
            Err(error) => return Err(io::Error::other(error)),
        }
    }
}

/// Visits every render session of the endpoint; sessions that fail to open are skipped.
pub(super) fn each_session(
    endpoint: &IMMDevice,
    mut visit: impl FnMut(&IAudioSessionControl2),
) -> Result<()> {
    // SAFETY: The live endpoint supports activating an audio session manager.
    let manager: IAudioSessionManager2 = unsafe { endpoint.Activate(CLSCTX_ALL, None) }?;
    // SAFETY: The manager is live on this COM thread.
    let sessions = unsafe { manager.GetSessionEnumerator() }?;
    // SAFETY: The enumerator is live on this COM thread.
    let count = unsafe { sessions.GetCount() }?;
    for index in 0..count {
        // SAFETY: The index is within the live enumerator's reported count.
        if let Ok(control) = unsafe { sessions.GetSession(index) }
            .and_then(|session| session.cast::<IAudioSessionControl2>())
        {
            visit(&control);
        }
    }
    Ok(())
}

/// Session owner PID; `None` when the session does not report a single process.
pub(super) fn pid(control: &IAudioSessionControl2) -> Option<u32> {
    // SAFETY: The control is live on this COM thread.
    unsafe { control.GetProcessId() }
        .ok()
        .filter(|pid| *pid != 0)
}

/// Whether the session is actively rendering.
pub(super) fn active(control: &IAudioSessionControl2) -> bool {
    // SAFETY: The control is live on this COM thread.
    unsafe { control.GetState() }.is_ok_and(|state| state == AudioSessionStateActive)
}

/// Current session peak (0.0 to 1.0) when its meter is readable.
pub(super) fn peak(control: &IAudioSessionControl2) -> Option<f32> {
    let meter: IAudioMeterInformation = control.cast().ok()?;
    // SAFETY: The session meter is live on this COM thread.
    unsafe { meter.GetPeakValue() }.ok()
}
