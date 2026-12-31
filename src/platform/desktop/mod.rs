mod actions;
mod buffer;
mod chat_view;
mod chrome;
mod controls;
mod diagnostics;
mod dialogs;
mod layout;
mod live;
mod recording;
mod session;
mod settings;
mod subtitles;
mod theme;
mod worker;

use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, VecDeque},
    io,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    thread,
};

use windows::{
    core::{w, PCWSTR},
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM},
        Graphics::Gdi::{
            CreateFontIndirectW, DeleteObject, InvalidateRect, RedrawWindow, UpdateWindow, HDC,
            HFONT, RDW_ALLCHILDREN, RDW_ERASE, RDW_INVALIDATE,
        },
        UI::{
            Controls::*,
            HiDpi::*,
            Input::KeyboardAndMouse::*,
            Shell::{DragAcceptFiles, HDROP},
            WindowsAndMessaging::*,
        },
    },
};

use super::asr::Language;
use crate::core::{clock, desktop_command::*, desktop_srt, desktop_text, desktop_text_suffix, Cue};
use theme::Kind;
use worker::Event;

enum Pending {
    Action(usize),
    Drop(Option<PathBuf>),
}

thread_local! {
    // The window procedure only enqueues. Modal Win32 pumps can dispatch messages
    // while an action owns &mut Ui, so drain only from the outer loop.
    static PENDING: RefCell<VecDeque<Pending>> = const { RefCell::new(VecDeque::new()) };
    static MIN_TRACK: Cell<(i32, i32)> = const { Cell::new((0, 0)) };
    static SIZING: Cell<bool> = const { Cell::new(false) };
    static LAYOUT_PENDING: Cell<bool> = const { Cell::new(false) };
    static COLORS: RefCell<HashMap<usize, (Kind, Kind)>> = RefCell::new(HashMap::new());
    static BANNER: Cell<(usize, Kind)> = const { Cell::new((0, Kind::Neutral)) };
}

const WAKE: u32 = WM_APP + 1;
const SUBTITLE_CLOSED: u32 = WM_APP + 2;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Tab {
    File,
    Live,
}

#[derive(Clone, Copy)]
enum Aux {
    Headphones,
    Relocate,
    Refresh,
}

