//! Read-only Teams observations. COM providers can hang; the capture thread
//! never waits for them, and at most one probe can be outstanding process-wide.
use std::{
    collections::{HashSet, VecDeque},
    io::{self, Write},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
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
                CUIAutomation, IUIAutomation, IUIAutomationCacheRequest, IUIAutomationCondition,
                TreeScope_Descendants, UIA_AutomationIdPropertyId, UIA_NamePropertyId,
            },
            WindowsAndMessaging::{
                EnumChildWindows, EnumWindows, GetClassNameW, GetWindowThreadProcessId,
            },
        },
    },
};

use super::{now, sessions, Apartment};
use crate::core::{
    pcm48,
    teams_mic::{parse, Admission, Call, Endpoints, Reading, Signal, Source, State, LIMIT},
};

const PERIOD: Duration = Duration::from_millis(100);
const HISTORY: usize = 40;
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
    metrics: Option<Arc<ProbeMetrics>>,
}

#[derive(Default)]
pub(in crate::platform) struct ProbeMetrics {
    polls: [AtomicU64; 6],
    total_ticks: AtomicU64,
    max_ticks: AtomicU64,
    snapshot_busy: AtomicU64,
    incomplete_capture: AtomicU64,
    uia_error: AtomicU64,
    over_limit: AtomicU64,
    trace: Mutex<VecDeque<(Reading, &'static str)>>,
    detail: bool,
    trace_dropped: AtomicU64,
    audio_samples: [AtomicU64; Admission::NAMES.len()],
}

impl ProbeMetrics {
    pub(in crate::platform) fn detailed() -> Self {
        Self {
            detail: true,
            ..Self::default()
        }
    }

    fn read(&self, reading: Reading, reason: &'static str) {
        let ticks = reading.end.saturating_sub(reading.start);
        let state = reading.state;
        if let Some(mut trace) = self.detail.then(|| self.trace.lock().ok()).flatten() {
            if trace.len() < 4096 {
                trace.push_back((reading, reason));
            } else {
                self.trace_dropped.fetch_add(1, Relaxed);
            }
        }
        self.total_ticks.fetch_add(ticks, Relaxed);
        self.max_ticks.fetch_max(ticks, Relaxed);
        self.polls[state as usize].fetch_add(1, Relaxed);
    }

    pub(in crate::platform) fn audio(&self, admission: Admission, samples: usize) {
        self.audio_samples[admission as usize].fetch_add(samples as u64, Relaxed);
    }

    pub(in crate::platform) fn trace(&self, output: &mut impl Write) -> io::Result<()> {
        for _ in 0..4096 {
            let next = self.trace.lock().ok().and_then(|mut q| q.pop_front());
            let Some((read, reason)) = next else { break };
            writeln!(
                output,
                "mic_read start_qpc_100ns={} end_qpc_100ns={} state={:?} reason={reason}",
                read.start, read.end, read.state
            )?;
        }
        Ok(())
    }

    pub(in crate::platform) fn write(&self, output: &mut impl Write) -> io::Result<()> {
        write!(
            output,
            " mic_trace_dropped={}",
            self.trace_dropped.load(Relaxed)
        )?;
        let counts = self.polls.each_ref().map(|count| count.load(Relaxed));
        let count: u64 = counts.iter().sum();
        let avg_us = self
            .total_ticks
            .load(Relaxed)
            .checked_div(count)
            .unwrap_or(0)
            / 10;
        write!(
            output,
            " mic_poll_avg_us={avg_us} mic_poll_max_us={} mic_snapshot_busy={}",
            self.max_ticks.load(Relaxed) / 10,
            self.snapshot_busy.load(Relaxed)
        )?;
        for (state, count) in ["unknown", "muted", "live", "outside", "ended", "no_device"]
            .into_iter()
            .zip(counts)
        {
            write!(output, " mic_poll_{state}={count}")?;
        }
        write!(
            output,
            " mic_poll_incomplete_capture={} mic_poll_uia_error={} mic_poll_over_limit={}",
            self.incomplete_capture.load(Relaxed),
            self.uia_error.load(Relaxed),
            self.over_limit.load(Relaxed)
        )?;
        for (reason, samples) in Admission::NAMES.into_iter().zip(&self.audio_samples) {
            let prefix = if reason == "admitted" {
                "mic"
            } else {
                "mic_withheld"
            };
            write!(
                output,
                " {prefix}_{reason}_ms={}",
                pcm48::ticks(samples.load(Relaxed)) / 10_000
            )?;
        }
        Ok(())
    }
}

#[derive(Default)]
pub(in crate::platform) struct Snapshot {
    pub reason: &'static str,
    pub route: Option<Arc<str>>,
    pub generation: u64,
    pub readings: VecDeque<Reading>,
}

pub(in crate::platform) struct Monitor(Arc<Shared>);

impl Monitor {
    pub(in crate::platform) fn start(metrics: Option<Arc<ProbeMetrics>>) -> Self {
        let shared = Arc::new(Shared {
            metrics,
            ..Shared::default()
        });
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
            if snapshot.generation != into.generation
                || snapshot.readings.back().map(|read| read.end)
                    != into.readings.back().map(|read| read.end)
            {
                into.route.clone_from(&snapshot.route);
                into.generation = snapshot.generation;
                into.reason = snapshot.reason;
                into.readings.clear();
                into.readings.extend(snapshot.readings.iter().copied());
            }
        } else if let Some(metrics) = &self.0.metrics {
            metrics.snapshot_busy.fetch_add(1, Relaxed);
        }
    }

