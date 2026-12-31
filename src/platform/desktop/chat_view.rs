//! Pixel-scrolled owner-drawn transcript. Window state is UI-thread only.
use std::ops::Range;
use windows::Win32::{
    Foundation::{POINT, SIZE},
    Graphics::Gdi::*,
};

use super::*;
use crate::core::chat::{self, Source};

const CLASS: PCWSTR = w!("MeetingTranscriber.TranscriptView");
const WRAP: DRAW_TEXT_FORMAT = DRAW_TEXT_FORMAT(DT_WORDBREAK.0 | DT_NOPREFIX.0 | DT_EDITCONTROL.0);

struct Line {
    text: Vec<u16>,
    time: Vec<u16>,
    start: u64,
    cue: Option<usize>,
    height: i32,
}

struct Run {
    measured: bool,
    source: Source,
    lines: Vec<Line>,
    height: i32,
}

#[derive(Default)]
struct Buffer {
    dc: HDC,
    image: HBITMAP,
    original: HGDIOBJ,
    size: (i32, i32),
}

impl Buffer {
    unsafe fn ensure(&mut self, target: HDC, width: i32, height: i32) -> HDC {
        // SAFETY: target belongs to the current paint; the buffer exclusively owns its DC and bitmap.
        unsafe {
            if self.size != (width, height) {
                *self = Self::default();
                self.dc = CreateCompatibleDC(Some(target));
                self.image = CreateCompatibleBitmap(target, width, height);
                if !self.dc.0.is_null() && !self.image.0.is_null() {
                    self.original = SelectObject(self.dc, self.image.into());
                    self.size = (width, height);
                }
            }
            if self.size == (width, height) {
                self.dc
            } else {
                target
            }
        }
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        // SAFETY: the DC is exclusively owned; restore its stock bitmap before deleting ours.
        unsafe {
            if !self.dc.0.is_null() {
                if !self.original.0.is_null() {
                    SelectObject(self.dc, self.original);
                }
                let _ = DeleteDC(self.dc);
            }
            if !self.image.0.is_null() {
                let _ = DeleteObject(self.image.into());
            }
        }
    }
}

#[derive(Default)]
struct View {
    runs: Vec<Run>,
    ends: Vec<i32>,
    committed: usize,
    y: i32,
    following: bool,
    width: i32,
    height: i32,
    dpi: i32,
    font: HFONT,
    italic: HFONT,
    bold: HFONT,
    line_height: i32,
    focus: Option<usize>,
    selection: Option<(usize, usize)>,
    wheel: i32,
    empty: (&'static str, &'static str),
    buffer: Buffer,
    pending: Option<usize>,
    #[cfg(feature = "chat-fixture")]
    resize_log: Option<std::fs::File>,
}

impl Drop for View {
    fn drop(&mut self) {
        // SAFETY: these derived fonts are owned by View and no paint is active at destruction.
        unsafe {
            for font in [self.italic, self.bold] {
                if !font.0.is_null() {
                    let _ = DeleteObject(font.into());
                }
            }
        }
    }
}

impl View {
    fn d(&self, n: i32) -> i32 {
        n * self.dpi / 96
    }
    fn bubble_width(&self) -> i32 {
        ((self.width - self.d(24)) * 82 / 100).max(1)
    }
    fn time_width(&self) -> i32 {
        self.d(52).max(self.line_height * 3)
    }
    fn text_width(&self) -> i32 {
        (self.bubble_width() - self.d(32) - self.time_width()).max(1)
    }
    fn max_y(&self) -> i32 {
        (self.ends.last().copied().unwrap_or(0) - self.height).max(0)
    }
    fn anchor(&self) -> (usize, i32) {
        let row = chat::row_at(&self.ends, self.y);
        (row, self.y - chat::top(&self.ends, row))
    }
    fn restore(&mut self, (row, offset): (usize, i32)) {
        self.y = chat::restore(&self.ends, row, offset, self.height, self.following);
    }

