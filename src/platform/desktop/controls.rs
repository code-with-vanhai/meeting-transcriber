use super::*;
use windows::core::PWSTR;

impl Ui {
    pub(super) fn new(window: HWND) -> windows::core::Result<Self> {
        // SAFETY: this thread owns the parent and all control classes and titles are static.
        let child = |class, title, style, ex, id| unsafe {
            CreateWindowExW(
                ex,
                class,
                title,
                WS_CHILD | WS_VISIBLE | style,
                0,
                0,
                0,
                0,
                Some(window),
                Some(HMENU(id as _)),
                None,
                None,
            )
        };
        let plain = WINDOW_STYLE(0);
        let none = WINDOW_EX_STYLE(0);
        let noprefix = WINDOW_STYLE(windows::Win32::System::SystemServices::SS_NOPREFIX.0);
        let label = |title, style| child(w!("STATIC"), title, style | noprefix, none, 0);
        let button = |title, id| {
            let handle = child(
                w!("BUTTON"),
                title,
                WS_TABSTOP | WINDOW_STYLE(BS_OWNERDRAW as u32),
                none,
                id,
            )?;
            chrome::install(handle)?;
            Ok::<_, windows::core::Error>(handle)
        };
        let combo = |id| {
            let handle = child(
                w!("COMBOBOX"),
                w!(""),
                WS_TABSTOP
                    | WS_VSCROLL
                    | WINDOW_STYLE((CBS_DROPDOWNLIST | CBS_OWNERDRAWFIXED | CBS_HASSTRINGS) as u32),
                none,
                id,
            )?;
            chrome::install_combo(handle)?;
            Ok::<_, windows::core::Error>(handle)
        };
        // Win32 creation order is the keyboard tab order.
        let end;
        let mut ui = Self {
            window,
            tips: child(
                TOOLTIPS_CLASSW,
                w!(""),
                WINDOW_STYLE(TTS_ALWAYSTIP | TTS_NOPREFIX),
                none,
                0,
            )?,
            tab_live: button(w!("Trực tiếp"), TABS_LIVE)?,
            tab_file: button(w!("Tệp"), TABS_FILE)?,
            tab: Tab::File,
            chat_tab: Tab::File,
            label: label(
                w!("Chưa chọn tệp WAV hoặc MP4"),
                WINDOW_STYLE(windows::Win32::System::SystemServices::SS_PATHELLIPSIS.0),
            )?,
            open: button(w!("Chọn tệp…"), OPEN)?,
            source: combo(SOURCE)?,
            refresh: button(w!("Làm mới thiết bị loa"), REFRESH)?,
            language_label: label(w!("Ngôn ngữ trong tệp"), plain)?,
            language: combo(LANGUAGE)?,
            source_hint: label(
                w!("Thu mọi âm thanh phát ra loa, gồm cả ứng dụng khác."),
                plain,
            )?,
            record: button(w!("Lưu bản ghi âm"), RECORD)?,
            record_on: settings::read(settings::RECORD) == Some(1),
            run_dot: label(w!("●"), plain)?,
            run_label: label(
                w!(""),
                WINDOW_STYLE(windows::Win32::System::SystemServices::SS_ENDELLIPSIS.0),
            )?,
            run_hint: label(
                w!(""),
                WINDOW_STYLE(windows::Win32::System::SystemServices::SS_NOPREFIX.0),
            )?,
            progress: child(PROGRESS_CLASSW, w!(""), plain, none, 0)?,
            status: label(
                w!(""),
                WINDOW_STYLE(windows::Win32::System::SystemServices::SS_NOPREFIX.0),
            )?,
            details: button(w!("Chi tiết"), DETAILS)?,
            aux1: button(w!(""), AUX1)?,
            aux2: button(w!(""), AUX2)?,
            error_text: child(
                w!("EDIT"),
                w!(""),
                WS_TABSTOP | WS_VSCROLL | WINDOW_STYLE((ES_MULTILINE | ES_READONLY) as u32),
                WS_EX_CLIENTEDGE,
                ERROR_TEXT,
            )?,
            edit: {
                let view = chat_view::create(window)?;
                end = chat_view::end_button(view)?;
                view
            },
            copy: button(w!("Sao chép"), COPY)?,
            txt: button(w!("Xuất TXT"), TXT)?,
            srt: button(w!("Xuất SRT"), SRT)?,
            subtitles: button(w!("Phụ đề tách rời"), SUBTITLES)?,
            start: button(w!("Chép lời"), START)?,
            stop: button(w!("Dừng"), STOP)?,
            end,
            font: HFONT::default(),
            font_height: 0,
            run_line_height: 0,
            text_scale: 100,
            input: None,
            source_path: None,
            job: None,
            cues: Vec::new(),
            partial: [None, None],
            unsaved: false,
            closing: false,
            banner: Banner::plain("Chọn tệp để bắt đầu."),
            log_notice: false,
            expanded: false,
            sub: HWND::default(),
            live: live::Live::default(),
            initialised: false,
        };
        // SAFETY: the combo messages synchronously copy static strings into a live control.
        unsafe {
            for language in [w!("Tiếng Việt"), w!("English")] {
                send(ui.language, CB_ADDSTRING, 0, language.0 as isize);
            }
            send(ui.language, CB_SETCURSEL, 0, 0);
            send(ui.progress, PBM_SETRANGE32, 0, 100);
            BANNER.set((ui.status.0 as usize, Kind::Neutral));
            COLORS.with(|colors| {
                let mut colors = colors.borrow_mut();
                for control in [ui.label, ui.language_label, ui.error_text] {
                    colors.insert(control.0 as usize, (Kind::Face, Kind::Neutral));
                }
                colors.insert(ui.source_hint.0 as usize, (Kind::Face, Kind::Dim));
                colors.insert(ui.run_hint.0 as usize, (Kind::Card, Kind::Dim));
                colors.insert(ui.run_label.0 as usize, (Kind::Card, Kind::Neutral));
                colors.insert(ui.run_dot.0 as usize, (Kind::Card, Kind::Accent));
            });
        }
        ui.tips();
        ui.layout(true);
        ui.controls();
        Ok(ui)
    }

