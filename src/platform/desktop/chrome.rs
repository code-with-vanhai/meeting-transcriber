//! Chat surfaces and native owner-drawn buttons; the BUTTON owns input/focus.
use super::*;
use windows::Win32::{
    Foundation::{COLORREF, POINT},
    Graphics::Gdi::*,
    UI::{
        Input::KeyboardAndMouse::{TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT},
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
    },
};

#[derive(Clone, Copy)]
pub(super) struct Colors {
    pub(super) accent: u32,
    pub(super) line: u32,
    pub(super) soft: u32,
    pub(super) bubble: u32,
    pub(super) hc: bool,
    accent_ink: u32,
    rec: u32,
    disabled: u32,
    disabled_ink: u32,
}

pub(super) fn palette() -> Colors {
    let (dark, hc) = theme::mode();
    if hc {
        // SAFETY: system colour queries pass only constants.
        unsafe {
            let line = GetSysColor(COLOR_WINDOWTEXT);
            let accent = GetSysColor(COLOR_HIGHLIGHT);
            let accent_ink = GetSysColor(COLOR_HIGHLIGHTTEXT);
            Colors {
                accent,
                line,
                soft: GetSysColor(COLOR_WINDOW),
                bubble: GetSysColor(COLOR_WINDOW),
                hc,
                accent_ink,
                rec: accent,
                disabled: GetSysColor(COLOR_BTNFACE),
                disabled_ink: GetSysColor(COLOR_GRAYTEXT),
            }
        }
    } else if dark {
        Colors {
            accent: 0xff835b,
            line: 0x3d332b,
            soft: 0x402b24,
            bubble: 0xea5b2f,
            hc,
            accent_ink: 0x20100b,
            rec: 0x5f5aff,
            disabled: 0x382f27,
            disabled_ink: 0xb4a79a,
        }
    } else {
        Colors {
            accent: 0xea5b2f,
            line: 0xe6dbd3,
            soft: 0xfde7df,
            bubble: 0xea5b2f,
            hc,
            accent_ink: 0xffffff,
            rec: 0x3a2dd9,
            disabled: 0xf8f5f3,
            disabled_ink: 0x79675a,
        }
    }
}

pub(super) fn round(dc: HDC, rect: RECT, radius: i32, face: u32, line: u32, stroke: i32) {
    shape(dc, rect, [radius; 4], face, line, stroke, false);
}

#[allow(clippy::too_many_arguments)]
pub(super) fn bubble(
    dc: HDC,
    rect: RECT,
    radius: i32,
    small: i32,
    face: u32,
    line: u32,
    stroke: i32,
    own: bool,
    dash: bool,
) {
    let mut corners = [radius; 4];
    corners[if own { 2 } else { 3 }] = small;
    shape(dc, rect, corners, face, line, stroke, dash);
}

thread_local! {
    static GDIP: Cell<bool> = const { Cell::new(false) };
    static UI_STATE: Cell<PaintState> = const { Cell::new(PaintState { live: false, checked: false, bands: (0,0), card: None, banner: None }) };
}

#[derive(Clone, Copy)]
struct PaintState {
    live: bool,
    checked: bool,
    bands: (i32, i32),
    card: Option<RECT>,
    banner: Option<(RECT, Kind)>,
}

pub(super) fn state(
    live: bool,
    checked: bool,
    bands: (i32, i32),
    card: Option<RECT>,
    banner: Option<(RECT, Kind)>,
) {
    UI_STATE.set(PaintState {
        live,
        checked,
        bands,
        card,
        banner,
    });
}