    fn last_height(&mut self) {
        let n = self.runs.len() - 1;
        let label = self.line_height + self.d(17);
        let gap = self.d(4);
        let tail_gap = self.d(12);
        let run = &mut self.runs[n];
        run.height = label
            + run.lines.iter().map(|l| l.height).sum::<i32>()
            + gap * (run.lines.len() as i32 - 1);
        if run.source == Source::Event {
            run.height = label;
        }
        let end = chat::top(&self.ends, n) + run.height + tail_gap;
        if self.ends.len() == n {
            self.ends.push(end);
        } else {
            self.ends[n] = end;
        }
    }

    fn remove_provisional(&mut self) {
        while let Some(run) = self
            .runs
            .last_mut()
            .filter(|run| run.source != Source::Event)
        {
            let len = run.lines.len();
            while run.lines.last().is_some_and(|line| line.cue.is_none()) {
                run.lines.pop();
            }
            if len == run.lines.len() {
                break;
            }
            if run.lines.is_empty() {
                self.runs.pop();
                self.ends.pop();
            } else {
                self.last_height();
                break;
            }
        }
    }

    fn push(
        &mut self,
        dc: HDC,
        source: Source,
        start: u64,
        text: &str,
        cue: Option<usize>,
        defer: bool,
    ) {
        let text: Vec<_> = text.encode_utf16().collect();
        let height = if source == Source::Event || defer {
            self.line_height
        } else {
            measure(dc, &text, self.text_width(), self.font, self.italic).max(self.line_height)
        };
        let time = if source == Source::Event {
            Vec::new()
        } else {
            clock(start).encode_utf16().collect()
        };
        let line = Line {
            text,
            time,
            start,
            cue,
            height,
        };
        let gap = self.d(4);
        if let Some(run) = self.runs.last_mut().filter(|run| {
            chat::joins(
                run.source,
                source,
                run.lines[run.lines.len() - 1].start,
                start,
                run.height + gap + height,
                240 * self.dpi / 96,
            )
        }) {
            run.lines.push(line);
            run.measured &= !defer;
        } else {
            self.runs.push(Run {
                measured: !defer,
                source,
                lines: vec![line],
                height: 0,
            });
        }
        self.last_height();
        if defer {
            let row = self.runs.len() - 1;
            self.pending = Some(self.pending.map_or(row, |old| old.min(row)));
        }
    }

    fn selected(&self) -> Option<Range<usize>> {
        let (a, b) = self.selection?;
        let runs = self.runs.get(a.min(b)..=a.max(b))?;
        let start = runs.iter().flat_map(|r| &r.lines).find_map(|l| l.cue)?;
        let end = runs
            .iter()
            .rev()
            .flat_map(|r| r.lines.iter().rev())
            .find_map(|l| l.cue)?
            + 1;
        Some(start..end)
    }

    fn choose(&mut self, row: usize, extend: bool) {
        if row >= self.runs.len() {
            return;
        }
        let start = if extend {
            self.selection.map(|s| s.0).or(self.focus).unwrap_or(row)
        } else {
            row
        };
        self.focus = Some(row);
        self.selection = Some((start, row));
    }

    fn scroll(&mut self, y: i32) {
        self.y = y.clamp(0, self.max_y());
        self.following = self.max_y() - self.y <= self.d(8);
    }
}

pub(super) fn create(parent: HWND) -> windows::core::Result<HWND> {
    // SAFETY: register and create the child on its parent's UI thread with static class strings.
    unsafe {
        let instance = windows::Win32::Foundation::HINSTANCE(
            windows::Win32::System::LibraryLoader::GetModuleHandleW(None)?.0,
        );
        if RegisterClassW(&WNDCLASSW {
            hInstance: instance,
            lpszClassName: CLASS,
            lpfnWndProc: Some(proc),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            ..Default::default()
        }) == 0
        {
            return Err(windows::core::Error::from_thread());
        }
        CreateWindowExW(
            WS_EX_CONTROLPARENT,
            CLASS,
            w!("Bản chép"),
            WS_CHILD | WS_VISIBLE | WS_VSCROLL | WS_TABSTOP | WS_CLIPCHILDREN,
            0,
            0,
            0,
            0,
            Some(parent),
            Some(HMENU(EDIT as _)),
            Some(instance),
            None,
        )
    }
}