    fn tips(&self) {
        let items = [
            (self.open, w!("Chọn tệp WAV hoặc MP4 (Ctrl+O)")),
            (self.start, w!("Bắt đầu (Ctrl+Enter)")),
            (self.stop, w!("Dừng, giữ phần đã chép (Esc)")),
            (self.end, w!("Về cuối bản chép (End)")),
            (
                self.copy,
                w!("Sao chép văn bản (Ctrl+Shift+C; Ctrl+C khi chưa chọn)"),
            ),
            (self.txt, w!("Lưu bản chép dạng TXT (Ctrl+S)")),
            (self.srt, w!("Lưu bản chép dạng SRT (Ctrl+Shift+S)")),
            (self.subtitles, w!("Mở cửa sổ phụ đề tách rời")),
            (self.refresh, w!("Quét lại thiết bị phát âm thanh")),
        ];
        // SAFETY: the tooltip copies each info rectangle; referenced caption strings are static.
        unsafe {
            send(
                self.tips,
                TTM_SETMAXTIPWIDTH,
                0,
                (400 * GetDpiForWindow(self.window) / 96) as isize,
            );
            for (control, text) in items {
                let info = TTTOOLINFOW {
                    cbSize: size_of::<TTTOOLINFOW>() as u32,
                    uFlags: TTF_IDISHWND | TTF_SUBCLASS,
                    hwnd: self.window,
                    uId: control.0 as usize,
                    lpszText: PWSTR(text.as_ptr() as *mut u16),
                    ..Default::default()
                };
                send(
                    self.tips,
                    TTM_ADDTOOLW,
                    0,
                    &info as *const TTTOOLINFOW as isize,
                );
            }
        }
    }