    pub(in crate::platform) fn record_audio(&self, admission: Admission, samples: usize) {
        if let Some(metrics) = &self.0.metrics {
            metrics.audio(admission, samples);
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
    while !shared.stop.load(Relaxed) {
        let tick = Instant::now();
        let Ok(start) = now() else { return };
        let mut observed = None;
        let mut reason = "no_conclusive_mute_state";
        let mut state = match sessions::teams_pids() {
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
                    Some(scan) => {
                        if scan.active {
                            call.observe();
                        }
                        if scan.complete {
                            observed = Some(scan.ids);
                        }
                        (scan.active || scan.complete).then_some(scan.active)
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
                if let Some(metrics) = &shared.metrics {
                    if observed.is_none() {
                        metrics.incomplete_capture.fetch_add(1, Relaxed);
                    }
                    if a.failed || b.failed {
                        metrics.uia_error.fetch_add(1, Relaxed);
                    }
                }
                reason = if observed.is_none() {
                    "capture_scan_incomplete"
                } else if a.failed || b.failed {
                    "uia_read_error"
                } else if c == Some(false) {
                    "no_active_teams_endpoint"
                } else {
                    reason
                };
                call.sample(true, a, b, c)
            }
            Err(_) => {
                reason = "process_snapshot_error";
                if let Some(metrics) = &shared.metrics {
                    metrics.incomplete_capture.fetch_add(1, Relaxed);
                }
                State::Unknown
            }
        };
        let default = if state == State::Outside {
            let default = enumerator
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
            default
        } else {
            None
        };
        let Ok(end) = now() else { return };
        let duration = end.saturating_sub(start);
        if duration > LIMIT && state != State::Ended {
            // A stale affirmative reading cannot re-open the gate. Explicit
            // mute is contrary evidence even when the provider returned late.
            if state != State::Muted {
                state = State::Unknown;
                reason = "poll_over_limit";
            }
            observed = None;
        }
        let state = endpoints.observe(state, observed, default);
        if let Some(metrics) = &shared.metrics {
            if duration > LIMIT {
                metrics.over_limit.fetch_add(1, Relaxed);
            }
            metrics.read(
                Reading { start, end, state },
                if state == State::Unknown { reason } else { "-" },
            );
        }
        if let Ok(mut snapshot) = shared.snapshot.lock() {
            if snapshot.generation != endpoints.generation() {
                snapshot.route = endpoints.route().cloned();
                snapshot.generation = endpoints.generation();
                snapshot.readings.clear();
            }
            if snapshot.readings.len() == HISTORY {
                snapshot.readings.pop_front();
            }
            snapshot.reason = if state == State::Unknown { reason } else { "-" };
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
    names: IUIAutomationCacheRequest,
    windows: Vec<HWND>,
    children: Vec<HWND>,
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
            let names = api.CreateCacheRequest()?;
            names.AddProperty(UIA_NamePropertyId)?;
            Ok(Self {
                api,
                button,
                icon,
                names,
                windows: Vec::new(),
                children: Vec::new(),
            })
        }
    }

    fn read(&mut self, pids: &HashSet<u32>, call: &mut Call) -> (Signal, Signal) {
        self.windows.clear();
        // SAFETY: `collect_window` only appends to this vector for the synchronous enumeration.
        if unsafe {
            EnumWindows(
                Some(collect_window),
                LPARAM(&mut self.windows as *mut Vec<HWND> as isize),
            )
        }
        .is_err()
        {
            return (failure(), failure());
        }
        let (mut a, mut b) = (Signal::default(), Signal::default());
        let (mut main_bridge, mut main_icons) = (false, false);
        for &window in &self.windows {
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
                self.children.clear();
                // SAFETY: Same synchronous vector contract as EnumWindows.
                let _ = unsafe {
                    EnumChildWindows(
                        Some(window),
                        Some(collect_window),
                        LPARAM(&mut self.children as *mut Vec<HWND> as isize),
                    )
                };
                for &child in &self.children {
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
            // Capture names within the search; the elements are discarded after this poll.
            let elements = root
                .FindAllBuildCache(TreeScope_Descendants, condition, &self.names)
                .or_else(|_| root.FindAll(TreeScope_Descendants, condition))?;
            let count = elements.Length()?;
            if count > 0 && matches!(source, Source::Button) {
                call.observe();
            }
            for index in 0..count {
                match elements
                    .GetElement(index)
                    .and_then(|element| element.CachedName().or_else(|_| element.CurrentName()))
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