pub(super) fn end_button(parent: HWND) -> windows::core::Result<HWND> {
    // SAFETY: the transcript and button share the main UI thread. A child of
    // the transcript is clipped to its viewport and paints above its bubbles.
    unsafe {
        let button = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("BUTTON"),
            w!("Về cuối bản chép (End)"),
            WS_CHILD | WS_TABSTOP | WINDOW_STYLE(BS_OWNERDRAW as u32),
            0,
            0,
            0,
            0,
            Some(parent),
            Some(HMENU(END as _)),
            None,
            None,
        )?;
        chrome::install(button)?;
        Ok(button)
    }
}

pub(super) fn place_end(view: HWND, button: HWND, side: i32, inset: i32) {
    // SAFETY: the viewport is owned by this UI thread.
    unsafe {
        let mut rect = RECT::default();
        let _ = GetClientRect(view, &mut rect);
        place_circle(
            button,
            (rect.right - side) / 2,
            (rect.bottom - inset - side).max(0),
            side,
        );
    }
}

pub(super) fn place_circle(button: HWND, x: i32, y: i32, side: i32) {
    // SAFETY: the window owns the region only when SetWindowRgn succeeds.
    unsafe {
        let mut rect = RECT::default();
        let _ = GetClientRect(button, &mut rect);
        if rect.right != side || rect.bottom != side {
            let region = CreateEllipticRgn(0, 0, side, side);
            if !region.0.is_null() && SetWindowRgn(button, Some(region), false) == 0 {
                let _ = DeleteObject(region.into());
            }
        }
        let _ = MoveWindow(button, x, y, side, side, false);
    }
}

#[cfg(feature = "chat-fixture")]
pub(super) fn fixture_log(hwnd: HWND, file: std::fs::File) {
    // SAFETY: the fixture initializer runs on the UI thread after creation.
    unsafe {
        (*state(hwnd)).resize_log = Some(file);
    }
}

unsafe fn state(hwnd: HWND) -> *mut View {
    // SAFETY: callers use the registered child; its window procedure owns this pointer slot.
    unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut View }
}

pub(super) fn reset(hwnd: HWND) {
    // SAFETY: called on a live transcript child between dispatches, with no active state borrow.
    unsafe {
        let v = &mut *state(hwnd);
        v.runs.clear();
        v.ends.clear();
        v.committed = 0;
        v.pending = None;
        v.focus = None;
        v.selection = None;
        v.y = 0;
        v.following = true;
        redraw(hwnd);
    }
}

pub(super) fn selected(hwnd: HWND) -> Option<Range<usize>> {
    // SAFETY: called on the main UI thread with its live transcript child.
    unsafe { (*state(hwnd)).selected() }
}

pub(super) fn scrolled_up(hwnd: HWND) -> bool {
    // SAFETY: the transcript's state is live and read only on its owner thread.
    unsafe {
        let view = &*state(hwnd);
        !view.following && view.max_y() > 0
    }
}

pub(super) fn end(hwnd: HWND) {
    // SAFETY: called outside dispatch with the live child; the state borrow ends before redraw.
    unsafe {
        let v = &mut *state(hwnd);
        v.scroll(v.max_y());
        redraw(hwnd);
    }
}

fn split(cue: &Cue, tab: Tab) -> (Source, &str) {
    if tab == Tab::File {
        (Source::File, &cue.text)
    } else if let Some(text) = cue.text.strip_prefix("Tôi: ") {
        (Source::Me, text)
    } else {
        (Source::Speaker, &cue.text)
    }
}

