use windows::Win32::{
    Foundation::{COLORREF, HWND, RECT},
    Graphics::Gdi::*,
    UI::{HiDpi::GetDpiForWindow, WindowsAndMessaging::GetClientRect},
};

use super::sub;
use crate::platform::desktop::{
    chat_view::draw_text,
    theme::{self, Kind},
};

pub(super) unsafe fn paint(window: HWND) {
    // SAFETY: called during WM_PAINT; the paint DC is paired with EndPaint.
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let target = BeginPaint(window, &mut ps);
        render(window, target, Some(ps.rcPaint));
        let _ = EndPaint(window, &ps);
    }
}

pub(super) unsafe fn render(window: HWND, target: HDC, dirty: Option<RECT>) {
    // SAFETY: target is supplied by WM_PAINT/WM_PRINTCLIENT, after any reentrant BeginPaint.
    unsafe {
        let mut rect = RECT::default();
        let _ = GetClientRect(window, &mut rect);
        if rect.right <= 0 || rect.bottom <= 0 || target.0.is_null() {
            return;
        }
        let Some(sub) = sub(window).as_mut() else {
            return;
        };
        let dirty = dirty.unwrap_or(rect);
        let dc = sub.buffer.ensure(target, rect.right, rect.bottom);
        // Restore clipping and selected objects even when drawing directly to a paint DC.
        let saved = SaveDC(dc);
        if saved == 0 {
            return;
        }
        FillRect(dc, &dirty, theme::brush(Kind::Face));
        SetBkMode(dc, TRANSPARENT);
        let inset = 8 * GetDpiForWindow(window).max(1) as i32 / 96;
        rect.left += 2 * inset;
        rect.right -= 6 * inset;
        rect.top += inset;
        rect.bottom -= inset;
        IntersectClipRect(dc, rect.left, rect.top, rect.right, rect.bottom);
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
            SelectObject(dc, font.into());
            SetTextColor(dc, COLORREF(theme::text_color(kind)));
            let data: Vec<_> = text.encode_utf16().collect();
            let mut measured = RECT {
                top: 0,
                bottom: 0,
                ..rect
            };
            draw_text(dc, &data, &mut measured, wrap | DT_CALCRECT);
            let top = bottom - measured.bottom;
            if top < rect.top {
                // Keep wrapping identical, but clip at a full line boundary.
                let mut metrics = TEXTMETRICW::default();
                if !GetTextMetricsW(dc, &mut metrics).as_bool() || metrics.tmHeight <= 0 {
                    break;
                }
                let visible = (bottom - rect.top) / metrics.tmHeight * metrics.tmHeight;
                if visible == 0 {
                    break;
                }
                IntersectClipRect(dc, rect.left, bottom - visible, rect.right, bottom);
            }
            draw_text(
                dc,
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
        let _ = RestoreDC(dc, saved);
        sub.buffer.present(target, dc, dirty);
    }
}
