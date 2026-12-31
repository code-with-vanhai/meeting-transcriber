use super::*;

impl Ui {
    pub(super) fn shortcut(&mut self, key: usize) -> bool {
        // SAFETY: reads keyboard state and focus for this UI thread only.
        unsafe {
            let ctrl = GetKeyState(VK_CONTROL.0 as i32) < 0;
            let shift = GetKeyState(VK_SHIFT.0 as i32) < 0;
            if GetKeyState(VK_MENU.0 as i32) < 0 {
                return false;
            }
            if !ctrl && !shift && key == VK_RETURN.0 as usize {
                let focus = GetFocus();
                if [
                    self.tab_live,
                    self.tab_file,
                    self.open,
                    self.refresh,
                    self.record,
                    self.start,
                    self.stop,
                    self.copy,
                    self.txt,
                    self.srt,
                    self.subtitles,
                    self.details,
                    self.aux1,
                    self.aux2,
                    self.end,
                ]
                .contains(&focus)
                {
                    let _ = send(focus, BM_CLICK, 0, 0);
                    return true;
                }
                if focus == self.edit {
                    return true;
                }
                if self.job.is_none()
                    && IsWindowEnabled(self.start).as_bool()
                    && focus != self.source
                    && focus != self.language
                    && focus != self.error_text
                    && !subtitles::is_open(self.sub)
                {
                    self.action(START);
                    return true;
                }
            }
            let id = match (ctrl, shift, key as u16) {
                (true, false, 0x31) => TABS_FILE,
                (true, false, 0x32) => TABS_LIVE,
                (true, _, 0x4f) => OPEN,
                (true, _, 0x53) if shift => SRT,
                (true, _, 0x53) => TXT,
                (true, true, 0x43) => COPY,
                (true, false, 0x43) if GetFocus() == self.edit => COPY_SELECTED,
                (true, _, 0x0d) if self.job.is_some() => STOP,
                (true, _, 0x0d) => START,
                (true, _, 0xbb) | (true, _, 0x6b) => ZOOM_IN,
                (true, _, 0xbd) | (true, _, 0x6d) => ZOOM_OUT,
                (true, false, 0x30) => ZOOM_RESET,
                (false, _, 0x1b) if self.job.is_some() => STOP,
                _ => return false,
            };
            self.action(id);
            true
        }
    }

    pub(super) fn action(&mut self, id: usize) {
        match id {
            TABS_FILE => self.set_tab(Tab::File),
            TABS_LIVE => self.set_tab(Tab::Live),
            OPEN if self.job.is_none() => {
                self.set_tab(Tab::File);
                match dialogs::file(self.window, None) {
                    Ok(Some(path)) => self.choose(path),
                    Ok(None) => {}
                    Err(error) => {
                        diagnostics::event(
                            0,
                            format_args!(
                                "event=open_dialog_error error_code={}",
                                diagnostics::error_code(&error)
                            ),
                        );
                        self.fail("Không mở được hộp thoại chọn tệp.", &error.to_string());
                    }
                }
            }
            SOURCE => self.source_changed(),
            REFRESH => self.refresh_devices(),
            SUBTITLES => self.toggle_subtitles(),
            ZOOM_IN | ZOOM_OUT | ZOOM_RESET => subtitles::zoom(
                self.sub,
                match id {
                    ZOOM_IN => 1,
                    ZOOM_OUT => -1,
                    _ => 0,
                },
            ),
            START if self.job.is_none() => match self.tab {
                Tab::File => self.launch(),
                Tab::Live => self.live_start(),
            },
            STOP => self.stop(),
            COPY | COPY_SELECTED => {
                let cues = if id == COPY_SELECTED {
                    chat_view::selected(self.edit)
                        .and_then(|range| self.cues.get(range))
                        .unwrap_or(&self.cues)
                } else {
                    &self.cues
                };
                let text = desktop_text(cues, false);
                if !text.is_empty() {
                    if let Err(error) = dialogs::copy(self.window, &text) {
                        diagnostics::event(
                            self.job.as_ref().map_or(0, |job| job.log_id),
                            format_args!("event=clipboard_error error_code={}", error.code().0),
                        );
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
            RECORD if self.job.is_none() => {
                self.record_on = !self.record_on;
                settings::write(settings::RECORD, u32::from(self.record_on));
                self.live_show_banner();
                self.layout(false);
            }
            AUX1 | AUX2 => {
                let index = usize::from(id == AUX2);
                if let Some((aux, _)) = self.banner.actions[index] {
                    self.run_aux(aux);
                }
            }
            x if x == SUBTITLE_CLOSED as usize => {
                if !subtitles::is_open(self.sub) {
                    self.sub = HWND::default();
                    self.controls();
                }
            }
            x if x == WM_CLOSE as usize => self.close(),
            x if x == WM_SIZE as usize => {
                LAYOUT_PENDING.set(false);
                if !SIZING.get() {
                    self.layout(false);
                }
            }
            x if x == WM_DPICHANGED as usize
                || x == WM_SETTINGCHANGE as usize
                || x == WM_SYSCOLORCHANGE as usize =>
            {
                if theme::refresh() {
                    // SAFETY: repaints this thread's window tree with the new palette.
                    unsafe {
                        let _ = RedrawWindow(
                            Some(self.window),
                            None,
                            None,
                            RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN,
                        );
                        if subtitles::is_open(self.sub) {
                            let _ = InvalidateRect(Some(self.sub), None, true);
                        }
                    }
                }
                self.layout(true);
            }
            _ => {}
        }
    }

    fn run_aux(&mut self, aux: Aux) {
        match aux {
            Aux::Headphones => {
                self.live.headphones_dismissed = true;
                self.live_show_banner();
            }
            Aux::Relocate => {
                self.export(self.live.export_srt);
            }
            Aux::Refresh => self.refresh_devices(),
        }
    }

    pub(super) fn set_tab(&mut self, tab: Tab) {
        if self.job.is_some() && tab != self.tab {
            return;
        }
        if tab == self.tab && self.initialised {
            return;
        }
        self.tab = tab;
        set(
            self.start,
            match tab {
                Tab::File => "Chép lời",
                Tab::Live => "Bắt đầu",
            },
        );
        if tab == Tab::File {
            subtitles::close(&mut self.sub);
        }
        settings::write(settings::TAB, u32::from(tab == Tab::Live));
        if tab == Tab::Live {
            self.refresh_devices();
        } else {
            self.status("Chọn tệp để bắt đầu.");
        }
        self.controls();
        self.layout(false);
        self.initialised = true;
    }

    pub(super) fn tick(&mut self) {
        self.poll();
        if diagnostics::take_failure() {
            let mut banner = self.banner.clone();
            if !banner.text.is_empty() {
                banner.text.push('\n');
            }
            banner
                .text
                .push_str("Không lưu được nhật ký chẩn đoán. App vẫn hoạt động.");
            self.apply_banner(banner);
        }
        self.clock_tick();
        self.scroll_button();
    }
}
