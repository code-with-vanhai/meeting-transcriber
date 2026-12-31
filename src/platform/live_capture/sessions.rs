//! Process and audio-session helpers for endpoint selection.
use std::{
    collections::{HashMap, HashSet},
    io,
    mem::size_of,
};

use windows::{
    core::{Interface, Result},
    Win32::{
        Foundation::{CloseHandle, HANDLE},
        Media::Audio::*,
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
    process_pids(&TEAMS, true)
}

/// Only the packaged Teams executable, not its children or other clients.
pub(super) fn new_teams_pids() -> io::Result<HashSet<u32>> {
    process_pids(&TEAMS[..1], false)
}

fn process_pids(names: &[&[u8]], include_children: bool) -> io::Result<HashSet<u32>> {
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
                if names.iter().any(|expected| {
                    name.len() == expected.len()
                        && name.iter().zip(*expected).all(|(&actual, &expected)| {
                            u8::try_from(actual).is_ok_and(|ch| ch.eq_ignore_ascii_case(&expected))
                        })
                }) {
                    pids.insert(entry.th32ProcessID);
                }
                if include_children {
                    children
                        .entry(entry.th32ParentProcessID)
                        .or_default()
                        .push(entry.th32ProcessID);
                }
                // SAFETY: Same live snapshot and initialized entry used for enumeration.
                step = unsafe { Process32NextW(snapshot.0, &mut entry) };
            }
            Err(error)
                if error.code() == windows::Win32::Foundation::ERROR_NO_MORE_FILES.to_hresult() =>
            {
                if include_children {
                    let mut scan: Vec<_> = pids.iter().copied().collect();
                    while let Some(pid) = scan.pop() {
                        if let Some(descendants) = children.remove(&pid) {
                            scan.extend(
                                descendants.into_iter().filter(|child| pids.insert(*child)),
                            );
                        }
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
    visit_sessions(endpoint, |control| {
        if let Ok(control) = control {
            visit(&control);
        }
    })
}

fn visit_sessions(
    endpoint: &IMMDevice,
    mut visit: impl FnMut(Result<IAudioSessionControl2>),
) -> Result<()> {
    // SAFETY: The live endpoint supports activating an audio session manager.
    let manager: IAudioSessionManager2 = unsafe { endpoint.Activate(CLSCTX_ALL, None) }?;
    // SAFETY: The manager is live on this COM thread.
    let sessions = unsafe { manager.GetSessionEnumerator() }?;
    // SAFETY: The enumerator is live on this COM thread.
    let count = unsafe { sessions.GetCount() }?;
    for index in 0..count {
        // SAFETY: The index is within the live enumerator's reported count.
        visit(
            unsafe { sessions.GetSession(index) }
                .and_then(|session| session.cast::<IAudioSessionControl2>()),
        );
    }
    Ok(())
}

/// Active Teams-owned capture on any active endpoint. A positive survives
/// errors on other endpoints; an error can never prove a negative.
pub(super) fn teams_capturing(
    enumerator: &IMMDeviceEnumerator,
    pids: &HashSet<u32>,
) -> Option<bool> {
    let own_pid = std::process::id();
    // SAFETY: Enumerator, endpoints and session controls are local to this COM thread.
    unsafe {
        let endpoints = enumerator
            .EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE)
            .ok()?;
        let count = endpoints.GetCount().ok()?;
        let mut failed = false;
        let mut found = false;
        for index in 0..count {
            let result = endpoints.Item(index).and_then(|endpoint| {
                visit_sessions(&endpoint, |session| {
                    let reading = session.and_then(|session| {
                        let pid = session.GetProcessId()?;
                        if pid == own_pid || !pids.contains(&pid) {
                            return Ok(false);
                        }
                        Ok(session.GetState()? == AudioSessionStateActive)
                    });
                    match reading {
                        Ok(active) => found |= active,
                        Err(_) => failed = true,
                    }
                })
            });
            failed |= result.is_err();
            if found {
                return Some(true);
            }
        }
        (!failed).then_some(false)
    }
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
