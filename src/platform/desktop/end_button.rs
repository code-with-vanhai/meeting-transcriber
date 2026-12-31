use super::*;
use windows::Win32::{
    Foundation::POINT,
    Graphics::Gdi::{
        CreateEllipticRgn, CreatePen, Ellipse, GetSysColor, LineTo, MoveToEx, SelectObject,
        SetWindowRgn, COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT, PS_SOLID,
    },
    UI::Shell::{DefSubclassProc, SetWindowSubclass},
};

pub(super) fn install(button: HWND) -> windows::core::Result<()> {
    // SAFETY: The button belongs to this thread; the callback has static lifetime.
    unsafe { SetWindowSubclass(button, Some(subclass), 0, 0) }.ok()
}

unsafe extern "system" fn subclass(
    button: HWND,
    message: u32,
    wp: WPARAM,
    lp: LPARAM,
    _: usize,
    _: usize,
) -> LRESULT {
    // SAFETY: The subclass receives messages for its live button. GDI owns a
    // successfully installed region; otherwise it remains ours to delete.
    unsafe {
        match message {
            WM_SIZE => {
                let mut rect = RECT::default();
                if GetClientRect(button, &mut rect).is_ok() {
                    let region = CreateEllipticRgn(0, 0, rect.right, rect.bottom);
                    if !region.0.is_null() && SetWindowRgn(button, Some(region), true) == 0 {
                        let _ = DeleteObject(region.into());
                    }
                }
            }
            WM_MOUSEMOVE => {
                let mut tracking = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: button,
                    dwHoverTime: 0,
                };
                let _ = TrackMouseEvent(&mut tracking);
                let _ = InvalidateRect(Some(button), None, false);
            }
            WM_MOUSELEAVE => {
                let _ = InvalidateRect(Some(button), None, false);
            }
            _ => {}
        }
        DefSubclassProc(button, message, wp, lp)
    }
}

pub(super) fn draw(item: &DRAWITEMSTRUCT) {
    // SAFETY: WM_DRAWITEM supplies a live DC; selected objects are restored
    // before owned pens are destroyed and system brushes are never deleted.
    unsafe {
        let dc = item.hDC;
        let r = item.rcItem;
        let d = (r.right - r.left).min(r.bottom - r.top);
        if d < 8 {
            return;
        }
        let mut cursor = POINT::default();
        let hot = GetCursorPos(&mut cursor).is_ok() && WindowFromPoint(cursor) == item.hwndItem;
        let pressed = item.itemState.0 & ODS_SELECTED.0 != 0;
        let focused = item.itemState.0 & ODS_FOCUS.0 != 0;
        let color = if pressed || hot {
            GetSysColor(COLOR_HIGHLIGHTTEXT)
        } else {
            theme::text_color(Kind::Neutral)
        };
        let fill = if pressed || hot {
            windows::Win32::Graphics::Gdi::GetSysColorBrush(COLOR_HIGHLIGHT)
        } else {
            theme::brush(Kind::Face)
        };
        let stroke = (d / 20).max(1);
        let pen = CreatePen(
            PS_SOLID,
            stroke,
            windows::Win32::Foundation::COLORREF(color),
        );
        let old_pen = SelectObject(dc, pen.into());
        let old_brush = SelectObject(dc, fill.into());
        let _ = Ellipse(dc, r.left, r.top, r.right, r.bottom);
        if focused {
            let inset = stroke * 2;
            let _ = Ellipse(
                dc,
                r.left + inset,
                r.top + inset,
                r.right - inset,
                r.bottom - inset,
            );
        }
        let x = r.left + d / 2;
        let y = r.top + d / 2 + i32::from(pressed) * stroke;
        let arm = d / 7;
        let _ = MoveToEx(dc, x, y - arm * 2, None);
        let _ = LineTo(dc, x, y + arm);
        let _ = MoveToEx(dc, x - arm, y, None);
        let _ = LineTo(dc, x, y + arm);
        let _ = LineTo(dc, x + arm, y);
        SelectObject(dc, old_brush);
        SelectObject(dc, old_pen);
        let _ = DeleteObject(pen.into());
    }
}
