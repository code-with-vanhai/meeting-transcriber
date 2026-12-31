//! Detached read-only subtitle window: two latest finals plus the partial line.

use std::{cell::Cell, io};

use windows::{
    core::{w, PCWSTR},
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::Gdi::{
            BeginPaint, CreateFontIndirectW, DeleteObject, EndPaint, FillRect, GetTextMetricsW,
            IntersectClipRect, InvalidateRect, MonitorFromPoint, SelectObject, SetBkMode,
            SetTextColor, DT_CALCRECT, DT_CENTER, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER,
            DT_WORDBREAK, HDC, HFONT, MONITOR_DEFAULTTONULL, PAINTSTRUCT, TEXTMETRICW, TRANSPARENT,
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::{HiDpi::*, WindowsAndMessaging::*},
    },
};

use super::{settings, theme::Kind};

const DEFAULT_SIZE: u32 = 20;
const MIN_SIZE: i32 = 12;
const MAX_SIZE: i32 = 36;

struct Sub {
    owner: HWND,
    font: HFONT,
    bold: HFONT,
    italic: HFONT,
    pin: HWND,
    size: i32,
    topmost: bool,
    lines: [String; 2],
    partial: String,
}

thread_local! {
    // Live identity, not a query on a potentially recycled Win32 handle.
    static ACTIVE: Cell<HWND> = const { Cell::new(HWND(std::ptr::null_mut())) };
}

pub(super) fn is_open(window: HWND) -> bool {
    window != HWND::default() && ACTIVE.get() == window
}

pub(super) fn close(window: &mut HWND) {
    let window = std::mem::take(window);
    if is_open(window) {
        // SAFETY: ACTIVE identifies the subtitle window on this UI thread.
        unsafe {
            let _ = DestroyWindow(window);
        }
    }
}

unsafe fn sub(window: HWND) -> *mut Sub {
    // SAFETY: only reads the window slot; callers establish that state is live.
    unsafe { GetWindowLongPtrW(window, GWL_USERDATA) as *mut Sub }
}

pub(super) fn open(owner: HWND, lines: [&str; 2], partial: &str) -> io::Result<HWND> {
    let class = w!("MeetingTranscriber.Subtitles");
    // SAFETY: all pointers outlive CreateWindowExW; the boxed state is adopted
    // by the window procedure on WM_NCCREATE and freed on WM_NCDESTROY.
    unsafe {
        let instance = GetModuleHandleW(None).map_err(io::Error::other)?.into();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            lpszClassName: class,
            hInstance: instance,
            hCursor: LoadCursorW(None, IDC_ARROW).map_err(io::Error::other)?,
            ..Default::default()
        };
        if RegisterClassW(&wc) == 0 {
            let error = windows::core::Error::from_thread();
            if error.code() != windows::Win32::Foundation::ERROR_CLASS_ALREADY_EXISTS.to_hresult() {
                return Err(io::Error::other(error));
            }
        }
        let state = Box::new(Sub {
            owner,
            font: HFONT::default(),
            bold: HFONT::default(),
            italic: HFONT::default(),
            pin: HWND::default(),
            size: settings::read(settings::SUB_SIZE).map_or(DEFAULT_SIZE as i32, |v| {
                v.clamp(MIN_SIZE as u32, MAX_SIZE as u32) as i32
            }),
            topmost: settings::read(settings::SUB_TOPMOST).is_none_or(|v| v != 0),
            lines: [lines[0].into(), lines[1].into()],
            partial: partial.into(),
        });
        let topmost = state.topmost;
        let mut state = Some(state);
        let (x, y, width, height) = placement();
        let window = CreateWindowExW(
            WS_EX_TOOLWINDOW
                | WS_EX_CONTROLPARENT
                | if topmost {
                    WS_EX_TOPMOST
                } else {
                    WS_EX_NOPARENTNOTIFY
                },
            class,
            w!("Phụ đề — Meeting Transcriber"),
            WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_THICKFRAME | WS_CLIPCHILDREN,
            x,
            y,
            width,
            height,
            Some(owner),
            None,
            Some(instance),
            Some((&mut state as *mut Option<Box<Sub>>).cast()),
        )
        .map_err(io::Error::other)?;
        let pin = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("BUTTON"),
            w!("Luôn trên cùng"),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_OWNERDRAW as u32),
            0,
            0,
            0,
            0,
            Some(window),
            Some(HMENU(1 as _)),
            Some(instance),
            None,
        )
        .inspect_err(|_| {
            let _ = DestroyWindow(window);
        })
        .map_err(io::Error::other)?;
        (*sub(window)).pin = pin;
        pin_position(window);
        #[cfg(feature = "chat-fixture")]
        if std::env::var_os("MEETING_TRANSCRIBER_CHAT_FIXTURE").is_some() {
            SetTimer(Some(window), 3, 250, None);
        }
        let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
        Ok(window)
    }
}

