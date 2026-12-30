mod dialogs;
mod layout;
mod session;
mod worker;

use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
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
            CreateFontIndirectW, DeleteObject, UpdateWindow, COLOR_WINDOW, HBRUSH, HFONT,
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
use crate::core::{clock, desktop_srt, desktop_text, desktop_text_suffix, Cue};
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
}
const WAKE: u32 = WM_APP + 1;
const OPEN: usize = 101;
const START: usize = 102;
const STOP: usize = 103;
const COPY: usize = 104;
const TXT: usize = 105;
const SRT: usize = 106;
const DETAILS: usize = 107;
const END: usize = 108;

struct Job {
    inbox: mpsc::Receiver<Event>,
    stop: Arc<AtomicBool>,
    duration: Option<u64>,
    source: Option<PathBuf>,
}

struct Ui {
    window: HWND,
    label: HWND,
    open: HWND,
    language_label: HWND,
    language: HWND,
    start: HWND,
    stop: HWND,
    progress: HWND,
    status: HWND,
    details: HWND,
    error_text: HWND,
    copy: HWND,
    txt: HWND,
    srt: HWND,
    transcript_label: HWND,
    edit: HWND,
    end: HWND,
    font: HFONT,
    font_height: i32,
    text_scale: i32,
    input: Option<PathBuf>,
    source: Option<PathBuf>,
    job: Option<Job>,
    cues: Vec<Cue>,
    unsaved: bool,
    closing: bool,
    error: Option<(String, String)>,
    expanded: bool,
}

pub(super) fn run() -> io::Result<()> {
    start().map_err(io::Error::other)
}

fn start() -> windows::core::Result<()> {
    let class = w!("MeetingTranscriber.FileWindow");
    let title = w!("Meeting Transcriber — Tệp");
    // SAFETY: class fields and control initializers are live for each call; the UI
    // thread owns the parent and all its child windows for the message loop.
    unsafe {
        InitCommonControlsEx(&INITCOMMONCONTROLSEX {
            dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_PROGRESS_CLASS,
        })
        .ok()?;
        let instance = windows::Win32::Foundation::HINSTANCE(
            windows::Win32::System::LibraryLoader::GetModuleHandleW(None)?.0,
        );
        let wc = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            lpszClassName: class,
            hInstance: instance,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hbrBackground: HBRUSH((COLOR_WINDOW.0 + 1) as usize as _),
            ..Default::default()
        };
        if RegisterClassW(&wc) == 0 {
            return Err(windows::core::Error::from_thread());
        }
        let window = CreateWindowExW(
            WS_EX_CONTROLPARENT,
            class,
            title,
            WS_OVERLAPPEDWINDOW,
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
        let _ = ShowWindow(window, SW_SHOW);
        let _ = UpdateWindow(window);
        let _ = SetFocus(Some(ui.open));
        let mut msg = MSG::default();
        loop {
            match GetMessageW(&mut msg, None, 0, 0).0 {
                -1 => return Err(windows::core::Error::from_thread()),
                0 => break,
                _ => {}
            }
            if msg.hwnd == window && msg.message == WM_TIMER && msg.wParam.0 == 1 {
                ui.poll();
            } else if !(msg.message == WM_KEYDOWN && ui.shortcut(msg.wParam.0)
                || IsDialogMessageW(window, &msg).as_bool())
            {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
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
    }
    Ok(())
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
            WM_COMMAND if wp.0 >> 16 == 0 && (OPEN..=END).contains(&(wp.0 & 0xffff)) => {
                enqueue(Pending::Action(wp.0));
            }
            WM_DROPFILES => {
                enqueue(Pending::Drop(dialogs::dropped(HDROP(wp.0 as _))));
            }
            WM_CLOSE | WM_SIZE | WM_SETTINGCHANGE | WM_DPICHANGED => {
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
                PostQuitMessage(0);
            }
            _ => return DefWindowProcW(window, msg, wp, lp),
        }
    }
    LRESULT(0)
}

