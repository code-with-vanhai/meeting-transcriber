use std::{collections::HashMap, sync::mpsc::Receiver, time::Duration};

use windows::{
    core::{Interface, Result},
    Win32::{
        Foundation::S_OK,
        Media::Audio::{Endpoints::IAudioMeterInformation, *},
        System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_ALL},
    },
};

use super::loopback::{visit_processes, Apartment};

pub(super) fn monitor(root: u32, stop: Receiver<()>) {
    let result = (|| -> Result<()> {
        let _apartment = Apartment::enter()?;
        // SAFETY: COM is initialized on this worker; the CLSID implements IMMDeviceEnumerator.
        let devices: IMMDeviceEnumerator =
            unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }?;
        let start = std::time::Instant::now();
        loop {
            let ms = start.elapsed().as_millis();
            match snapshot(&devices, root, ms) {
                Ok(()) => {}
                Err(error) => eprintln!("render_snapshot_ms={ms} error={:?}", error.code()),
            }
            if stop.recv_timeout(Duration::from_millis(250))
                != Err(std::sync::mpsc::RecvTimeoutError::Timeout)
            {
                return Ok(());
            }
        }
    })();
    if let Err(error) = result {
        eprintln!("render_monitor_error={:?}", error.code());
    }
}

fn snapshot(devices: &IMMDeviceEnumerator, root: u32, ms: u128) -> Result<()> {
    let mut parents = HashMap::new();
    visit_processes(|entry| {
        parents.insert(entry.th32ProcessID, entry.th32ParentProcessID);
        false
    })?;
    // SAFETY: The enumerator is live on this COM thread; only active render endpoints are requested.
    let endpoints = unsafe { devices.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) }?;
    // SAFETY: The endpoint collection is live on this COM thread.
    let count = unsafe { endpoints.GetCount() }?;
    let (mut active, mut errors) = (0, 0);
    for index in 0..count {
        // SAFETY: The index is within the live collection's reported count.
        let result = unsafe { endpoints.Item(index) }.and_then(|endpoint| {
            scan_endpoint(&endpoint, &parents, root, ms, &mut active, &mut errors)
        });
        if let Err(error) = result {
            errors += 1;
            eprintln!(
                "render_snapshot_ms={ms} endpoint_index={index} error={:?}",
                error.code()
            );
        }
    }
    eprintln!("render_snapshot_ms={ms} endpoints={count} active_sessions={active} errors={errors}");
    Ok(())
}

fn scan_endpoint(
    endpoint: &IMMDevice,
    parents: &HashMap<u32, u32>,
    root: u32,
    ms: u128,
    active: &mut u32,
    errors: &mut u32,
) -> Result<()> {
    // SAFETY: A live endpoint returns a task-allocated, NUL-terminated identifier on success.
    let id = unsafe { endpoint.GetId() }?;
    // SAFETY: Copy the string before freeing the allocation with its matching COM allocator.
    let name = unsafe {
        let name = id.to_string();
        CoTaskMemFree(Some(id.0.cast()));
        name
    }?;
    // SAFETY: The endpoint is live and supports activating an audio session manager.
    let manager: IAudioSessionManager2 = unsafe { endpoint.Activate(CLSCTX_ALL, None) }?;
    // SAFETY: The manager and returned enumerator are live on the same COM thread.
    let sessions = unsafe { manager.GetSessionEnumerator() }?;
    // SAFETY: The enumerator is live on this COM thread.
    let count = unsafe { sessions.GetCount() }?;
    for index in 0..count {
        let result = (|| -> Result<()> {
            // SAFETY: The index is within the live enumerator's reported count.
            let session = unsafe { sessions.GetSession(index) }?;
            // SAFETY: The session is live on this COM thread.
            if unsafe { session.GetState() }? != AudioSessionStateActive {
                return Ok(());
            }
            *active += 1;
            let control: IAudioSessionControl2 = session.cast()?;
            let mut pid = 0;
            // SAFETY: The live interface and writable PID are valid. Preserve success HRESULTs:
            // a non-S_OK success can report only the originating PID of a multi-process session.
            let status = unsafe { (control.vtable().GetProcessId)(control.as_raw(), &mut pid) };
            status.ok()?;
            let scope = if status != S_OK || pid == 0 {
                "unknown"
            } else {
                membership(parents, root, pid)
            };
            let peak = session.cast::<IAudioMeterInformation>().and_then(|meter| {
                // SAFETY: The session meter is live on this COM thread.
                unsafe { meter.GetPeakValue() }
            });
            match peak {
                Ok(peak) => eprintln!(
                    "render_snapshot_ms={ms} endpoint={name:?} session_index={index} pid={pid} scope={scope} meter_peak={peak:.6}"
                ),
                Err(error) => {
                    *errors += 1;
                    eprintln!(
                        "render_snapshot_ms={ms} endpoint={name:?} session_index={index} pid={pid} scope={scope} meter_error={:?}",
                        error.code()
                    );
                }
            }
            Ok(())
        })();
        if let Err(error) = result {
            *errors += 1;
            eprintln!(
                "render_snapshot_ms={ms} endpoint={name:?} session_index={index} error={:?}",
                error.code()
            );
        }
    }
    Ok(())
}

fn membership(parents: &HashMap<u32, u32>, root: u32, mut pid: u32) -> &'static str {
    if !parents.contains_key(&root) || !parents.contains_key(&pid) {
        return "unknown";
    }
    for _ in 0..parents.len() {
        if pid == root {
            return "target_tree";
        }
        match parents.get(&pid) {
            Some(&parent) if parent != 0 && parent != pid => pid = parent,
            _ => return "outside_tree",
        }
    }
    "unknown"
}
