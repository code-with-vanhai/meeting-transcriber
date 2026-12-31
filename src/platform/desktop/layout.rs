use super::*;
use windows::Win32::Graphics::Gdi::{
    GetDC, GetTextMetricsW, ReleaseDC, SelectObject, DT_CALCRECT, DT_NOPREFIX, DT_WORDBREAK,
    TEXTMETRICW,
};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};

impl Ui {
    fn wrapped_height(&self, text: &str, width: i32, line: i32) -> i32 {
        if text.is_empty() {
            return line;
        }
        let wide: Vec<u16> = text.encode_utf16().collect();
        let mut rect = RECT {
            right: width.max(1),
            ..Default::default()
        };
        // SAFETY: The window is live on this UI thread; font and DC live through the measurement.
        unsafe {
            let dc = GetDC(Some(self.window));
            if dc.0.is_null() {
                return line;
            }
            let old = SelectObject(dc, self.font.into());
            chat_view::draw_text(
                dc,
                &wide,
                &mut rect,
                DT_CALCRECT | DT_WORDBREAK | DT_NOPREFIX,
            );
            SelectObject(dc, old);
            ReleaseDC(Some(self.window), dc);
        }
        rect.bottom.max(line)
    }

    fn layout_chat(&self, dpi: u32, old_font: Option<HFONT>) {
        chat_view::layout(self.edit, self.font, dpi as i32);
        if let Some(old_font) = old_font.filter(|font| !font.0.is_null()) {
            // SAFETY: all controls and the transcript now use self.font.
            unsafe {
                let _ = DeleteObject(old_font.into());
            }
        }
    }