#[derive(Clone)]
struct Banner {
    kind: Kind,
    text: String,
    detail: Option<String>,
    actions: [Option<(Aux, &'static str)>; 2],
}

impl Banner {
    fn plain(text: &str) -> Self {
        Self {
            kind: Kind::Neutral,
            text: text.into(),
            detail: None,
            actions: [None, None],
        }
    }
}

enum Mode {
    File { duration: Option<u64> },
    Live { updates: Arc<worker::LiveUpdates> },
}

struct Job {
    log_id: u64,
    inbox: mpsc::Receiver<Event>,
    stop: Arc<AtomicBool>,
    mode: Mode,
}

pub(super) struct Ui {
    window: HWND,
    tips: HWND,
    tab_live: HWND,
    tab_file: HWND,
    tab: Tab,
    chat_tab: Tab,
    label: HWND,
    open: HWND,
    run_dot: HWND,
    run_label: HWND,
    run_hint: HWND,
    source_hint: HWND,
    source: HWND,
    refresh: HWND,
    subtitles: HWND,
    record: HWND,
    record_on: bool,
    language_label: HWND,
    language: HWND,
    start: HWND,
    stop: HWND,
    progress: HWND,
    status: HWND,
    details: HWND,
    aux1: HWND,
    aux2: HWND,
    error_text: HWND,
    copy: HWND,
    txt: HWND,
    srt: HWND,
    edit: HWND,
    end: HWND,
    font: HFONT,
    font_height: i32,
    run_line_height: i32,
    text_scale: i32,
    input: Option<PathBuf>,
    source_path: Option<PathBuf>,
    job: Option<Job>,
    cues: Vec<Cue>,
    partial: [Option<Cue>; 2],
    unsaved: bool,
    closing: bool,
    banner: Banner,
    log_notice: bool,
    expanded: bool,
    sub: HWND,
    live: live::Live,
    initialised: bool,
}

pub(super) fn run() -> io::Result<()> {
    let writer = diagnostics::start();
    let result = start().map_err(io::Error::other);
    diagnostics::shutdown(writer);
    result
}

fn start() -> windows::core::Result<()> {
    let class = w!("MeetingTranscriber.Main");
    let title = w!("Meeting Transcriber");
    let _graphics = chrome::Graphics::start();
    // SAFETY: class fields and control initializers are live for each call; the UI
    // thread owns the parent and all its child windows for the message loop.
    unsafe {
        InitCommonControlsEx(&INITCOMMONCONTROLSEX {
            dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_PROGRESS_CLASS | ICC_TAB_CLASSES | ICC_WIN95_CLASSES,
        })
        .ok()?;
        theme::refresh();
        let instance = windows::Win32::Foundation::HINSTANCE(
            windows::Win32::System::LibraryLoader::GetModuleHandleW(None)?.0,
        );
        let wc = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            lpszClassName: class,
            hInstance: instance,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            ..Default::default()
        };
        if RegisterClassW(&wc) == 0 {
            return Err(windows::core::Error::from_thread());
        }
        let window = CreateWindowExW(
            WS_EX_CONTROLPARENT,
            class,
            title,
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            480,
            700,
            None,
            None,
            Some(instance),
            None,
        )?;
        let mut ui = Ui::new(window)?;
        let dpi = GetDpiForWindow(window) as i32;
        SetWindowPos(
            window,
            None,
            0,
            0,
            480 * dpi / 96,
            700 * dpi / 96,
            SWP_NOMOVE | SWP_NOZORDER,
        )?;
        DragAcceptFiles(window, true);
        if SetTimer(Some(window), 1, 100, None) == 0 {
            return Err(windows::core::Error::from_thread());
        }
        ui.initial_tab();
        #[cfg(feature = "chat-fixture")]
        if let Some(kind) = std::env::var_os("MEETING_TRANSCRIBER_CHAT_FIXTURE") {
            if let Some(path) = std::env::var_os("MEETING_TRANSCRIBER_CHAT_RESIZE_LOG") {
                if let Ok(file) = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(path)
                {
                    chat_view::fixture_log(ui.edit, file);
                }
            }
            ui.chat_fixture(kind == "typical");
        }
        let _ = ShowWindow(window, SW_SHOW);
        let _ = UpdateWindow(window);
        let _ = SetFocus(Some(ui.first_focus()));
        let mut msg = MSG::default();
        loop {
            match GetMessageW(&mut msg, None, 0, 0).0 {
                -1 => return Err(windows::core::Error::from_thread()),
                0 => break,
                _ => {}
            }
            ui.dispatch(&msg);
            while IsWindow(Some(window)).as_bool() {
                let Some(event) = PENDING.with(|queue| queue.borrow_mut().pop_front()) else {
                    break;
                };
                match event {
                    Pending::Action(id) => ui.action(id),
                    Pending::Drop(Some(path)) => ui.choose(path),
                    Pending::Drop(None) if ui.job.is_none() => {
                        ui.fail("Chọn một tệp WAV hoặc MP4.", "");
                    }
                    Pending::Drop(None) => {}
                }
            }
        }
        theme::flush();
    }
    Ok(())
}

impl Ui {
    fn dispatch(&mut self, msg: &MSG) {
        let window = self.window;
        let tooltip_range = WM_MOUSEFIRST..=WM_MOUSELAST;
        // SAFETY: the message and all controls are live for this synchronous call.
        unsafe {
            if tooltip_range.contains(&msg.message) {
                send(self.tips, TTM_RELAYEVENT, 0, msg as *const MSG as isize);
            }
            if msg.hwnd == window && msg.message == WM_TIMER && msg.wParam.0 == 1 {
                self.tick();
            } else if !(msg.message == WM_KEYDOWN && self.shortcut(msg.wParam.0))
                && !(subtitles::is_open(self.sub) && IsDialogMessageW(self.sub, msg).as_bool())
                && !IsDialogMessageW(window, msg).as_bool()
            {
                let _ = TranslateMessage(msg);
                DispatchMessageW(msg);
            }
        }
    }

    fn initial_tab(&mut self) {
        let tab = if settings::read(settings::TAB) == Some(1) {
            Tab::Live
        } else {
            Tab::File
        };
        self.set_tab(tab);
        // SAFETY: synchronous messages to live controls.
        unsafe {
            send(self.language, CB_SETCURSEL, 0, 0);
        }
    }

    #[cfg(feature = "chat-fixture")]
    fn chat_fixture(&mut self, typical: bool) {
        self.set_tab(Tab::Live);
        self.chat_tab = Tab::Live;
        let count = 5_000;
        let phrases = [
            "Tôi đã kiểm tra số liệu. Mình có thể gửi bản cập nhật trước trưa.",
            "Cần xác nhận lại hai mục trong tài liệu.",
            "Được, tôi sẽ hỏi nhóm phụ trách rồi báo lại ở cuộc họp sau.",
            "Vâng, thống nhất như vậy.",
        ];
        self.cues = (0..count).map(|n| {
                let body = if typical {
                    phrases[(n / 3 % phrases.len() as u64) as usize].to_owned()
                } else if n % 17 == 0 {
                "Một đoạn văn bản dài để thử xuống dòng, đổi kích thước và cuộn theo từng điểm ảnh. ".repeat(30)
            } else {
                format!("Dòng thử số {} · Không mở thiết bị âm thanh.", n+1)
            };
            Cue { start_ms:n*3000, end_ms:n*3000+1000, text: if n%4 >= 2 { format!("Tôi: {body}") } else { body } }
        }).collect();
        self.update_chat(None);
        self.controls();
    }