pub(super) fn background(hwnd: HWND, dc: HDC) {
    // SAFETY: hwnd and dc are the current erase target; all rectangles are local.
    unsafe {
        let mut rect = RECT::default();
        let _ = GetClientRect(hwnd, &mut rect);
        let state = UI_STATE.get();
        let (header, bar) = state.bands;
        FillRect(dc, &rect, theme::brush(Kind::Window));
        let panel = theme::brush(Kind::Face);
        FillRect(
            dc,
            &RECT {
                bottom: header,
                ..rect
            },
            panel,
        );
        FillRect(
            dc,
            &RECT {
                top: bar.max(header),
                ..rect
            },
            panel,
        );
        let colors = palette();
        let line = CreateSolidBrush(COLORREF(colors.line));
        let dpi = GetDpiForWindow(hwnd) as i32;
        let border = (dpi / 96).max(1);
        FillRect(
            dc,
            &RECT {
                top: header - border,
                bottom: header,
                ..rect
            },
            line,
        );
        FillRect(
            dc,
            &RECT {
                top: bar,
                bottom: bar + border,
                ..rect
            },
            line,
        );
        let _ = DeleteObject(line.into());
        for (rect, kind) in state
            .card
            .map(|rect| (rect, Kind::Card))
            .into_iter()
            .chain(state.banner)
        {
            let edge = if colors.hc {
                colors.line
            } else {
                match (theme::mode().0, kind) {
                    (false, Kind::Warning) => 0x8ad4f0,
                    (false, Kind::Error) => 0xbdb7f3,
                    (false, Kind::Success) => 0xb1d8a9,
                    _ => colors.line,
                }
            };
            round(
                dc,
                rect,
                10 * dpi / 96,
                theme::face_color(kind),
                edge,
                border,
            );
        }
    }
}

fn shape(dc: HDC, rect: RECT, corners: [i32; 4], face: u32, line: u32, stroke: i32, dash: bool) {
    if rect.right <= rect.left || rect.bottom <= rect.top {
        return;
    }
    if GDIP.get() && aa_shape(dc, rect, corners, face, line, stroke, dash) {
        return;
    }
    // SAFETY: the live DC restores its prior brush and pen before owned objects are freed.
    unsafe {
        let brush = CreateSolidBrush(COLORREF(face));
        let pen = CreatePen(
            if dash { PS_DASH } else { PS_SOLID },
            stroke,
            COLORREF(line),
        );
        let ob = SelectObject(dc, brush.into());
        let op = SelectObject(dc, pen.into());
        let r = corners[0] * 2;
        let _ = RoundRect(dc, rect.left, rect.top, rect.right, rect.bottom, r, r);
        SelectObject(dc, op);
        SelectObject(dc, ob);
        let _ = DeleteObject(pen.into());
        let _ = DeleteObject(brush.into());
    }
}

type Gp = *mut std::ffi::c_void;
#[repr(C)]
struct Startup {
    version: u32,
    debug: usize,
    no_background: i32,
    no_codecs: i32,
}
#[link(name = "gdiplus")]
extern "system" {
    fn GdiplusStartup(token: *mut usize, input: *const Startup, output: Gp) -> i32;
    fn GdiplusShutdown(token: usize);
    fn GdipCreateFromHDC(dc: HDC, out: *mut Gp) -> i32;
    fn GdipDeleteGraphics(graphics: Gp) -> i32;
    fn GdipSetSmoothingMode(graphics: Gp, mode: i32) -> i32;
    fn GdipCreatePath(mode: i32, out: *mut Gp) -> i32;
    fn GdipDeletePath(path: Gp) -> i32;
    fn GdipAddPathArc(path: Gp, x: f32, y: f32, w: f32, h: f32, start: f32, sweep: f32) -> i32;
    fn GdipClosePathFigure(path: Gp) -> i32;
    fn GdipCreateSolidFill(argb: u32, out: *mut Gp) -> i32;
    fn GdipDeleteBrush(brush: Gp) -> i32;
    fn GdipFillPath(graphics: Gp, brush: Gp, path: Gp) -> i32;
    fn GdipCreatePen1(argb: u32, width: f32, unit: i32, out: *mut Gp) -> i32;
    fn GdipSetPenDashStyle(pen: Gp, dash: i32) -> i32;
    fn GdipDrawPath(graphics: Gp, pen: Gp, path: Gp) -> i32;
    fn GdipDeletePen(pen: Gp) -> i32;
}

pub(super) struct Graphics(usize);
impl Graphics {
    pub(super) fn start() -> Self {
        let mut token = 0;
        // SAFETY: startup takes the versioned input and writes one token; output is optional in this mode.
        unsafe {
            GDIP.set(
                GdiplusStartup(
                    &mut token,
                    &Startup {
                        version: 1,
                        debug: 0,
                        no_background: 0,
                        no_codecs: 1,
                    },
                    std::ptr::null_mut(),
                ) == 0,
            );
        }
        Self(token)
    }
}
impl Drop for Graphics {
    fn drop(&mut self) {
        GDIP.set(false);
        if self.0 != 0 {
            // SAFETY: this is the successful startup token and all user windows have been destroyed.
            unsafe {
                GdiplusShutdown(self.0);
            }
        }
    }
}