/// Restores the saved rectangle when it still lies on a connected monitor,
/// otherwise the bottom-right of the primary work area at the default size.
fn placement() -> (i32, i32, i32, i32) {
    // SAFETY: screen geometry queries only.
    unsafe {
        let dpi = GetDpiForSystem().max(96) as i32;
        let scale = |n: i32| n * dpi / 96;
        let saved = (
            settings::read(settings::SUB_X),
            settings::read(settings::SUB_Y),
            settings::read(settings::SUB_W),
            settings::read(settings::SUB_H),
        );
        if let (Some(x), Some(y), Some(w), Some(h)) = saved {
            let point = POINT {
                x: x as i32,
                y: y as i32,
            };
            if w >= 360 && h >= 120 && !MonitorFromPoint(point, MONITOR_DEFAULTTONULL).is_invalid()
            {
                return (x as i32, y as i32, w as i32, h as i32);
            }
        }
        let mut work = RECT::default();
        let _ = SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some((&mut work as *mut RECT).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        );
        (
            work.right - scale(656),
            work.bottom - scale(184),
            scale(640),
            scale(168),
        )
    }
}

pub(super) fn text(window: HWND, lines: [&str; 2], partial: &str) {
    if !is_open(window) {
        return;
    }
    // SAFETY: window is live; strings are copied out before the next message.
    unsafe {
        let sub = &mut *sub(window);
        sub.lines[0] = lines[0].into();
        sub.lines[1] = lines[1].into();
        if sub.partial != partial {
            sub.partial = partial.into();
        }
        let _ = InvalidateRect(Some(window), None, false);
    }
}

pub(super) fn zoom(window: HWND, delta: i32) {
    if !is_open(window) {
        return;
    }
    // SAFETY: window is live; the font is recreated at the new size.
    unsafe {
        let sub = &mut *sub(window);
        let size = if delta == 0 {
            DEFAULT_SIZE as i32
        } else {
            (sub.size + delta).clamp(MIN_SIZE, MAX_SIZE)
        };
        if size != sub.size {
            sub.size = size;
            settings::write(settings::SUB_SIZE, size as u32);
            rebuild_font(window);
            let _ = InvalidateRect(Some(window), None, true);
        }
    }
}

