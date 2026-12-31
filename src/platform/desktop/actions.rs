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
            let id = match (ctrl, shift, key as u16) {
                (true, false, 0x31) => TABS_FILE,
                (true, false, 0x32) => TABS_LIVE,
                (true, _, 0x4f) => OPEN,
                (true, _, 0x53) if shift => SRT,
                (true, _, 0x53) => TXT,
                (true, true, 0x43) => COPY,
                (true, false, 0x43)
                    if GetFocus() == self.edit
                        && selection(self.edit).0 == selection(self.edit).1 =>
                {
                    COPY
                }
                (true, _, 0x0d) if self.job.is_some() => STOP,
                (true, _, 0x0d) => START,
                (true, _, 0xbb) | (true, _, 0x6b) => ZOOM_IN,
                (true, _, 0xbd) | (true, _, 0x6d) => ZOOM_OUT,
                (true, false, 0x30) => ZOOM_RESET,
                (false, _, 0x1b) if self.job.is_some() => STOP,
                (false, false, 0x23) if GetFocus() == self.edit => END,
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
            TABS => {
                // SAFETY: synchronous query of the live tab control.
                let selected = unsafe { send(self.tabs, TCM_GETCURSEL, 0, 0) };
                self.set_tab(Tab::from_index(selected));
            }
            OPEN if self.job.is_none() => {
                self.set_tab(Tab::File);
                match dialogs::file(self.window, None) {
                    Ok(Some(path)) => self.choose(path),
                    Ok(None) => {}
                    Err(error) => {
                        self.fail("Không mở được hộp thoại chọn tệp.", &error.to_string())
                    }
                }
            }
            SOURCE => self.source_changed(),
            REFRESH => self.refresh_devices(),
            SUBTITLES => self.toggle_subtitles(),
            TOPMOST => {
                let value = !subtitles::topmost(self.sub);
                subtitles::set_topmost(self.sub, value);
                self.controls();
            }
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
            COPY => {
                let text = desktop_text(&self.cues, false);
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
            RECORD if self.job.is_none() => {
                settings::write(settings::RECORD, u32::from(self.record_checked()));
                self.live_show_banner();
            }
            AUX1 | AUX2 => {
                let index = usize::from(id == AUX2);
                if let Some((aux, _)) = self.banner.actions[index] {
                    self.run_aux(aux);
                }
            }
            x if x == SUBTITLE_CLOSED as usize => self.controls(),
            x if x == WM_CLOSE as usize => self.close(),
            x if x == WM_SIZE as usize => self.layout(false),
            x if x == WM_DPICHANGED as usize || x == WM_SETTINGCHANGE as usize => {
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
            Aux::MicOff => {
                if let Some(Mode::Live {
                    mic_stop: Some(stop),
                    updates,
                }) = self.job.as_ref().map(|job| &job.mode)
                {
                    let cutoff = super::super::live_capture::now().unwrap_or(1);
                    updates.mic_muted_at.store(cutoff, Ordering::Release);
                    stop.store(true, Ordering::Release);
                }
                self.live_show_banner();
            }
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
            // Running work is bound to the tab that started it; snap back.
            // SAFETY: synchronous messages to the live tab control.
            unsafe {
                send(
                    self.tabs,
                    TCM_SETCURSEL,
                    usize::from(self.tab == Tab::Live),
                    0,
                );
            }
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
        // SAFETY: both windows are owned by this UI thread; DestroyWindow
        // saves the subtitle settings through its WM_DESTROY handler.
        unsafe {
            send(self.tabs, TCM_SETCURSEL, usize::from(tab == Tab::Live), 0);
            if tab == Tab::File && subtitles::is_open(self.sub) {
                let _ = DestroyWindow(self.sub);
                self.sub = HWND::default();
            }
        }
        settings::write(settings::TAB, u32::from(tab == Tab::Live));
        if tab == Tab::Live {
            self.refresh_devices();
        }
        self.controls();
        self.layout(false);
        self.initialised = true;
    }

    pub(super) fn tick(&mut self) {
        self.poll();
        self.clock_tick();
        self.scroll_button();
    }
}