    pub(super) fn layout(&mut self, font_changed: bool) {
        // SAFETY: controls are owned by the UI thread, Win32 output buffers are
        // writable locals, and font replacement keeps the old handle live until
        // after all controls have accepted the new one.
        unsafe {
            let dpi = GetDpiForWindow(self.window).max(1);
            let dip = |n: i32| n * dpi as i32 / 96;
            let mut old_font = None;
            if font_changed {
                let mut scale = 100_u32;
                let mut bytes = size_of::<u32>() as u32;
                let read = RegGetValueW(
                    HKEY_CURRENT_USER,
                    w!("Software\\Microsoft\\Accessibility"),
                    w!("TextScaleFactor"),
                    RRF_RT_REG_DWORD,
                    None,
                    Some((&mut scale as *mut u32).cast()),
                    Some(&mut bytes),
                );
                self.text_scale = if read.is_ok() {
                    scale.clamp(100, 225) as i32
                } else {
                    100
                };
                let mut metrics = NONCLIENTMETRICSW {
                    cbSize: size_of::<NONCLIENTMETRICSW>() as u32,
                    ..Default::default()
                };
                if SystemParametersInfoForDpi(
                    SPI_GETNONCLIENTMETRICS.0,
                    metrics.cbSize,
                    Some((&mut metrics as *mut NONCLIENTMETRICSW).cast()),
                    0,
                    dpi,
                )
                .is_ok()
                {
                    metrics.lfMessageFont.lfHeight =
                        metrics.lfMessageFont.lfHeight * self.text_scale / 100;
                    let font = CreateFontIndirectW(&metrics.lfMessageFont);
                    if !font.0.is_null() {
                        for control in self.controls_all() {
                            send(control, WM_SETFONT, font.0 as usize, 1);
                        }
                        old_font = Some(std::mem::replace(&mut self.font, font));
                        self.font_height = metrics.lfMessageFont.lfHeight.abs();
                        let dc = GetDC(Some(self.window));
                        let old = SelectObject(dc, font.into());
                        let mut text = TEXTMETRICW::default();
                        let _ = GetTextMetricsW(dc, &mut text);
                        SelectObject(dc, old);
                        ReleaseDC(Some(self.window), dc);
                        self.run_line_height = text.tmHeight + text.tmExternalLeading;
                    }
                }
            }
            let (margin, gap) = (dip(16), dip(8));
            let row = dip(32).max(self.font_height + dip(12));
            let primary = dip(48).max(self.font_height + dip(22));
            let line = self.font_height.max(dip(12)) + dip(3);
            let live = self.tab == Tab::Live;
            let running = self.job.is_some();
            let detail = self.banner.detail.is_some();
            let actions = self.banner.actions.iter().filter(|a| a.is_some()).count() as i32;
            let banner = self.banner_visible();
            let end_diameter = dip(36);
            let bar_height = end_diameter / 2 + row + gap + primary + dip(12);
            let minimum_height = dip(560) + (row - dip(32)) * 4 + (line - dip(15)) * 3;
            let minimum_width = dip(420).max(dip(420) * self.text_scale / 100);
            MIN_TRACK.set((minimum_width, minimum_height));
            if IsIconic(self.window).as_bool() {
                if old_font.is_some() {
                    self.layout_chat(dpi, old_font);
                }
                return;
            }
            let mut rect = RECT::default();
            let _ = GetClientRect(self.window, &mut rect);
            let width = (rect.right - 2 * margin).max(1);
            let mut y = dip(12);
            let mut status_card = None;
            let mut banner_card = None;
            let place = |control, x, y, w: i32, h: i32| {
                let _ = MoveWindow(control, margin + x, y, w.max(1), h.max(1), false);
            };
            let tabs_row = row.max(dip(34));
            let tab_gap = dip(6);
            let tab = (width - tab_gap) / 2;
            place(self.tab_live, 0, y, tab, tabs_row);
            place(
                self.tab_file,
                tab + tab_gap,
                y,
                width - tab - tab_gap,
                tabs_row,
            );
            y += tabs_row + dip(10);
            let language = dip(108) * self.text_scale / 100;
            for combo in [self.source, self.language] {
                send(combo, CB_SETITEMHEIGHT, usize::MAX, (row - dip(5)) as isize);
                send(combo, CB_SETITEMHEIGHT, 0, (line + dip(8)) as isize);
            }
            if live && running {
                let text_line = line.max(self.run_line_height);
                let label_top = y + dip(3);
                let label_height = text_line + dip(3);
                let hint_top = label_top + label_height + dip(2);
                let hint_height =
                    self.wrapped_height(&self.live.run_hint, width - dip(16), text_line);
                let height = (hint_top - y + hint_height + dip(4)).max(dip(50));
                status_card = Some(RECT {
                    left: margin,
                    right: rect.right - margin,
                    top: y,
                    bottom: y + height,
                });
                place(self.run_dot, dip(8), label_top, dip(14), label_height);
                place(
                    self.run_label,
                    dip(22),
                    label_top,
                    width - dip(30),
                    label_height,
                );
                place(
                    self.run_hint,
                    dip(8),
                    hint_top,
                    width - dip(16),
                    hint_height,
                );
                y += height;
            } else if live {
                place(self.source, 0, y, width - language - row - 2 * gap, 7 * row);
                place(self.refresh, width - language - row - gap, y, row, row);
                place(self.language, width - language, y, language, 4 * row);
                y += row + gap;
                let hint_height = dip(20).max(self.font_height + dip(8));
                place(self.source_hint, 0, y, width, hint_height);
                y += hint_height + dip(10);
                let card = (4 * line + gap + dip(5)).max(dip(66));
                place(self.record, 0, y, width, card);
                y += card;
            } else {
                let open = dip(108) * self.text_scale / 100;
                place(self.label, dip(8), y + row / 4, width - open - gap, line);
                place(self.open, width - open, y, open, row);
                y += row + gap;
                if !running {
                    place(
                        self.language_label,
                        dip(8),
                        y + row / 4,
                        width - language - gap - dip(8),
                        dip(20).max(self.font_height + dip(8)),
                    );
                    place(self.language, width - language, y, language, 4 * row);
                    y += row;
                }
            }
            let bar_top = (rect.bottom - bar_height).max(0);
            if banner {
                let progress_status =
                    !live && running && self.banner.kind == Kind::Neutral && !self.log_notice;
                let show_detail_inline = detail && !progress_status;
                let detail_width = (dip(76) * self.text_scale / 100).min(width / 3);
                let text_width = if show_detail_inline {
                    width - detail_width - gap
                } else {
                    width
                };
                let inset = if progress_status { 0 } else { dip(10) };
                let paragraph = if progress_status {
                    line
                } else {
                    self.wrapped_height(
                        &self.banner_text(),
                        text_width - 2 * inset,
                        line.max(self.run_line_height),
                    )
                };
                if !progress_status {
                    y += dip(6);
                    banner_card = Some((
                        RECT {
                            left: margin,
                            right: rect.right - margin,
                            top: y,
                            bottom: y + paragraph + dip(12),
                        },
                        self.banner.kind,
                    ));
                    y += dip(6);
                }
                place(self.status, inset, y, text_width - 2 * inset, paragraph);
                if show_detail_inline {
                    place(
                        self.details,
                        width - detail_width - dip(4),
                        y,
                        detail_width,
                        row.min(paragraph),
                    );
                }
                y += paragraph + if progress_status { 0 } else { dip(6) };
                if !live && running {
                    place(self.progress, 0, y + gap, width, dip(8));
                    y += gap + dip(8);
                }
                if actions > 0 {
                    let half = (width - gap) / 2;
                    place(self.aux1, 0, y + gap, half, row);
                    place(self.aux2, half + gap, y + gap, width - half - gap, row);
                    y += row + gap;
                }
                if self.expanded && detail {
                    let height = (bar_top - dip(20) - dip(120) - y).clamp(2 * line, 4 * line);
                    place(self.error_text, 0, y + gap, width, height);
                    y += height + gap;
                }
            }
            let header = y + dip(8);
            let list_bottom = bar_top;
            MIN_TRACK.set((
                minimum_width,
                minimum_height.max(header + bar_height + dip(120)),
            ));
            let _ = MoveWindow(
                self.edit,
                0,
                header,
                rect.right.max(1),
                (list_bottom - header).max(1),
                false,
            );
            self.layout_chat(dpi, old_font);

            let util_top = bar_top + end_diameter / 2;
            let unit = (width - 3 * gap) * 2 / 9;
            for (i, control) in [self.copy, self.txt, self.srt, self.subtitles]
                .into_iter()
                .enumerate()
            {
                let x = i as i32 * (unit + gap);
                place(
                    control,
                    x,
                    util_top,
                    if i == 3 { width - x } else { unit },
                    row,
                );
            }
            let primary_top = util_top + row + gap;
            place(self.start, 0, primary_top, width, primary);
            place(self.stop, 0, primary_top, width, primary);
            chat_view::place_end(self.edit, self.end, end_diameter, gap);
            chrome::state(
                live,
                self.record_on,
                (header, bar_top),
                status_card,
                banner_card,
            );
            let _ = RedrawWindow(
                Some(self.window),
                None,
                None,
                RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN,
            );
        }
    }

    fn controls_all(&self) -> [HWND; 25] {
        [
            self.tab_live,
            self.tab_file,
            self.label,
            self.open,
            self.source,
            self.refresh,
            self.source_hint,
            self.record,
            self.language_label,
            self.language,
            self.run_dot,
            self.run_label,
            self.run_hint,
            self.start,
            self.stop,
            self.details,
            self.error_text,
            self.aux1,
            self.aux2,
            self.copy,
            self.txt,
            self.srt,
            self.subtitles,
            self.end,
            self.status,
        ]
    }
}