fn set_topmost(window: HWND, value: bool) {
    if !is_open(window) {
        return;
    }
    // SAFETY: window is live; the flag and the extended style are kept in sync.
    unsafe {
        (*sub(window)).topmost = value;
        settings::write(settings::SUB_TOPMOST, u32::from(value));
        let _ = SetWindowPos(
            window,
            Some(if value { HWND_TOPMOST } else { HWND_NOTOPMOST }),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
        if is_open(window) {
            let _ = InvalidateRect(Some((*sub(window)).pin), None, false);
        }
    }
}

fn save(window: HWND) {
    // SAFETY: WM_DESTROY can still read its own outer rectangle.
    unsafe {
        let mut rect = RECT::default();
        if GetWindowRect(window, &mut rect).is_ok() {
            let store = [
                (settings::SUB_X, rect.left),
                (settings::SUB_Y, rect.top),
                (settings::SUB_W, rect.right - rect.left),
                (settings::SUB_H, rect.bottom - rect.top),
            ];
            for (name, value) in store {
                settings::write(name, value as u32);
            }
        }
    }
}

unsafe fn rebuild_font(window: HWND) {
    // SAFETY: window is live between WM_NCCREATE and WM_NCDESTROY; metrics and
    // font calls only touch this thread's GDI state.
    unsafe {
        let sub = &mut *sub(window);
        let dpi = GetDpiForWindow(window).max(96) as i32;
        let mut metrics = NONCLIENTMETRICSW {
            cbSize: size_of::<NONCLIENTMETRICSW>() as u32,
            ..Default::default()
        };
        if SystemParametersInfoForDpi(
            SPI_GETNONCLIENTMETRICS.0,
            metrics.cbSize,
            Some((&mut metrics as *mut NONCLIENTMETRICSW).cast()),
            0,
            dpi as u32,
        )
        .is_err()
        {
            return;
        }
        let mut logfont = metrics.lfMessageFont;
        logfont.lfHeight = -((sub.size * dpi + 48) / 96);
        let font = CreateFontIndirectW(&logfont);
        if font.0.is_null() {
            return;
        }
        for old in [sub.font, sub.bold, sub.italic] {
            if !old.0.is_null() {
                let _ = DeleteObject(old.into());
            }
        }
        sub.font = font;
        logfont.lfWeight = 600;
        sub.bold = CreateFontIndirectW(&logfont);
        logfont.lfWeight = 400;
        logfont.lfItalic = 1;
        sub.italic = CreateFontIndirectW(&logfont);
    }
}

unsafe fn pin_position(window: HWND) {
    // SAFETY: called on the live subtitle window; there is no child to move during early creation.
    unsafe {
        let pin = (*sub(window)).pin;
        if pin.0.is_null() {
            return;
        }
        let dpi = GetDpiForWindow(window).max(96) as i32;
        let mut rect = RECT::default();
        let _ = GetClientRect(window, &mut rect);
        let size = 28 * dpi / 96;
        let margin = 8 * dpi / 96;
        super::chat_view::place_circle(pin, rect.right - size - margin, margin, size);
    }
}

unsafe fn paint(window: HWND) {
    // SAFETY: window is live; hdc stays valid until EndPaint in this function.
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(window, &mut ps);
        let Some(sub) = sub(window).as_ref() else {
            let _ = EndPaint(window, &ps);
            return;
        };
        let dpi = GetDpiForWindow(window).max(1);
        let inset = 8 * dpi as i32 / 96;
        // SAFETY: hdc is valid until EndPaint; all buffers live until then.
        FillRect(hdc, &ps.rcPaint, super::theme::brush(Kind::Face));
        SetBkMode(hdc, TRANSPARENT);
        let old = SelectObject(hdc, sub.font.into());
        let mut rect = RECT::default();
        let _ = GetClientRect(window, &mut rect);
        rect.left += 2 * inset;
        rect.right -= 6 * inset;
        rect.top += inset;
        rect.bottom -= inset;
        IntersectClipRect(hdc, rect.left, rect.top, rect.right, rect.bottom);
        let wrap = DT_WORDBREAK | DT_NOPREFIX;
        let lines = [
            (sub.lines[0].as_str(), Kind::Dim, sub.font),
            (sub.lines[1].as_str(), Kind::Neutral, sub.bold),
            (sub.partial.as_str(), Kind::Partial, sub.italic),
        ];
        let mut bottom = rect.bottom;
        for (text, kind, font) in lines.into_iter().rev() {
            if text.is_empty() {
                continue;
            }
            if bottom <= rect.top {
                break;
            }
            SelectObject(hdc, font.into());
            SetTextColor(
                hdc,
                windows::Win32::Foundation::COLORREF(super::theme::text_color(kind)),
            );
            let data: Vec<_> = text.encode_utf16().collect();
            let mut measured = RECT {
                top: 0,
                bottom: 0,
                ..rect
            };
            super::chat_view::draw_text(hdc, &data, &mut measured, wrap | DT_CALCRECT);
            let top = bottom - measured.bottom;
            if top < rect.top {
                // Keep wrapping identical, but clip at a full line boundary.
                let mut metrics = TEXTMETRICW::default();
                if !GetTextMetricsW(hdc, &mut metrics).as_bool() || metrics.tmHeight <= 0 {
                    break;
                }
                let visible = (bottom - rect.top) / metrics.tmHeight * metrics.tmHeight;
                if visible == 0 {
                    break;
                }
                IntersectClipRect(hdc, rect.left, bottom - visible, rect.right, bottom);
            }
            super::chat_view::draw_text(
                hdc,
                &data,
                &mut RECT {
                    top,
                    bottom,
                    ..rect
                },
                wrap,
            );
            bottom = top - inset / 2;
        }
        SelectObject(hdc, old);
        let _ = EndPaint(window, &ps);
    }
}