impl Ui {
    fn new(window: HWND) -> windows::core::Result<Self> {
        let child = |class, title, style, ex, id| {
            // SAFETY: parent is owned by this thread; predefined control classes and titles are static.
            unsafe {
                CreateWindowExW(
                    ex,
                    class,
                    title,
                    WS_CHILD | WS_VISIBLE | style,
                    0,
                    0,
                    0,
                    0,
                    Some(window),
                    Some(HMENU(id as _)),
                    None,
                    None,
                )
            }
        };
        let label = |title, style| {
            child(
                w!("STATIC"),
                title,
                WINDOW_STYLE(style | windows::Win32::System::SystemServices::SS_NOPREFIX.0),
                WINDOW_EX_STYLE(0),
                0,
            )
        };
        let button = |title, id| child(w!("BUTTON"), title, WS_TABSTOP, WINDOW_EX_STYLE(0), id);
        let mut ui = Self {
            window,
            label: label(
                w!("Kéo thả WAV hoặc MP4 vào đây"),
                windows::Win32::System::SystemServices::SS_PATHELLIPSIS.0,
            )?,
            open: button(w!("Chọn tệp… (Ctrl+O)"), OPEN)?,
            language_label: label(w!("Ngôn ngữ"), 0)?,
            language: child(
                w!("COMBOBOX"),
                w!(""),
                WS_TABSTOP | WS_VSCROLL | WINDOW_STYLE(CBS_DROPDOWNLIST as u32),
                WINDOW_EX_STYLE(0),
                109,
            )?,
            start: button(w!("Chép lời"), START)?,
            stop: button(w!("Dừng (Esc)"), STOP)?,
            progress: child(
                PROGRESS_CLASSW,
                w!(""),
                WINDOW_STYLE(0),
                WINDOW_EX_STYLE(0),
                0,
            )?,
            status: label(w!("Chọn tệp để bắt đầu."), 0)?,
            details: button(w!("Chi tiết"), DETAILS)?,
            error_text: child(
                w!("EDIT"),
                w!(""),
                WS_TABSTOP | WS_VSCROLL | WINDOW_STYLE((ES_MULTILINE | ES_READONLY) as u32),
                WS_EX_CLIENTEDGE,
                111,
            )?,
            copy: button(w!("Sao chép"), COPY)?,
            txt: button(w!("Xuất TXT…"), TXT)?,
            srt: button(w!("Xuất SRT…"), SRT)?,
            transcript_label: label(w!("Bản chép · Ctrl+Shift+C / Ctrl+S / Ctrl+Shift+S"), 0)?,
            edit: child(
                w!("EDIT"),
                w!(""),
                WS_TABSTOP
                    | WS_VSCROLL
                    | WINDOW_STYLE((ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL) as u32),
                WS_EX_CLIENTEDGE,
                110,
            )?,
            end: button(w!("Về cuối (End)"), END)?,
            font: HFONT::default(),
            font_height: 0,
            text_scale: 100,
            input: None,
            source: None,
            job: None,
            cues: Vec::new(),
            unsaved: false,
            closing: false,
            error: None,
            expanded: false,
        };
        // SAFETY: all messages are synchronous; string pointers remain valid until return.
        unsafe {
            for language in [w!("Tiếng Việt"), w!("English")] {
                send(ui.language, CB_ADDSTRING, 0, language.0 as isize);
            }
            send(ui.language, CB_SETCURSEL, 0, 0);
            send(ui.edit, EM_SETLIMITTEXT, i32::MAX as usize, 0);
            send(ui.progress, PBM_SETRANGE32, 0, 100);
        }
        ui.layout(true);
        ui.controls();
        Ok(ui)
    }

    fn controls(&self) {
        let running = self.job.is_some();
        // SAFETY: each handle is a live control owned by this UI thread.
        unsafe {
            for control in [self.open, self.language] {
                let _ = EnableWindow(control, !running);
            }
            let _ = EnableWindow(self.start, !running && self.input.is_some());
            let can_stop = self
                .job
                .as_ref()
                .is_some_and(|job| !job.stop.load(Ordering::Relaxed));
            if !can_stop && GetFocus() == self.stop {
                let _ = SetFocus(Some(self.edit));
            }
            let _ = EnableWindow(self.stop, can_stop);
            let _ = EnableWindow(self.copy, unsafe_text_len(self.edit) != 0);
            for control in [self.txt, self.srt] {
                let _ = EnableWindow(control, !running && !self.cues.is_empty());
            }
            let focus = GetFocus();
            if (!self.expanded && focus == self.error_text)
                || (self.error.is_none() && focus == self.details)
            {
                let _ = SetFocus(Some(if self.error.is_some() {
                    self.details
                } else {
                    self.edit
                }));
            }
            let _ = ShowWindow(
                self.error_text,
                if self.expanded { SW_SHOW } else { SW_HIDE },
            );
            let _ = ShowWindow(
                self.details,
                if self.error.is_some() {
                    SW_SHOW
                } else {
                    SW_HIDE
                },
            );
        }
    }

