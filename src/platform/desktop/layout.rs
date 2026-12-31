use super::*;
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};

impl Ui {
    pub(super) fn layout(&mut self, font_changed: bool) {
        // SAFETY: controls are owned by the UI thread, Win32 output buffers are
        // writable locals, and font replacement keeps the old handle live until
        // after all controls have accepted the new one.
        unsafe {
            let dpi = GetDpiForWindow(self.window).max(1);
            let dip = |n: i32| n * dpi as i32 / 96;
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
                        if !self.font.0.is_null() {
                            let _ = DeleteObject(self.font.into());
                        }
                        self.font = font;
                        self.font_height = metrics.lfMessageFont.lfHeight.abs();
                    }
                }
            }
            let (margin, block, gap) = (dip(16), dip(12), dip(8));
            let row = dip(32).max(self.font_height + dip(12));
            let scale = self.text_scale;
            let end_diameter = dip(36) * scale / 100;
            let live = self.tab == Tab::Live;
            let actions = self.banner.actions.iter().filter(|a| a.is_some()).count() as i32;
            let has_detail = self.banner.detail.is_some();
            let detail = if self.expanded { 2 * row + gap } else { 0 };
            let banner = 2 * row + i32::from(actions > 0 || has_detail) * (row + gap);
            let rows = 1 + 3 + 1 + 1 + 1 + banner / row + if live { 3 } else { 0 } + 2;
            let mut track = RECT {
                right: dip(380) * scale / 100,
                bottom: 2 * margin
                    + rows * row
                    + dip(10)
                    + 8 * block
                    + 3 * gap
                    + detail
                    + end_diameter,
                ..Default::default()
            };
            let _ = AdjustWindowRectExForDpi(
                &mut track,
                WS_OVERLAPPEDWINDOW,
                false,
                WS_EX_CONTROLPARENT,
                dpi,
            );
            let min_width = (track.right - track.left).max(dip(420));
            let min_height = (track.bottom - track.top).max(dip(560));
            MIN_TRACK.set((min_width, min_height));
            if IsIconic(self.window).as_bool() {
                return;
            }
            let mut outer = RECT::default();
            if !IsZoomed(self.window).as_bool() && GetWindowRect(self.window, &mut outer).is_ok() {
                let (width, height) = (outer.right - outer.left, outer.bottom - outer.top);
                if width < min_width || height < min_height {
                    let _ = SetWindowPos(
                        self.window,
                        None,
                        0,
                        0,
                        width.max(min_width),
                        height.max(min_height),
                        SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
            let mut rect = RECT::default();
            let _ = GetClientRect(self.window, &mut rect);
            let width = (rect.right - 2 * margin).max(1);
            let mut y = margin;
            let place = |control, x, y, w: i32, h: i32| {
                let _ = MoveWindow(control, margin + x, y, w.max(1), h.max(1), true);
            };
            // tab → source/file → language + main action → progress → banner →
            // transcript header → transcript (+ partial) → status row.
            place(self.tabs, 0, y, width, row + dip(4));
            y += row + dip(4) + block;
            place(self.label, 0, y, width, row);
            place(self.open, 0, y + row + gap, width, row);
            let third = (width - 2 * gap) / 3;
            let label_width = width / 2;
            place(self.source_label, 0, y, label_width, row);
            place(
                self.source,
                label_width + gap,
                y,
                width - label_width - gap,
                row * 7,
            );
            let live_y = y + if live { row } else { 0 };
            place(self.source_hint, 0, y + row, width, row);
            place(self.refresh, 0, live_y + row + gap, third, row);
            place(
                self.subtitles,
                third + gap,
                live_y + row + gap,
                width - 2 * (third + gap),
                row,
            );
            place(self.topmost, width - third, live_y + row + gap, third, row);
            let half = (width - gap) / 2;
            place(self.mic, 0, live_y + 2 * (row + gap), half, row);
            place(self.record, half + gap, live_y + 2 * (row + gap), half, row);
            y = live_y + 3 * row + 2 * gap + block;
            place(self.language_label, 0, y, half, row);
            place(self.language, half + gap, y, half, row);
            y += row + block;
            place(self.start, 0, y, half, row);
            place(self.stop, half + gap, y, half, row);
            y += row + block;
            place(self.progress, 0, y, width, dip(10));
            y += dip(10) + block;
            place(self.status, 0, y, width, 2 * row);
            y += 2 * row + gap;
            if actions > 0 || has_detail {
                place(self.aux1, 0, y, third, row);
                place(self.aux2, third + gap, y, width - 2 * (third + gap), row);
                place(self.details, width - third, y, third, row);
                y += row + gap;
            }
            if self.expanded {
                place(self.error_text, 0, y, width, 2 * row);
                y += detail;
            }
            y += block - gap;
            let label_width = dip(72) * scale / 100;
            place(self.transcript_label, 0, y, label_width, row);
            let rest = (width - label_width - gap).max(1);
            let third = (rest - 2 * gap) / 3;
            place(self.copy, label_width + gap, y, third, row);
            place(self.txt, label_width + gap + third + gap, y, third, row);
            place(
                self.srt,
                label_width + gap + 2 * (third + gap),
                y,
                rest - 2 * (third + gap),
                row,
            );
            y += row + gap;
            let partial_height = if live { 2 * row + gap } else { 0 };
            let bottom = rect.bottom - margin - partial_height;
            // Reserve a fixed strip outside EDIT's scrollable pixels. Neither
            // ScrollWindow nor an asynchronous repaint can touch the button.
            let end_y = bottom - end_diameter;
            place(self.edit, 0, y, width, end_y - gap - y);
            place(
                self.end,
                (width - end_diameter) / 2,
                end_y,
                end_diameter,
                end_diameter,
            );
            if live {
                place(self.partial_box, 0, bottom + gap, width, 2 * row);
            }
        }
    }

    fn controls_all(&self) -> [HWND; 27] {
        [
            self.tips,
            self.tabs,
            self.label,
            self.open,
            self.source_label,
            self.source_hint,
            self.source,
            self.refresh,
            self.subtitles,
            self.topmost,
            self.mic,
            self.record,
            self.language_label,
            self.language,
            self.start,
            self.stop,
            self.details,
            self.error_text,
            self.aux1,
            self.aux2,
            self.copy,
            self.txt,
            self.srt,
            self.edit,
            self.end,
            self.partial_box,
            self.status,
        ]
    }
}