fn aa_shape(
    dc: HDC,
    rect: RECT,
    radii: [i32; 4],
    face: u32,
    line: u32,
    stroke: i32,
    dash: bool,
) -> bool {
    let argb = |c: u32| 0xff000000 | ((c & 255) << 16) | (c & 0xff00) | ((c >> 16) & 255);
    // SAFETY: each non-null GDI+ object is used only after successful creation and disposed before returning.
    unsafe {
        let mut graphics = std::ptr::null_mut();
        if GdipCreateFromHDC(dc, &mut graphics) != 0 {
            return false;
        }
        let mut path = std::ptr::null_mut();
        if GdipCreatePath(0, &mut path) != 0 {
            GdipDeleteGraphics(graphics);
            return false;
        }
        GdipSetSmoothingMode(graphics, 4);
        let inset = stroke as f32 / 2.0;
        let left = rect.left as f32 + inset;
        let top = rect.top as f32 + inset;
        let right = rect.right as f32 - inset;
        let bottom = rect.bottom as f32 - inset;
        let max = ((right - left).min(bottom - top) / 2.0).max(0.5);
        let r = radii.map(|n| (n as f32).clamp(0.5, max));
        for (x, y, r, start) in [
            (left, top, r[0], 180.),
            (right - 2. * r[1], top, r[1], 270.),
            (right - 2. * r[2], bottom - 2. * r[2], r[2], 0.),
            (left, bottom - 2. * r[3], r[3], 90.),
        ] {
            GdipAddPathArc(path, x, y, 2. * r, 2. * r, start, 90.);
        }
        GdipClosePathFigure(path);
        let mut brush = std::ptr::null_mut();
        let painted = GdipCreateSolidFill(argb(face), &mut brush) == 0;
        if painted {
            GdipFillPath(graphics, brush, path);
            GdipDeleteBrush(brush);
        }
        if face != line || dash {
            let mut pen = std::ptr::null_mut();
            if GdipCreatePen1(argb(line), stroke as f32, 2, &mut pen) == 0 {
                if dash {
                    GdipSetPenDashStyle(pen, 1);
                }
                GdipDrawPath(graphics, pen, path);
                GdipDeletePen(pen);
            }
        }
        GdipDeletePath(path);
        GdipDeleteGraphics(graphics);
        painted
    }
}

pub(super) fn install(hwnd: HWND) -> windows::core::Result<()> {
    // SAFETY: the button belongs to this thread; the callback has no borrowed state.
    unsafe { SetWindowSubclass(hwnd, Some(hover), 1, 0).ok() }
}

unsafe extern "system" fn hover(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    _id: usize,
    inside: usize,
) -> LRESULT {
    // SAFETY: Win32 supplies the live subclass target; mouse tracking uses a stack buffer.
    unsafe {
        if msg == WM_MOUSEMOVE && inside == 0 {
            let _ = SetWindowSubclass(hwnd, Some(hover), 1, 1);
            let _ = TrackMouseEvent(&mut TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: hwnd,
                dwHoverTime: 0,
            });
            let _ = InvalidateRect(Some(hwnd), None, false);
        } else if msg == 0x02a3 {
            let _ = SetWindowSubclass(hwnd, Some(hover), 1, 0);
            let _ = InvalidateRect(Some(hwnd), None, false);
        } else if msg == WM_NCDESTROY {
            let _ = RemoveWindowSubclass(hwnd, Some(hover), 1);
        }
        DefSubclassProc(hwnd, msg, wp, lp)
    }
}

pub(super) fn install_combo(hwnd: HWND) -> windows::core::Result<()> {
    // SAFETY: the combo belongs to this thread; the callback owns no borrowed state.
    unsafe { SetWindowSubclass(hwnd, Some(combo_proc), 1, 0).ok() }
}

