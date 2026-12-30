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
                        for control in [
                            self.label,
                            self.open,
                            self.language_label,
                            self.language,
                            self.start,
                            self.stop,
                            self.progress,
                            self.status,
                            self.details,
                            self.error_text,
                            self.copy,
                            self.txt,
                            self.srt,
                            self.transcript_label,
                            self.end,
                            self.edit,
                        ] {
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
            let (margin, gap) = (dip(16), dip(8));
            let row = dip(32).max(self.font_height + dip(12));
            let detail_height = if self.expanded { 2 * row + gap } else { 0 };
            let mut track = RECT {
                right: dip(380) * self.text_scale / 100,
                bottom: 2 * margin + 12 * row + 7 * gap + dip(10) + detail_height,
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
                let width = outer.right - outer.left;
                let height = outer.bottom - outer.top;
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
            place(self.label, 0, y, width, row);
            y += row;
            place(self.open, 0, y, width, row);
            y += row + gap;
            let half = (width - gap) / 2;
            place(self.language_label, 0, y, half, row);
            place(self.language, half + gap, y, half, row * 4);
            y += row + gap;
            place(self.start, 0, y, half, row);
            place(self.stop, half + gap, y, half, row);
            y += row + gap;
            place(self.progress, 0, y, width, dip(10));
            y += dip(10) + gap;
            let detail_button = dip(96) * self.text_scale / 100;
            let status_width = if self.error.is_some() {
                width - detail_button - gap
            } else {
                width
            };
            place(self.status, 0, y, status_width, row * 3);
            place(self.details, width - detail_button, y, detail_button, row);
            y += 3 * row + gap;
            if self.expanded {
                place(self.error_text, 0, y, width, 2 * row);
                y += detail_height;
            }
            let third = (width - 2 * gap) / 3;
            place(self.copy, 0, y, third, row);
            place(self.txt, third + gap, y, third, row);
            place(
                self.srt,
                2 * (third + gap),
                y,
                width - 2 * (third + gap),
                row,
            );
            y += row + gap;
            place(self.transcript_label, 0, y, width, row);
            y += row;
            let end_y = (rect.bottom - row - margin).max(y + row + gap);
            place(self.edit, 0, y, width, end_y - gap - y);
            place(self.end, 0, end_y, width, row);
        }
    }
}