    pub(super) fn controls(&mut self) {
        let running = self.job.is_some();
        let file = self.tab == Tab::File;
        let has_text = !self.cues.is_empty();
        let blocked = self.live.model_missing;
        let detail = self.banner.detail.is_some();
        let has_banner = self.banner_visible();
        let can_start = if file {
            self.input.is_some()
        } else {
            self.live_selected().is_some() && !blocked
        };
        let can_stop = self
            .job
            .as_ref()
            .is_some_and(|job| !job.stop.load(Ordering::Relaxed));
        let empty = if file {
            (
                "Chọn tệp để bắt đầu.",
                "Chấp nhận tệp WAV hoặc MP4. Mở nhanh: Ctrl+O.",
            )
        } else if blocked {
            (
                "Chưa thể chép lời.",
                "Đặt mô hình vào thư mục models rồi mở lại ứng dụng.",
            )
        } else if self.record_on {
            (
                "Cuộc trò chuyện sẽ hiện ở đây.",
                "Bấm Bắt đầu để thu và chép lời.",
            )
        } else {
            ("Cuộc trò chuyện sẽ hiện ở đây.", "Bấm Bắt đầu để chép lời.")
        };
        chat_view::empty(self.edit, empty);
        // SAFETY: these controls belong to the current UI thread, and all message arguments are scalar.
        unsafe {
            for (control, visible) in [
                (self.label, file),
                (self.open, file),
                (self.language_label, file && !running),
                (self.source, !file && !running),
                (self.source_hint, !file && !running),
                (self.refresh, !file && !running),
                (self.language, !running),
                (self.record, !file && !running),
                (self.run_dot, !file && running),
                (self.run_label, !file && running),
                (self.run_hint, !file && running),
                (self.progress, file && running),
                (self.start, !running),
                (self.stop, running),
                (self.status, has_banner),
                (self.details, detail),
                (self.error_text, self.expanded && detail),
                (self.aux1, self.banner.actions[0].is_some()),
                (self.aux2, self.banner.actions[1].is_some()),
            ] {
                if !visible && GetFocus() == control {
                    let _ = SetFocus(Some(self.edit));
                }
                let _ = ShowWindow(control, if visible { SW_SHOW } else { SW_HIDE });
            }
            for (control, enabled) in [
                (self.tab_live, !running || !file),
                (self.tab_file, !running || file),
                (self.open, !running),
                (self.start, can_start && !running),
                (self.stop, can_stop),
                (self.refresh, !running),
                (self.source, !running && self.live_has_devices()),
                (self.record, !running),
                (self.language, !running),
                (self.subtitles, !file),
                (self.copy, has_text && (!file || !running)),
                (self.txt, !running && has_text),
                (self.srt, !running && has_text),
            ] {
                let _ = EnableWindow(control, enabled);
            }
            BANNER.set((self.status.0 as usize, self.banner.kind));
            for control in [
                self.window,
                self.tab_live,
                self.tab_file,
                self.record,
                self.status,
            ] {
                let _ = InvalidateRect(Some(control), None, control == self.window);
            }
        }
        self.scroll_button();
    }

    pub(super) fn banner_visible(&self) -> bool {
        self.log_notice || self.base_banner_visible()
    }

    pub(super) fn base_banner_visible(&self) -> bool {
        crate::core::diagnostics::base_banner_visible(
            self.tab == Tab::File,
            self.job.is_some(),
            self.banner.kind == Kind::Neutral,
            self.banner.detail.is_some() || self.banner.actions.iter().any(Option::is_some),
        )
    }

    pub(super) fn scroll_button(&self) {
        // SAFETY: all focus and visibility operations refer to this thread's live children.
        unsafe {
            let visible = chat_view::scrolled_up(self.edit);
            if !visible && GetFocus() == self.end {
                let _ = SetFocus(Some(self.edit));
            }
            let _ = ShowWindow(self.end, if visible { SW_SHOW } else { SW_HIDE });
        }
    }
}