unsafe extern "system" fn combo_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    _: usize,
    _: usize,
) -> LRESULT {
    // SAFETY: this subclass owns painting only. The native combo still owns
    // focus, input, accessibility, selection, and the separate popup window.
    unsafe {
        match msg {
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut ps);
                paint_combo(hwnd, dc);
                let _ = EndPaint(hwnd, &ps);
                return LRESULT(0);
            }
            WM_PRINT | WM_PRINTCLIENT => {
                paint_combo(hwnd, HDC(wp.0 as _));
                return LRESULT(0);
            }
            WM_NCPAINT => return LRESULT(0),
            WM_ERASEBKGND => return LRESULT(1),
            WM_NCDESTROY => {
                let _ = RemoveWindowSubclass(hwnd, Some(combo_proc), 1);
            }
            _ => {}
        }
        let result = DefSubclassProc(hwnd, msg, wp, lp);
        if matches!(
            msg,
            WM_SETFOCUS
                | WM_KILLFOCUS
                | WM_ENABLE
                | CB_SETCURSEL
                | CB_RESETCONTENT
                | CB_SHOWDROPDOWN
                | WM_KEYDOWN
                | WM_LBUTTONUP
        ) {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
        result
    }
}

unsafe fn paint_combo(hwnd: HWND, dc: HDC) {
    // SAFETY: the combo and paint DC are live, and its selected text is read
    // synchronously under the same UI thread that manages the items.
    unsafe {
        let mut rect = RECT::default();
        let _ = GetClientRect(hwnd, &mut rect);
        let d = |n| n * GetDpiForWindow(hwnd).max(96) as i32 / 96;
        let p = palette();
        let enabled = IsWindowEnabled(hwnd).as_bool();
        let focused = GetFocus() == hwnd;
        let face = if enabled {
            theme::face_color(Kind::Face)
        } else {
            p.disabled
        };
        let ink = if enabled {
            theme::text_color(Kind::Neutral)
        } else {
            p.disabled_ink
        };
        FillRect(dc, &rect, theme::brush(Kind::Face));
        let pen = d(if focused || p.hc { 2 } else { 1 }).max(1);
        round(
            dc,
            rect,
            rect.bottom / 2,
            face,
            if focused { p.accent } else { p.line },
            pen,
        );
        let x = rect.right - d(14);
        let y = rect.bottom / 2;
        let arrow = [
            POINT {
                x: x - d(4),
                y: y - d(2),
            },
            POINT { x, y: y + d(2) },
            POINT {
                x: x + d(4),
                y: y - d(2),
            },
        ];
        stroke(dc, &arrow, d(2).max(1), ink);
        let selected = send(hwnd, CB_GETCURSEL, 0, 0).0;
        if selected < 0 {
            return;
        }
        let font = HFONT(send(hwnd, WM_GETFONT, 0, 0).0 as _);
        let old = SelectObject(dc, font.into());
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, COLORREF(ink));
        rect.left += d(12);
        rect.right -= d(25);
        combo_text(hwnd, dc, selected as usize, &mut rect);
        SelectObject(dc, old);
    }
}

pub(super) fn combo(item: &DRAWITEMSTRUCT) {
    if item.itemState.0 & ODS_COMBOBOXEDIT.0 != 0 {
        return;
    }
    // SAFETY: DRAWITEM supplies the live popup DC and owning combo.
    unsafe {
        let selected = item.itemState.0 & ODS_SELECTED.0 != 0;
        let dc = item.hDC;
        let mut area = item.rcItem;
        FillRect(
            dc,
            &area,
            if selected {
                GetSysColorBrush(COLOR_HIGHLIGHT)
            } else {
                theme::brush(Kind::Face)
            },
        );
        if item.itemID == u32::MAX {
            return;
        }
        area.left += 8 * GetDpiForWindow(item.hwndItem) as i32 / 96;
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(
            dc,
            COLORREF(if selected {
                GetSysColor(COLOR_HIGHLIGHTTEXT)
            } else {
                theme::text_color(Kind::Neutral)
            }),
        );
        combo_text(item.hwndItem, dc, item.itemID as usize, &mut area);
    }
}

unsafe fn combo_text(hwnd: HWND, dc: HDC, index: usize, area: &mut RECT) {
    // SAFETY: synchronous requests on a live native combo; the item cannot
    // change between the length query and copy on this thread.
    unsafe {
        let len = send(hwnd, CB_GETLBTEXTLEN, index, 0).0;
        if len <= 0 {
            return;
        }
        let mut text = vec![0u16; len as usize + 1];
        let copied = send(hwnd, CB_GETLBTEXT, index, text.as_mut_ptr() as isize).0;
        if copied > 0 {
            chat_view::draw_text(
                dc,
                &text[..copied as usize],
                area,
                DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX,
            );
        }
    }
}