    fn first_focus(&self) -> HWND {
        if self.tab == Tab::File {
            self.open
        } else {
            self.start
        }
    }
}

unsafe extern "system" fn window_proc(window: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let enqueue = |event| {
        let wake = PENDING.with(|queue| {
            let mut queue = queue.borrow_mut();
            let wake = queue.is_empty();
            queue.push_back(event);
            wake
        });
        if wake {
            // SAFETY: window is live in its procedure; the message carries no borrowed data.
            let _ = unsafe { PostMessageW(Some(window), WAKE, WPARAM(0), LPARAM(0)) };
        }
    };
    // SAFETY: Windows provides valid message-specific parameters. The queue is
    // borrowed only for a push, never across a Win32 call or a Ui action.
    unsafe {
        match msg {
            WAKE => {}
            SUBTITLE_CLOSED => enqueue(Pending::Action(SUBTITLE_CLOSED as usize)),
            WM_ERASEBKGND => {
                chrome::background(window, HDC(wp.0 as _));
                return LRESULT(1);
            }
            WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => {
                let control = lp.0 as usize;
                let (banner, kind) = BANNER.get();
                if control == banner {
                    return theme::ctl_color(HDC(wp.0 as _), kind, kind);
                }
                if let Some((face, text)) = COLORS.with(|c| c.borrow().get(&control).copied()) {
                    return theme::ctl_color(HDC(wp.0 as _), face, text);
                }
            }
            WM_DRAWITEM => {
                let item = &*(lp.0 as *const DRAWITEMSTRUCT);
                if item.CtlType == ODT_BUTTON {
                    chrome::draw(item);
                    return LRESULT(1);
                }
                if item.CtlType == ODT_COMBOBOX {
                    chrome::combo(item);
                    return LRESULT(1);
                }
                return DefWindowProcW(window, msg, wp, lp);
            }
            WM_COMMAND => {
                let id = wp.0 & 0xffff;
                if lp.0 != 0 && (id == SOURCE || id == LANGUAGE) && wp.0 >> 16 == 1 {
                    // The popup commits a selection through the parent, not
                    // necessarily through a key or mouse message on the combo.
                    let _ = InvalidateRect(Some(HWND(lp.0 as _)), None, false);
                }
                if let Some(id) = command(wp.0) {
                    enqueue(Pending::Action(id));
                }
            }
            WM_DROPFILES => {
                enqueue(Pending::Drop(dialogs::dropped(HDROP(wp.0 as _))));
            }
            WM_ENTERSIZEMOVE => SIZING.set(true),
            WM_EXITSIZEMOVE => {
                SIZING.set(false);
                if !LAYOUT_PENDING.replace(true) {
                    enqueue(Pending::Action(WM_SIZE as usize));
                }
            }
            WM_SIZE => {
                // A size/move modal loop can post many events. Keep the old
                // layout until release and only reflow once at the final width.
                if !SIZING.get() && !LAYOUT_PENDING.replace(true) {
                    enqueue(Pending::Action(WM_SIZE as usize));
                }
            }
            WM_CLOSE | WM_SETTINGCHANGE | WM_SYSCOLORCHANGE | WM_DPICHANGED => {
                if msg == WM_DPICHANGED {
                    MIN_TRACK.set((0, 0));
                    let rect = &*(lp.0 as *const RECT);
                    let _ = SetWindowPos(
                        window,
                        None,
                        rect.left,
                        rect.top,
                        rect.right - rect.left,
                        rect.bottom - rect.top,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
                enqueue(Pending::Action(msg as usize));
            }
            WM_GETMINMAXINFO => {
                let info = &mut *(lp.0 as *mut MINMAXINFO);
                let dpi = GetDpiForWindow(window).max(96) as i32;
                let (width, height) = MIN_TRACK.get();
                info.ptMinTrackSize.x = width.max(420 * dpi / 96);
                info.ptMinTrackSize.y = height.max(560 * dpi / 96);
            }
            WM_DESTROY => {
                PENDING.with(|queue| queue.borrow_mut().clear());
                MIN_TRACK.set((0, 0));
                SIZING.set(false);
                LAYOUT_PENDING.set(false);
                PostQuitMessage(0);
            }
            _ => return DefWindowProcW(window, msg, wp, lp),
        }
    }
    LRESULT(0)
}

impl Drop for Ui {
    fn drop(&mut self) {
        if let Some(job) = self.job.take() {
            job.stop.store(true, Ordering::Relaxed);
        }
        subtitles::close(&mut self.sub);
        // SAFETY: the message loop has exited; destroy controls before deleting their font.
        unsafe {
            if IsWindow(Some(self.window)).as_bool() {
                let _ = DestroyWindow(self.window);
            }
            if !self.font.0.is_null() {
                let _ = DeleteObject(self.font.into());
            }
        }
    }
}

fn set(window: HWND, text: &str) {
    let data: Vec<_> = text.encode_utf16().chain(Some(0)).collect();
    // SAFETY: the text buffer is NUL-terminated and lives through the synchronous call.
    unsafe {
        let _ = SetWindowTextW(window, PCWSTR(data.as_ptr()));
    }
}

unsafe fn send(window: HWND, message: u32, w: usize, l: isize) -> LRESULT {
    // SAFETY: callers supply a live window and arguments matching the control message.
    unsafe { SendMessageW(window, message, Some(WPARAM(w)), Some(LPARAM(l))) }
}