unsafe extern "system" fn window_proc(window: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: each arm validates its own pointers; the boxed state exists from
    // WM_NCCREATE until WM_NCDESTROY and every other message lies in between.
    unsafe {
        match msg {
            WM_NCCREATE => {
                let create = &*(lp.0 as *const CREATESTRUCTW);
                let state = &mut *create.lpCreateParams.cast::<Option<Box<Sub>>>();
                let Some(state) = state.take() else {
                    return LRESULT(0);
                };
                SetWindowLongPtrW(window, GWL_USERDATA, Box::into_raw(state) as isize);
                let handled = DefWindowProcW(window, msg, wp, lp);
                if handled.0 == 0 {
                    return handled;
                }
                ACTIVE.set(window);
                rebuild_font(window);
                LRESULT(1)
            }
            WM_ERASEBKGND => {
                let mut rect = RECT::default();
                let _ = GetClientRect(window, &mut rect);
                FillRect(HDC(wp.0 as _), &rect, super::theme::brush(Kind::Face));
                LRESULT(1)
            }
            WM_PAINT => {
                paint(window);
                LRESULT(0)
            }
            #[cfg(feature = "chat-fixture")]
            WM_TIMER if wp.0 == 3 => {
                let partial = &mut (*sub(window)).partial;
                if partial.len() >= 1600 {
                    partial.clear();
                }
                if partial.is_empty() {
                    partial.push_str("Tôi: ");
                }
                partial.push_str("Câu đang chép tiếp tục dài thêm. ");
                let _ = InvalidateRect(Some(window), None, false);
                LRESULT(0)
            }
            WM_SIZE => {
                pin_position(window);
                LRESULT(0)
            }
            WM_COMMAND if wp.0 == 1 => {
                set_topmost(window, !(*sub(window)).topmost);
                LRESULT(0)
            }
            WM_DRAWITEM if wp.0 == 1 => {
                let item = &*(lp.0 as *const windows::Win32::UI::Controls::DRAWITEMSTRUCT);
                let palette = super::chrome::palette();
                let on = (*sub(window)).topmost;
                let face = if on {
                    palette.soft
                } else {
                    super::theme::face_color(Kind::Face)
                };
                let r = item.rcItem;
                let focused = item.itemState.0 & windows::Win32::UI::Controls::ODS_FOCUS.0 != 0;
                super::chrome::round(
                    item.hDC,
                    r,
                    (r.bottom - r.top) / 2,
                    face,
                    if focused {
                        palette.accent
                    } else {
                        palette.line
                    },
                    if focused { 2 } else { 1 },
                );
                SetBkMode(item.hDC, TRANSPARENT);
                SetTextColor(
                    item.hDC,
                    windows::Win32::Foundation::COLORREF(if on {
                        palette.accent
                    } else {
                        super::theme::text_color(Kind::Dim)
                    }),
                );
                super::chat_view::draw_text(
                    item.hDC,
                    w!("⚑").as_wide(),
                    &mut r.clone(),
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
                LRESULT(1)
            }
            WM_DPICHANGED => {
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
                rebuild_font(window);
                pin_position(window);
                let _ = InvalidateRect(Some(window), None, true);
                LRESULT(0)
            }
            WM_GETMINMAXINFO => {
                let dpi = GetDpiForWindow(window).max(96) as i32;
                let info = &mut *(lp.0 as *mut MINMAXINFO);
                info.ptMinTrackSize.x = 360 * dpi / 96;
                info.ptMinTrackSize.y = 120 * dpi / 96;
                LRESULT(0)
            }
            WM_CONTEXTMENU => {
                let mut point = POINT {
                    x: lp.0 as i16 as i32,
                    y: (lp.0 >> 16) as i16 as i32,
                };
                if point.x == -1 && point.y == -1 {
                    let mut rect = RECT::default();
                    if GetWindowRect(window, &mut rect).is_ok() {
                        point = POINT {
                            x: rect.left + (rect.right - rect.left) / 2,
                            y: rect.top + (rect.bottom - rect.top) / 2,
                        };
                    }
                }
                menu(window, point);
                LRESULT(0)
            }
            WM_DESTROY => {
                save(window);
                let _ = PostMessageW(
                    Some((*sub(window)).owner),
                    super::SUBTITLE_CLOSED,
                    WPARAM(0),
                    LPARAM(0),
                );
                LRESULT(0)
            }
            WM_NCDESTROY => {
                if is_open(window) {
                    ACTIVE.set(HWND::default());
                }
                let state = SetWindowLongPtrW(window, GWL_USERDATA, 0) as *mut Sub;
                if !state.is_null() {
                    let state = Box::from_raw(state);
                    for font in [state.font, state.bold, state.italic] {
                        if !font.0.is_null() {
                            let _ = DeleteObject(font.into());
                        }
                    }
                }
                DefWindowProcW(window, msg, wp, lp)
            }
            _ => DefWindowProcW(window, msg, wp, lp),
        }
    }
}

/// Right-click menu: topmost toggle and subtitle size (keyboard equivalents shown).
unsafe fn menu(window: HWND, at: POINT) {
    // SAFETY: popup menu and cursor queries on this thread; the owner is live.
    unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            return;
        };
        let check = if (*sub(window)).topmost {
            MF_CHECKED
        } else {
            MF_UNCHECKED
        };
        let _ = AppendMenuW(menu, MF_STRING | check, 1, w!("Luôn trên cùng"));
        let _ = AppendMenuW(menu, MF_STRING | MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, 2, w!("Chữ lớn hơn (Ctrl+Plus)"));
        let _ = AppendMenuW(menu, MF_STRING, 3, w!("Chữ nhỏ hơn (Ctrl+Minus)"));
        let _ = AppendMenuW(menu, MF_STRING, 4, w!("Cỡ mặc định (Ctrl+0)"));
        let chosen = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY,
            at.x,
            at.y,
            None,
            window,
            None,
        );
        let _ = DestroyMenu(menu);
        if !is_open(window) {
            return;
        }
        match chosen.0 as u32 {
            1 => set_topmost(window, !(*sub(window)).topmost),
            2 => zoom(window, 1),
            3 => zoom(window, -1),
            4 => zoom(window, 0),
            _ => {}
        }
    }
}