fn stroke(dc: HDC, points: &[POINT], width: i32, color: u32) {
    // SAFETY: the points are live for the call; the owned pen is deselected before deletion.
    unsafe {
        let pen = CreatePen(PS_SOLID, width, COLORREF(color));
        let old = SelectObject(dc, pen.into());
        let _ = Polyline(dc, points);
        SelectObject(dc, old);
        let _ = DeleteObject(pen.into());
    }
}

pub(super) fn draw(item: &DRAWITEMSTRUCT) {
    // SAFETY: DRAWITEM supplies live handles; WM_GETFONT and control text queries are synchronous.
    unsafe {
        let dc = item.hDC;
        let rect = item.rcItem;
        let p = palette();
        let state = UI_STATE.get();
        let id = item.CtlID as usize;
        let dpi = GetDpiForWindow(item.hwndItem).max(96) as i32;
        let d = |n| n * dpi / 96;
        let normal = theme::face_color(Kind::Face);
        let mut point = POINT::default();
        let hovering = GetCursorPos(&mut point).is_ok()
            && ScreenToClient(item.hwndItem, &mut point).as_bool()
            && point.x >= rect.left
            && point.x < rect.right
            && point.y >= rect.top
            && point.y < rect.bottom;
        let disabled = item.itemState.0 & ODS_DISABLED.0 != 0;
        let pressed = item.itemState.0 & ODS_SELECTED.0 != 0;
        let focused = item.itemState.0 & ODS_FOCUS.0 != 0;
        let tab = id == TABS_FILE || id == TABS_LIVE;
        let active = tab && (id == TABS_LIVE) == state.live;
        let primary = id == START || id == STOP || active;
        let mut face = if disabled {
            p.disabled
        } else if primary {
            if id == STOP {
                p.rec
            } else {
                p.accent
            }
        } else if id == RECORD && state.checked {
            p.soft
        } else {
            normal
        };
        let ink = if disabled {
            p.disabled_ink
        } else if primary {
            if id == STOP && !p.hc {
                0xffffff
            } else {
                p.accent_ink
            }
        } else {
            theme::text_color(Kind::Neutral)
        };
        if !disabled && !p.hc && (pressed || hovering) {
            face = if !primary {
                p.soft
            } else {
                ((face & 0xfefefe) >> 1)
                    + ((face & 0xfcfcfc) >> 2)
                    + if pressed { 0 } else { (face & 0xf8f8f8) >> 3 }
            };
        }
        if id != END {
            FillRect(dc, &rect, theme::brush(Kind::Face));
        }
        let radius = if tab {
            d(8)
        } else if id == RECORD {
            d(10)
        } else {
            (rect.bottom - rect.top) / 2
        };
        let inset = if focused {
            d(3)
        } else if id == END {
            0
        } else {
            1
        };
        let body = RECT {
            left: rect.left + inset,
            right: rect.right - inset,
            top: rect.top + inset,
            bottom: rect.bottom - inset,
        };
        if focused {
            round(dc, rect, radius, normal, p.accent, d(2));
        }
        round(
            dc,
            body,
            radius,
            face,
            if p.hc || !primary && !active {
                p.line
            } else {
                face
            },
            d(if p.hc { 2 } else { 1 }),
        );
        let font = HFONT(send(item.hwndItem, WM_GETFONT, 0, 0).0 as _);
        let old = SelectObject(dc, font.into());
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, COLORREF(ink));
        let mut data = [0u16; 160];
        let n = GetWindowTextW(item.hwndItem, &mut data).max(0) as usize;
        let mut body = body;
        if id == RECORD {
            body.left += d(32);
            let top = body.top + d(8);
            let box_rect = RECT {
                left: d(10),
                right: d(28),
                top,
                bottom: top + d(18),
            };
            round(
                dc,
                box_rect,
                d(4),
                if state.checked { p.accent } else { normal },
                p.line,
                d(1),
            );
            if state.checked {
                SetTextColor(dc, COLORREF(p.accent_ink));
                chat_view::draw_text(
                    dc,
                    w!("✓").as_wide(),
                    &mut box_rect.clone(),
                    DT_SINGLELINE | DT_CENTER | DT_VCENTER | DT_NOPREFIX,
                );
                SetTextColor(dc, COLORREF(ink));
            }
            let mut title = RECT {
                top: top - d(2),
                bottom: top + d(17),
                ..body
            };
            chat_view::draw_text(dc, &data[..n], &mut title, DT_SINGLELINE | DT_NOPREFIX);
            let hint = if state.checked {
                w!("Lưu âm thanh máy tính và micro vào một tệp. Trong Teams Desktop, chỉ ghi micro khi xác nhận mic đang bật.")
            } else {
                w!("Không lưu âm thanh. Micro sẽ không được mở.")
            };
            SetTextColor(dc, COLORREF(theme::text_color(Kind::Dim)));
            body.top = title.bottom + d(1);
            body.right -= d(8);
            chat_view::draw_text(dc, hint.as_wide(), &mut body, DT_NOPREFIX | DT_WORDBREAK);
        } else if id == REFRESH {
            let x = (body.left + body.right) / 2;
            let y = (body.top + body.bottom) / 2;
            let point = |(dx, dy)| POINT {
                x: x + d(dx),
                y: y + d(dy),
            };
            let head = [(6, -7), (6, -3), (2, -3)].map(point);
            let loop_points = [
                (6, -3),
                (3, -6),
                (-2, -7),
                (-6, -4),
                (-7, 0),
                (-6, 4),
                (-2, 7),
                (2, 7),
                (6, 4),
            ]
            .map(point);
            stroke(dc, &loop_points, d(2).max(1), ink);
            stroke(dc, &head, d(2).max(1), ink);
        } else if id == END {
            icon(
                dc,
                id,
                (body.left + body.right) / 2,
                (body.top + body.bottom) / 2,
                d(1).max(1),
                p.accent,
            );
        } else {
            let mut extent = windows::Win32::Foundation::SIZE::default();
            let layout_icon = matches!(id, COPY | TXT | SRT | SUBTITLES)
                && GetParent(item.hwndItem).is_ok_and(|parent| {
                    let mut rect = RECT::default();
                    GetClientRect(parent, &mut rect).is_ok() && rect.right >= d(440)
                })
                && GetTextExtentPoint32W(dc, &data[..n], &mut extent).as_bool()
                && extent.cx + d(22) <= body.right - body.left;
            if layout_icon {
                let x = (body.left + body.right - extent.cx - d(20)) / 2;
                icon(
                    dc,
                    id,
                    x + d(7),
                    (body.top + body.bottom) / 2,
                    d(1).max(1),
                    ink,
                );
                body.left = x + d(20);
            }
            chat_view::draw_text(
                dc,
                &data[..n],
                &mut body,
                DT_SINGLELINE
                    | DT_VCENTER
                    | DT_NOPREFIX
                    | if layout_icon { DT_LEFT } else { DT_CENTER },
            );
        }
        SelectObject(dc, old);
    }
}