pub(super) fn empty(hwnd: HWND, text: (&'static str, &'static str)) {
    // SAFETY: this UI thread owns the child; invalidation does not dispatch paint synchronously.
    unsafe {
        if (*state(hwnd)).empty != text {
            (*state(hwnd)).empty = text;
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }
}

pub(super) fn update(
    hwnd: HWND,
    tab: Tab,
    cues: &[Cue],
    partials: &[Option<Cue>; 2],
    event: Option<&str>,
) {
    // SAFETY: the window and DC are live, and the exclusive state borrow ends before redraw.
    unsafe {
        let v = &mut *state(hwnd);
        let anchor = v.anchor();
        v.remove_provisional();
        let dc = GetDC(Some(hwnd));
        let defer = cues.len().saturating_sub(v.committed) > 16;
        for (i, cue) in cues.iter().enumerate().skip(v.committed) {
            let (source, text) = split(cue, tab);
            v.push(dc, source, cue.start_ms, text, Some(i), defer);
        }
        v.committed = cues.len();
        if let Some(text) = event {
            v.push(dc, Source::Event, 0, text, None, false);
        }
        let mut ordered = [partials[0].as_ref(), partials[1].as_ref()];
        if ordered[0]
            .zip(ordered[1])
            .is_some_and(|(a, b)| a.start_ms > b.start_ms)
        {
            ordered.swap(0, 1);
        }
        for cue in ordered.into_iter().flatten() {
            let (source, text) = split(cue, tab);
            v.push(dc, source, cue.start_ms, text, None, false);
        }
        ReleaseDC(Some(hwnd), dc);
        if v.focus.is_some_and(|i| i >= v.runs.len()) {
            v.focus = v.runs.len().checked_sub(1);
        }
        if let Some((a, b)) = v.selection {
            v.selection = v.runs.len().checked_sub(1).map(|n| (a.min(n), b.min(n)));
        }
        v.restore(anchor);
        if v.pending.is_some() {
            SetTimer(Some(hwnd), 2, 15, None);
            if defer && !SIZING.get() {
                reflow_slice(hwnd);
                return;
            }
        }
        redraw(hwnd);
    }
}

pub(super) fn layout(hwnd: HWND, font: HFONT, dpi: i32) {
    // SAFETY: the UI owns the child and font; temporary selections are restored before release.
    unsafe {
        let mut rect = RECT::default();
        let _ = GetClientRect(hwnd, &mut rect);
        let v = &mut *state(hwnd);
        let anchor = v.anchor();
        let measure_all = (v.width, v.dpi, v.font) != (rect.right, dpi, font);
        v.width = rect.right;
        v.height = rect.bottom;
        v.dpi = dpi;
        if measure_all {
            let dc = GetDC(Some(hwnd));
            if v.font != font || v.line_height == 0 {
                for f in [v.italic, v.bold] {
                    if !f.0.is_null() {
                        let _ = DeleteObject(f.into());
                    }
                }
                v.font = font;
                let old = SelectObject(dc, font.into());
                let mut metric = TEXTMETRICW::default();
                let _ = GetTextMetricsW(dc, &mut metric);
                v.line_height = metric.tmHeight.max(12);
                SelectObject(dc, old);
                let mut lf = LOGFONTW::default();
                GetObjectW(
                    font.into(),
                    size_of::<LOGFONTW>() as i32,
                    Some((&mut lf as *mut LOGFONTW).cast()),
                );
                lf.lfItalic = 1;
                v.italic = CreateFontIndirectW(&lf);
                lf.lfItalic = 0;
                lf.lfWeight = 600;
                v.bold = CreateFontIndirectW(&lf);
            }
            ReleaseDC(Some(hwnd), dc);
            if !v.runs.is_empty() {
                v.pending = Some(0);
                for run in &mut v.runs {
                    run.measured = false;
                }
                SetTimer(Some(hwnd), 2, 15, None);
            }
        }
        v.restore(anchor);
        if measure_all && v.pending.is_some() && !SIZING.get() {
            reflow_slice(hwnd);
        } else {
            redraw(hwnd);
        }
    }
}

unsafe fn reflow_slice(hwnd: HWND) {
    // SAFETY: the child owns its state and the DC is released within this handler.
    unsafe {
        let v = &mut *state(hwnd);
        let Some(first) = v.pending.filter(|&i| i < v.runs.len()) else {
            v.pending = None;
            let _ = KillTimer(Some(hwnd), 2);
            return;
        };
        let start = std::time::Instant::now();
        let anchor = v.anchor();
        let dc = GetDC(Some(hwnd));
        let width = v.text_width();
        let label = v.line_height + v.d(17);
        let gap = v.d(4);
        let tail = v.d(12);
        let visible = chat::visible(&v.ends, v.y, v.y + v.height);
        let mut count = 0;
        // Prioritize the viewport every slice, including after a scroll.
        for i in visible.chain(first..v.runs.len()) {
            let run = &mut v.runs[i];
            if run.measured {
                continue;
            }
            run.measured = true;
            run.height = label;
            if run.source != Source::Event {
                for line in &mut run.lines {
                    line.height =
                        measure(dc, &line.text, width, v.font, v.italic).max(v.line_height);
                    run.height += line.height;
                }
                run.height += gap * (run.lines.len() as i32 - 1);
            }
            count += 1;
            if count >= 32 || start.elapsed() >= std::time::Duration::from_millis(8) {
                break;
            }
        }
        ReleaseDC(Some(hwnd), dc);
        let mut end = 0;
        for (run, bottom) in v.runs.iter().zip(&mut v.ends) {
            end += run.height + tail;
            *bottom = end;
        }
        v.pending = v.runs.iter().position(|run| !run.measured);
        if v.pending.is_none() {
            let _ = KillTimer(Some(hwnd), 2);
        }
        v.restore(anchor);
        #[cfg(feature = "chat-fixture")]
        if let Some(log) = v.resize_log.as_mut() {
            use std::io::Write;
            let _ = writeln!(
                log,
                "cues={} dpi={} width={} runs={} reflow_us={} remaining={}",
                v.committed,
                v.dpi,
                v.width,
                count,
                start.elapsed().as_micros(),
                v.runs.iter().filter(|run| !run.measured).count()
            );
        }
        redraw(hwnd);
    }
}

fn measure(dc: HDC, text: &[u16], width: i32, normal: HFONT, italic: HFONT) -> i32 {
    // SAFETY: the DC and fonts are live; each measurement uses a writable RECT and restores the font.
    unsafe {
        let old = SelectObject(dc, normal.into());
        let mut height = 0;
        for font in [normal, italic] {
            let mut rect = RECT {
                right: width,
                ..Default::default()
            };
            SelectObject(dc, font.into());
            draw_text(dc, text, &mut rect, WRAP | DT_CALCRECT);
            height = height.max(rect.bottom);
        }
        SelectObject(dc, old);
        height
    }
}

pub(super) fn draw_text(dc: HDC, text: &[u16], rect: &mut RECT, flags: DRAW_TEXT_FORMAT) {
    // Win32 does not mutate the input without DT_MODIFYSTRING.
    debug_assert_eq!(flags.0 & DT_MODIFYSTRING.0, 0);
    // SAFETY: the explicit UTF-16 count bounds the synchronous read; rect is writable.
    unsafe {
        raw_draw_text(dc, text.as_ptr(), text.len() as i32, rect, flags.0);
    }
}

#[link(name = "user32")]
extern "system" {
    #[link_name = "DrawTextW"]
    fn raw_draw_text(dc: HDC, text: *const u16, count: i32, rect: *mut RECT, flags: u32) -> i32;
}

unsafe fn redraw(hwnd: HWND) {
    // SAFETY: the live child owns the state; SCROLLINFO stays valid for the synchronous call.
    unsafe {
        let v = &*state(hwnd);
        let info = SCROLLINFO {
            cbSize: size_of::<SCROLLINFO>() as u32,
            fMask: SIF_RANGE | SIF_PAGE | SIF_POS | SIF_DISABLENOSCROLL,
            nMax: (v.ends.last().copied().unwrap_or(0) - 1).max(0),
            nPage: v.height.max(1) as u32,
            nPos: v.y,
            ..Default::default()
        };
        SetScrollInfo(hwnd, SB_VERT, &info, true);
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

unsafe fn paint(hwnd: HWND) {
    // SAFETY: called during WM_PAINT; the target DC is paired with EndPaint here.
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let target = BeginPaint(hwnd, &mut ps);
        let v = &mut *state(hwnd);
        if v.width > 0 && v.height > 0 {
            let dc = v.buffer.ensure(target, v.width, v.height);
            FillRect(dc, &ps.rcPaint, theme::brush(Kind::Window));
            SetBkMode(dc, TRANSPARENT);
            let old = SelectObject(dc, v.font.into());
            if v.runs.is_empty() {
                let x = v.width / 2;
                let y = v.height / 2;
                let radius = v.d(28);
                super::chrome::round(
                    dc,
                    RECT {
                        left: x - radius,
                        right: x + radius,
                        top: y - radius - v.d(30),
                        bottom: y + radius - v.d(30),
                    },
                    radius,
                    theme::face_color(Kind::Face),
                    theme::face_color(Kind::Face),
                    1,
                );
                SetTextColor(
                    dc,
                    windows::Win32::Foundation::COLORREF(super::chrome::palette().accent),
                );
                draw_text(
                    dc,
                    w!("♪").as_wide(),
                    &mut RECT {
                        left: x - radius,
                        right: x + radius,
                        top: y - radius - v.d(30),
                        bottom: y + radius - v.d(30),
                    },
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
                for (i, text) in [v.empty.0, v.empty.1].into_iter().enumerate() {
                    SetTextColor(
                        dc,
                        windows::Win32::Foundation::COLORREF(theme::text_color(if i == 0 {
                            Kind::Neutral
                        } else {
                            Kind::Dim
                        })),
                    );
                    let top = y + v.d(6) + i as i32 * (v.line_height + v.d(2));
                    draw_text(
                        dc,
                        &text.encode_utf16().collect::<Vec<_>>(),
                        &mut RECT {
                            left: v.d(12),
                            right: v.width - v.d(12),
                            top,
                            bottom: top + v.line_height,
                        },
                        DT_CENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
                    );
                }
            } else {
                for i in chat::visible(&v.ends, v.y + ps.rcPaint.top, v.y + ps.rcPaint.bottom) {
                    paint_run(dc, v, i, GetFocus() == hwnd);
                }
            }
            SelectObject(dc, old);
            if dc != target {
                let r = ps.rcPaint;
                let _ = BitBlt(
                    target,
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    Some(dc),
                    r.left,
                    r.top,
                    SRCCOPY,
                );
            }
        }
        let _ = EndPaint(hwnd, &ps);
    }
}

unsafe fn paint_run(dc: HDC, v: &View, i: usize, focused: bool) {
    use windows::Win32::Foundation::COLORREF;
    // SAFETY: the DC is live in the current paint; all text slices remain valid during drawing.
    unsafe {
        let run = &v.runs[i];
        let p = super::chrome::palette();
        let pad = v.d(12);
        let mut y = chat::top(&v.ends, i) - v.y + v.d(4);
        let width = v.bubble_width();
        let x = if run.source == Source::Me {
            v.width - pad - width
        } else {
            pad
        };
        let own = run.source == Source::Me && !p.hc;
        let chosen = v
            .selection
            .is_some_and(|(a, b)| (a.min(b)..=a.max(b)).contains(&i))
            || focused && v.focus == Some(i);
        let provisional = run.source != Source::Event && run.lines[0].cue.is_none();
        let mut face = if own {
            p.bubble
        } else {
            theme::face_color(Kind::Face)
        };
        let label = match run.source {
            Source::Speaker => w!("Âm thanh máy"),
            Source::Me => w!("Tôi"),
            Source::File => w!("Lời trong tệp"),
            Source::Event => PCWSTR::null(),
        };
        if run.source == Source::Event {
            SelectObject(dc, v.bold.into());
            SetTextColor(dc, COLORREF(theme::text_color(Kind::Neutral)));
            let mut size = SIZE::default();
            let _ = GetTextExtentPoint32W(dc, &run.lines[0].text, &mut size);
            let span = (size.cx + v.d(24)).min(v.width - 2 * pad).max(1);
            let left = (v.width - span) / 2;
            let mut rect = RECT {
                left,
                top: y,
                right: left + span,
                bottom: y + run.height,
            };
            super::chrome::round(
                dc,
                rect,
                v.d(11),
                p.soft,
                if p.hc { p.line } else { p.soft },
                1,
            );
            draw_text(
                dc,
                &run.lines[0].text,
                &mut rect,
                DT_SINGLELINE | DT_CENTER | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS,
            );
            return;
        }
        if chosen && !own {
            face = p.soft;
        }
        let rect = RECT {
            left: x,
            right: x + width,
            top: y,
            bottom: y + run.height,
        };
        let stroke = if chosen {
            p.accent
        } else if p.hc || provisional {
            p.line
        } else {
            face
        };
        super::chrome::bubble(
            dc,
            rect,
            v.d(14),
            v.d(4),
            face,
            stroke,
            if chosen || p.hc {
                v.d(if p.hc && run.source == Source::Me {
                    3
                } else {
                    2
                })
            } else {
                1
            },
            run.source == Source::Me,
            provisional,
        );
        let ink = if own {
            0xffffff
        } else {
            theme::text_color(Kind::Neutral)
        };
        let muted = if own {
            0xffe7df
        } else {
            theme::text_color(Kind::Dim)
        };
        y += v.d(7);
        SelectObject(dc, v.bold.into());
        SetTextColor(dc, COLORREF(ink));
        draw_text(
            dc,
            label.as_wide(),
            &mut RECT {
                left: x + pad,
                right: x + width - pad,
                top: y,
                bottom: y + v.line_height,
            },
            DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
        );
        y += v.line_height + v.d(2);
        for line in &run.lines {
            if y + line.height >= 0 && y < v.height {
                let time_right = x + pad + v.time_width();
                SelectObject(dc, v.bold.into());
                SetTextColor(dc, COLORREF(muted));
                draw_text(
                    dc,
                    &line.time,
                    &mut RECT {
                        left: x + pad,
                        right: time_right,
                        top: y,
                        bottom: y + line.height,
                    },
                    DT_SINGLELINE | DT_NOPREFIX,
                );
                SelectObject(
                    dc,
                    if line.cue.is_some() {
                        v.font.into()
                    } else {
                        v.italic.into()
                    },
                );
                SetTextColor(dc, COLORREF(if line.cue.is_some() { ink } else { muted }));
                draw_text(
                    dc,
                    &line.text,
                    &mut RECT {
                        left: time_right + v.d(8),
                        right: x + width - pad,
                        top: y,
                        bottom: y + line.height,
                    },
                    WRAP,
                );
            }
            y += line.height + v.d(4);
        }
    }
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: Win32 owns message dispatch; Box ownership is transferred at NCCREATE and taken once at NCDESTROY.
    unsafe {
        if msg == WM_NCCREATE {
            let mut view = Box::new(View::default());
            view.following = true;
            view.dpi = 96;
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(view) as isize);
            return LRESULT(1);
        }
        let raw = state(hwnd);
        if raw.is_null() {
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        match msg {
            WM_NCDESTROY => {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                drop(Box::from_raw(raw));
                return DefWindowProcW(hwnd, msg, wp, lp);
            }
            WM_ERASEBKGND => return LRESULT(1),
            WM_DRAWITEM if wp.0 == END => {
                chrome::draw(&*(lp.0 as *const DRAWITEMSTRUCT));
            }
            WM_COMMAND if command(wp.0) == Some(END) => {
                if let Ok(parent) = GetParent(hwnd) {
                    let _ = PostMessageW(Some(parent), WM_COMMAND, wp, LPARAM(0));
                }
            }
            WM_GETDLGCODE => return LRESULT(DLGC_WANTARROWS as isize),
            WM_PAINT => paint(hwnd),
            WM_TIMER if wp.0 == 2 => {
                if !SIZING.get() {
                    reflow_slice(hwnd);
                }
            }
            WM_SETFOCUS | WM_KILLFOCUS => {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            WM_MOUSEWHEEL => {
                let v = &mut *raw;
                let mut lines = 3u32;
                let _ = SystemParametersInfoW(
                    SPI_GETWHEELSCROLLLINES,
                    0,
                    Some((&mut lines as *mut u32).cast()),
                    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
                );
                v.wheel += (wp.0 >> 16) as i16 as i32;
                let notch = v.wheel / 120;
                v.wheel %= 120;
                let step = if lines == u32::MAX {
                    v.height
                } else {
                    v.line_height * lines.min(100) as i32
                };
                v.scroll(v.y - notch * step);
                redraw(hwnd);
            }
            WM_VSCROLL => {
                let v = &mut *raw;
                let mut track = SCROLLINFO {
                    cbSize: size_of::<SCROLLINFO>() as u32,
                    fMask: SIF_TRACKPOS,
                    ..Default::default()
                };
                let y = match SCROLLBAR_COMMAND((wp.0 & 0xffff) as i32) {
                    SB_LINEUP => v.y - v.line_height,
                    SB_LINEDOWN => v.y + v.line_height,
                    SB_PAGEUP => v.y - v.height,
                    SB_PAGEDOWN => v.y + v.height,
                    SB_TOP => 0,
                    SB_BOTTOM => v.max_y(),
                    SB_THUMBTRACK | SB_THUMBPOSITION => {
                        let _ = GetScrollInfo(hwnd, SB_VERT, &mut track);
                        track.nTrackPos
                    }
                    _ => return LRESULT(0),
                };
                v.scroll(y);
                redraw(hwnd);
            }
            WM_LBUTTONDOWN | WM_RBUTTONDOWN => {
                let _ = SetFocus(Some(hwnd));
                let v = &mut *raw;
                let row = chat::row_at(&v.ends, v.y + (lp.0 >> 16) as i16 as i32);
                if row >= v.runs.len() {
                    v.selection = None;
                } else if msg == WM_LBUTTONDOWN
                    || !v
                        .selection
                        .is_some_and(|(a, b)| (a.min(b)..=a.max(b)).contains(&row))
                {
                    v.choose(row, GetKeyState(VK_SHIFT.0 as i32) < 0);
                }
                redraw(hwnd);
                if msg == WM_RBUTTONDOWN {
                    let mut point = POINT {
                        x: lp.0 as i16 as i32,
                        y: (lp.0 >> 16) as i16 as i32,
                    };
                    let _ = ClientToScreen(hwnd, &mut point);
                    menu(hwnd, point);
                }
            }
            WM_CONTEXTMENU if lp.0 == -1 => {
                let mut point = POINT { x: 12, y: 12 };
                let _ = ClientToScreen(hwnd, &mut point);
                menu(hwnd, point);
            }
            WM_KEYDOWN => {
                let v = &mut *raw;
                let Some(last) = v.runs.len().checked_sub(1) else {
                    return LRESULT(0);
                };
                let extend = GetKeyState(VK_SHIFT.0 as i32) < 0;
                let focus = v
                    .focus
                    .unwrap_or_else(|| chat::row_at(&v.ends, v.y).min(last));
                let next = match wp.0 as u16 {
                    0x26 => focus.saturating_sub(1),
                    0x28 => (focus + 1).min(last),
                    0x24 => 0,
                    0x23 => last,
                    0x21 | 0x22 => {
                        v.scroll(v.y + if wp.0 == 0x21 { -v.height } else { v.height });
                        redraw(hwnd);
                        return LRESULT(0);
                    }
                    0x20 => {
                        if v.selection == Some((focus, focus)) {
                            v.selection = None;
                        } else {
                            v.choose(focus, false);
                        }
                        redraw(hwnd);
                        return LRESULT(0);
                    }
                    0x41 if GetKeyState(VK_CONTROL.0 as i32) < 0 => {
                        v.selection = Some((0, last));
                        redraw(hwnd);
                        return LRESULT(0);
                    }
                    _ => return DefWindowProcW(hwnd, msg, wp, lp),
                };
                if extend {
                    v.choose(next, true);
                } else {
                    v.focus = Some(next);
                }
                let top = chat::top(&v.ends, next);
                let bottom = v.ends[next];
                if wp.0 == 0x23 {
                    v.scroll(v.max_y());
                } else if top < v.y || bottom - top > v.height {
                    v.scroll(top);
                } else if bottom > v.y + v.height {
                    v.scroll(bottom - v.height);
                }
                redraw(hwnd);
            }
            _ => return DefWindowProcW(hwnd, msg, wp, lp),
        }
        LRESULT(0)
    }
}

unsafe fn menu(hwnd: HWND, point: POINT) {
    // SAFETY: the popup is owned here and freed after TrackPopupMenu; no View borrow crosses the modal call.
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let state = &*state(hwnd);
        let single = if state.selected().is_some() {
            MF_STRING
        } else {
            MF_STRING | MF_GRAYED
        };
        let _ = AppendMenuW(menu, single, COPY_SELECTED, w!("Sao chép đoạn này"));
        let _ = AppendMenuW(menu, MF_STRING, COPY, w!("Sao chép tất cả"));
        let selection = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
            point.x,
            point.y,
            None,
            hwnd,
            None,
        )
        .0 as usize;
        let _ = DestroyMenu(menu);
        if selection != 0 {
            if let Ok(parent) = GetParent(hwnd) {
                let _ = PostMessageW(Some(parent), WM_COMMAND, WPARAM(selection), LPARAM(0));
            }
        }
    }
}