    fn shortcut(&mut self, key: usize) -> bool {
        // SAFETY: reads keyboard state and focus for this UI thread only.
        unsafe {
            let ctrl = GetKeyState(VK_CONTROL.0 as i32) < 0;
            let shift = GetKeyState(VK_SHIFT.0 as i32) < 0;
            if GetKeyState(VK_MENU.0 as i32) < 0 {
                return false;
            }
            let id = match (ctrl, key as u16) {
                (true, 0x4f) => OPEN,
                (true, 0x53) => {
                    if shift {
                        SRT
                    } else {
                        TXT
                    }
                }
                (true, 0x43)
                    if shift
                        || GetFocus() == self.edit
                            && selection(self.edit).0 == selection(self.edit).1 =>
                {
                    COPY
                }
                (true, 0x0d) => START,
                (false, 0x1b) if self.job.is_some() => STOP,
                (false, 0x23) if !shift && GetFocus() == self.edit => END,
                _ => return false,
            };
            self.action(id);
            true
        }
    }

    fn action(&mut self, id: usize) {
        match id {
            OPEN if self.job.is_none() => match dialogs::file(self.window, None) {
                Ok(Some(path)) => self.choose(path),
                Ok(None) => {}
                Err(error) => self.fail("Không mở được hộp thoại chọn tệp.", &error.to_string()),
            },
            START if self.job.is_none() => self.launch(),
            STOP => self.stop(),
            COPY => {
                let text = read_text(self.edit);
                if !text.is_empty() {
                    if let Err(error) = dialogs::copy(self.window, &text) {
                        self.fail("Không sao chép được bản chép.", &error.to_string());
                    }
                }
            }
            TXT | SRT if self.job.is_none() => {
                self.export(id == SRT);
            }
            END => self.scroll_end(),
            DETAILS => {
                self.expanded = !self.expanded;
                self.show_error();
            }
            x if x == WM_CLOSE as usize => self.close(),
            x if x == WM_SIZE as usize => self.layout(false),
            x if x == WM_DPICHANGED as usize || x == WM_SETTINGCHANGE as usize => self.layout(true),
            _ => {}
        }
    }
}

impl Drop for Ui {
    fn drop(&mut self) {
        // SAFETY: the message loop has exited; the parent is destroyed before freeing its font.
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

fn read_text(window: HWND) -> String {
    // SAFETY: the buffer is sized to hold the full control text plus NUL; only this thread edits it.
    unsafe {
        let mut data = vec![0; unsafe_text_len(window) + 1];
        let len = GetWindowTextW(window, &mut data) as usize;
        String::from_utf16_lossy(&data[..len])
    }
}

fn unsafe_text_len(window: HWND) -> usize {
    // SAFETY: callers supply a live control owned by the UI thread.
    unsafe { GetWindowTextLengthW(window) as usize }
}

unsafe fn selection(edit: HWND) -> (u32, u32) {
    let (mut a, mut b) = (0_u32, 0_u32);
    // SAFETY: edit is live and EM_GETSEL writes to two valid u32 outputs synchronously.
    unsafe {
        send(
            edit,
            EM_GETSEL,
            (&mut a as *mut u32) as usize,
            (&mut b as *mut u32) as isize,
        );
    }
    (a, b)
}

unsafe fn send(window: HWND, message: u32, w: usize, l: isize) -> LRESULT {
    // SAFETY: callers supply a live window and arguments matching the control message.
    unsafe { SendMessageW(window, message, Some(WPARAM(w)), Some(LPARAM(l))) }
}