fn icon(dc: HDC, id: usize, x: i32, y: i32, s: i32, color: u32) {
    // SAFETY: the paint DC stays live and the temporary pen is deselected before deletion.
    unsafe {
        let pen = CreatePen(PS_SOLID, s, COLORREF(color));
        let old = SelectObject(dc, pen.into());
        let poly = |offsets: &[(i32, i32)]| {
            let mut points = [POINT::default(); 8];
            for (out, &(dx, dy)) in points.iter_mut().zip(offsets) {
                *out = POINT {
                    x: x + s * dx,
                    y: y + s * dy,
                };
            }
            let _ = Polyline(dc, &points[..offsets.len()]);
        };
        match id {
            END | TXT | SRT => {
                poly(&[(0, -6), (0, 4)]);
                poly(&[(-4, 0), (0, 4), (4, 0)]);
                if id != END {
                    poly(&[(-6, 4), (-6, 6), (6, 6), (6, 4)]);
                }
            }
            COPY => {
                poly(&[(-3, -4), (5, -4), (5, 6), (-3, 6), (-3, -4)]);
                poly(&[(-5, 3), (-5, -6), (3, -6)]);
            }
            SUBTITLES => {
                poly(&[(-6, -4), (6, -4), (6, 4), (-6, 4), (-6, -4)]);
                poly(&[(-4, 1), (-1, 1)]);
                poly(&[(1, 1), (4, 1)]);
            }
            _ => {}
        }
        SelectObject(dc, old);
        let _ = DeleteObject(pen.into());
    }
}
