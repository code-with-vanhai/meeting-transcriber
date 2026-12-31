//! Read-only Teams observations. COM providers can hang; the capture thread
//! never waits for them, and at most one probe can be outstanding process-wide.
use std::{
    collections::{HashSet, VecDeque},
    sync::{
        atomic::{AtomicBool, Ordering::Relaxed},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

use windows::{
    core::Result,
    Win32::{
        Foundation::{HWND, LPARAM},
        System::{
            Com::{CoCreateInstance, CLSCTX_INPROC_SERVER},
            Variant::VARIANT,
        },
        UI::{
            Accessibility::{
                CUIAutomation, IUIAutomation, IUIAutomationCondition, TreeScope_Descendants,
                UIA_AutomationIdPropertyId,
            },
            WindowsAndMessaging::{
                EnumChildWindows, EnumWindows, GetClassNameW, GetWindowThreadProcessId,
            },
        },
    },
};

use super::{now, sessions, Apartment};
use crate::core::teams_mic::{parse, Call, Endpoints, Reading, Signal, Source, State, LIMIT};

const PERIOD: Duration = Duration::from_millis(100);
const HISTORY: usize = 32;
static BUSY: AtomicBool = AtomicBool::new(false);

struct Lease;

impl Drop for Lease {
    fn drop(&mut self) {
        BUSY.store(false, Relaxed);
    }
}

#[derive(Default)]
struct Shared {
    stop: AtomicBool,
    snapshot: Mutex<Snapshot>,
}

#[derive(Default)]
pub(in crate::platform) struct Snapshot {
    pub route: Option<Arc<str>>,
    pub generation: u64,
    pub readings: VecDeque<Reading>,
}

pub(in crate::platform) struct Monitor(Arc<Shared>);

impl Monitor {
    pub(in crate::platform) fn start() -> Self {
        let shared = Arc::new(Shared::default());
        let worker = Arc::clone(&shared);
        let _ = thread::Builder::new()
            .name("teams-mic-probe".into())
            .spawn(move || {
                // A previous session may still be unwinding or stuck in a provider.
                // Don't launch a second COM probe, and never join this worker on Stop.
                while !worker.stop.load(Relaxed) {
                    if !BUSY.swap(true, Relaxed) {
                        let _lease = Lease;
                        poll(&worker);
                        break;
                    }
                    thread::sleep(PERIOD);
                }
            });
        Self(shared)
    }

    pub(in crate::platform) fn read(&self, into: &mut Snapshot) {
        if let Ok(snapshot) = self.0.snapshot.try_lock() {
            into.route.clone_from(&snapshot.route);
            into.generation = snapshot.generation;
            into.readings.clear();
            into.readings.extend(snapshot.readings.iter().copied());
        }
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        self.0.stop.store(true, Relaxed);
    }
}

fn poll(shared: &Shared) {
    let Ok(_apartment) = Apartment::enter() else {
        return;
    };
    let mut call = Call::default();
    let mut uia = None;
    let mut enumerator = None;
    let mut endpoints = Endpoints::default();
    let mut current: Option<Arc<str>> = None;
    while !shared.stop.load(Relaxed) {
        let tick = Instant::now();
        let Ok(start) = now() else { return };
        let mut observed = None;
        let state = match sessions::teams_pids() {
            Ok(pids) if pids.is_empty() => {
                call.sample(false, Signal::default(), Signal::default(), Some(false))
            }
            Ok(pids) => {
                let capture = enumerator
                    .get_or_insert_with(super::enumerator)
                    .as_ref()
                    .ok()
                    .and_then(|enumerator| sessions::teams_capturing(enumerator, &pids));
                let c = match capture {
                    Some((ids, complete)) => {
                        let active = !ids.is_empty();
                        if active {
                            call.observe();
                        }
                        if complete {
                            observed = Some(ids);
                        }
                        (active || complete).then_some(active)
                    }
                    None => {
                        enumerator = None;
                        None
                    }
                };
                let (a, b) = match uia.get_or_insert_with(Automation::new) {
                    Ok(uia) => uia.read(&pids, &mut call),
                    Err(_) => {
                        uia = None;
                        (failure(), failure())
                    }
                };
                call.sample(true, a, b, c)
            }
            Err(_) => State::Unknown,
        };
        let mut default = None;
        if state == State::Outside {
            endpoints.choose(Vec::new(), None);
            default = enumerator
                .get_or_insert_with(super::enumerator)
                .as_ref()
                .ok()
                .and_then(|enumerator| {
                    use windows::Win32::Media::Audio::{eCapture, eCommunications};
                    // SAFETY: The enumerator is local to the initialized COM thread.
                    let endpoint =
                        unsafe { enumerator.GetDefaultAudioEndpoint(eCapture, eCommunications) }
                            .ok()?;
                    super::device_id(&endpoint).ok()
                });
            if default.is_none() {
                enumerator = None;
            }
        }
        let route = if state == State::Outside {
            default.as_deref()
        } else {
            observed.and_then(|ids| endpoints.choose(ids, current.as_deref()))
        };
        if route != current.as_deref() {
            current = route.map(Arc::from);
        }
        let Ok(end) = now() else { return };
        let state = if end.saturating_sub(start) > LIMIT
            || (current.is_none() && matches!(state, State::Live | State::Outside))
        {
            State::Unknown
        } else {
            state
        };
        if let Ok(mut snapshot) = shared.snapshot.lock() {
            if snapshot.route != current {
                snapshot.route.clone_from(&current);
                snapshot.generation += 1;
                snapshot.readings.clear();
            }
            if snapshot.readings.len() == HISTORY {
                snapshot.readings.pop_front();
            }
            snapshot.readings.push_back(Reading { start, end, state });
        }
        thread::sleep(PERIOD.saturating_sub(tick.elapsed()));
    }
}

fn failure() -> Signal {
    let mut signal = Signal::default();
    signal.failed = true;
    signal
}

struct Automation {
    api: IUIAutomation,
    button: IUIAutomationCondition,
    icon: IUIAutomationCondition,
}

impl Automation {
    fn new() -> Result<Self> {
        // SAFETY: The probe thread is initialized for COM; conditions only read UIA properties.
        unsafe {
            let api: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)?;
            let condition = |id: &str| {
                api.CreatePropertyCondition(UIA_AutomationIdPropertyId, &VARIANT::from(id))
            };
            let button = condition("microphone-button")?;
            let icon = condition("SystemTrayIcon")?;
            Ok(Self { api, button, icon })
        }
    }

    fn read(&self, pids: &HashSet<u32>, call: &mut Call) -> (Signal, Signal) {
        let mut windows = Vec::new();
        // SAFETY: `collect_window` only appends to this vector for the synchronous enumeration.
        if unsafe {
            EnumWindows(
                Some(collect_window),
                LPARAM(&mut windows as *mut Vec<HWND> as isize),
            )
        }
        .is_err()
        {
            return (failure(), failure());
        }
        let (mut a, mut b) = (Signal::default(), Signal::default());
        let (mut main_bridge, mut main_icons) = (false, false);
        for window in windows {
            let mut class = [0; 256];
            let class = class_name(window, &mut class);
            let teams_class = class_is(class, "TeamsWebView");
            if teams_class || class.is_empty() {
                let mut pid = 0;
                // SAFETY: `pid` is writable; no access to the owning process is requested.
                let tid = unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
                if tid == 0 && teams_class {
                    a.failed = true;
                } else if pids.contains(&pid) {
                    a.failed |= !teams_class
                        || self.elements(window, Source::Button, &mut a, call).is_err();
                }
            }
            let main = class_is(class, "Shell_TrayWnd");
            let overflow = "OverflowXaml";
            if main
                || class_is(class, "Shell_SecondaryTrayWnd")
                || class
                    .windows(overflow.len())
                    .any(|part| class_is(part, overflow))
            {
                let mut children = Vec::new();
                // SAFETY: Same synchronous vector contract as EnumWindows.
                let _ = unsafe {
                    EnumChildWindows(
                        Some(window),
                        Some(collect_window),
                        LPARAM(&mut children as *mut Vec<HWND> as isize),
                    )
                };
                for child in children {
                    let mut class = [0; 256];
                    if !class_is(
                        class_name(child, &mut class),
                        "Windows.UI.Composition.DesktopWindowContentBridge",
                    ) {
                        continue;
                    }
                    main_bridge |= main;
                    match self.elements(child, Source::Tray, &mut b, call) {
                        Ok(count) => main_icons |= main && count > 0,
                        Err(_) => b.failed = true,
                    }
                }
            }
        }
        b.failed |= !main_bridge || !main_icons;
        (a, b)
    }

    fn elements(
        &self,
        hwnd: HWND,
        source: Source,
        out: &mut Signal,
        call: &mut Call,
    ) -> Result<i32> {
        let condition = match source {
            Source::Button => &self.button,
            Source::Tray => &self.icon,
        };
        // SAFETY: All UIA objects are local to the COM probe thread; never invoke a control.
        unsafe {
            let root = self.api.ElementFromHandle(hwnd)?;
            let elements = root.FindAll(TreeScope_Descendants, condition)?;
            let count = elements.Length()?;
            if count > 0 && matches!(source, Source::Button) {
                call.observe();
            }
            for index in 0..count {
                match elements
                    .GetElement(index)
                    .and_then(|element| element.CurrentName())
                {
                    Ok(name) => {
                        if let Some(label) = parse(source, &name.to_string()) {
                            call.observe();
                            out.add(label);
                        }
                    }
                    Err(_) => {
                        out.failed = true;
                        if matches!(source, Source::Button) {
                            out.add(crate::core::teams_mic::Label::Unknown);
                        }
                    }
                }
            }
            Ok(count)
        }
    }
}

fn class_is(actual: &[u16], expected: &str) -> bool {
    actual.iter().copied().eq(expected.encode_utf16())
}

fn class_name(window: HWND, buffer: &mut [u16; 256]) -> &[u16] {
    // SAFETY: The buffer is writable and Windows bounds the copy to its length.
    let len = unsafe { GetClassNameW(window, buffer) }.max(0) as usize;
    &buffer[..len]
}

unsafe extern "system" fn collect_window(window: HWND, param: LPARAM) -> windows_core::BOOL {
    // SAFETY: Enumeration calls synchronously with a live, exclusive Vec<HWND> pointer.
    unsafe { &mut *(param.0 as *mut Vec<HWND>) }.push(window);
    true.into()
}
