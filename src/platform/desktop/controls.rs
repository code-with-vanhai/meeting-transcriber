use super::*;
use windows::core::{w, PWSTR};

impl Ui {
    pub(super) fn new(window: HWND) -> windows::core::Result<Self> {
        let child = |class, title, style, ex, id| {
            // SAFETY: parent is owned by this thread; predefined control classes and titles are static.
            unsafe {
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
            }
        };
        let no_style = WINDOW_STYLE(0);
        let none = WINDOW_EX_STYLE(0);
        let noprefix = WINDOW_STYLE(windows::Win32::System::SystemServices::SS_NOPREFIX.0);
        let label = |title, style| child(w!("STATIC"), title, style | noprefix, none, 0);
        let button = |title, id| child(w!("BUTTON"), title, WS_TABSTOP, none, id);
        let check = |title, id| {
            child(
                w!("BUTTON"),
                title,
                WS_TABSTOP | WINDOW_STYLE(BS_AUTOCHECKBOX as u32),
                none,
                id,
            )
        };
        let edit = |style, ex, id| child(w!("EDIT"), w!(""), style | noprefix, ex, id);
        // Creation order is the Tab order required by the spec.
        let mut ui = Self {
            window,
            tips: child(
                TOOLTIPS_CLASSW,
                w!(""),
                WINDOW_STYLE(TTS_ALWAYSTIP | TTS_NOPREFIX),
                none,
                0,
            )?,
            tabs: child(WC_TABCONTROLW, w!(""), WS_TABSTOP, none, TABS)?,
            tab: Tab::File,
            label: label(
                w!("Kéo thả WAV hoặc MP4 vào đây"),
                WINDOW_STYLE(windows::Win32::System::SystemServices::SS_PATHELLIPSIS.0),
            )?,
            open: button(w!("Chọn tệp…"), OPEN)?,
            source_label: label(w!("Tiếng loa máy tính"), no_style)?,
            source_hint: label(
                w!("Thu mọi âm thanh phát ra loa, gồm cả ứng dụng khác"),
                no_style,
            )?,
            source: child(
                w!("COMBOBOX"),
                w!(""),
                WS_TABSTOP | WS_VSCROLL | WINDOW_STYLE(CBS_DROPDOWNLIST as u32),
                none,
                SOURCE,
            )?,
            refresh: button(w!("Làm mới"), REFRESH)?,
            subtitles: button(w!("Phụ đề tách rời"), SUBTITLES)?,
            topmost: check(w!("Luôn trên cùng"), TOPMOST)?,
            mic: check(w!("Thêm micro của tôi"), MIC)?,
            record: check(w!("Lưu bản ghi âm"), RECORD)?,
            language_label: label(w!("Ngôn ngữ"), no_style)?,
            language: child(
                w!("COMBOBOX"),
                w!(""),
                WS_TABSTOP | WS_VSCROLL | WINDOW_STYLE(CBS_DROPDOWNLIST as u32),
                none,
                LANGUAGE,
            )?,
            start: button(w!("Chép lời"), START)?,
            stop: button(w!("Dừng"), STOP)?,
            details: button(w!("Chi tiết"), DETAILS)?,
            aux1: button(w!(""), AUX1)?,
            aux2: button(w!(""), AUX2)?,
            copy: button(w!("Sao chép"), COPY)?,
            txt: button(w!("Xuất TXT…"), TXT)?,
            srt: button(w!("Xuất SRT…"), SRT)?,
            edit: edit(
                WS_TABSTOP
                    | WS_VSCROLL
                    | WINDOW_STYLE((ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL) as u32),
                WS_EX_CLIENTEDGE,
                EDIT,
            )?,
            end: child(
                w!("BUTTON"),
                w!("Về cuối"),
                WS_TABSTOP | WINDOW_STYLE(BS_OWNERDRAW as u32),
                none,
                END,
            )?,
            partial_box: edit(
                WS_VSCROLL | WINDOW_STYLE((ES_MULTILINE | ES_READONLY) as u32),
                WS_EX_CLIENTEDGE,
                120,
            )?,
            progress: child(PROGRESS_CLASSW, w!(""), no_style, none, 0)?,
            status: child(w!("STATIC"), w!(""), noprefix, WS_EX_STATICEDGE, 121)?,
            error_text: edit(
                WS_TABSTOP | WS_VSCROLL | WINDOW_STYLE((ES_MULTILINE | ES_READONLY) as u32),
                WS_EX_CLIENTEDGE,
                ERROR_TEXT,
            )?,
            transcript_label: label(w!("Bản chép"), no_style)?,
            font: HFONT::default(),
            font_height: 0,
            text_scale: 100,
            input: None,
            source_path: None,
            job: None,
            cues: Vec::new(),
            partial: None,
            partial_at: None,
            unsaved: false,
            closing: false,
            banner: Banner::plain("Chọn tệp để bắt đầu."),
            expanded: false,
            sub: HWND::default(),
            live: live::Live::default(),
            initialised: false,
        };
        // SAFETY: all messages are synchronous; string pointers remain valid until return.
        unsafe {
            for language in [w!("Tiếng Việt"), w!("English")] {
                send(ui.language, CB_ADDSTRING, 0, language.0 as isize);
            }
            send(ui.language, CB_SETCURSEL, 0, 0);
            send(ui.edit, EM_SETLIMITTEXT, i32::MAX as usize, 0);
            send(ui.progress, PBM_SETRANGE32, 0, 100);
            for (index, item) in [w!("Tệp"), w!("Trực tiếp")].into_iter().enumerate() {
                let mut text: Vec<u16> = String::from_utf16_lossy(item.as_wide())
                    .encode_utf16()
                    .chain(Some(0))
                    .collect();
                let info = TCITEMW {
                    mask: TCIF_TEXT,
                    pszText: PWSTR(text.as_mut_ptr()),
                    ..Default::default()
                };
                send(
                    ui.tabs,
                    TCM_INSERTITEMW,
                    index,
                    &info as *const TCITEMW as isize,
                );
            }
            BANNER.with(|b| b.set((ui.status.0 as usize, Kind::Neutral)));
            COLORS.with(|colors| {
                let mut colors = colors.borrow_mut();
                let window_text = (Kind::Window, Kind::Neutral);
                for control in [
                    ui.label,
                    ui.source_label,
                    ui.source_hint,
                    ui.language_label,
                    ui.transcript_label,
                ] {
                    colors.insert(control.0 as usize, window_text);
                }
                colors.insert(ui.edit.0 as usize, (Kind::Face, Kind::Neutral));
                colors.insert(ui.error_text.0 as usize, (Kind::Face, Kind::Neutral));
                colors.insert(ui.partial_box.0 as usize, (Kind::Face, Kind::Partial));
            });
        }
        end_button::install(ui.end)?;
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
            (
                self.topmost,
                w!("Giữ cửa sổ phụ đề trên cùng (Ctrl+Plus/Minus/0 đổi cỡ chữ)"),
            ),
        ];
        // SAFETY: synchronous tooltip messages; strings are static.
        unsafe {
            let width = 400 * GetDpiForWindow(self.window) as usize / 96;
            send(self.tips, TTM_SETMAXTIPWIDTH, 0, width as isize);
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

    /// Enables, disables, shows and hides every control from the current state.
    pub(super) fn controls(&mut self) {
        let running = self.job.is_some();
        let file = self.tab == Tab::File;
        let has_text = !self.cues.is_empty();
        // SAFETY: each handle is a live control owned by this UI thread.
        unsafe {
            for (control, visible) in [
                (self.label, file),
                (self.open, file),
                (self.source_label, !file),
                (self.source_hint, !file),
                (self.source, !file),
                (self.refresh, !file),
                (self.subtitles, !file),
                (self.topmost, !file),
                (self.mic, !file),
                (self.record, !file),
                (self.partial_box, !file),
            ] {
                let _ = ShowWindow(control, if visible { SW_SHOW } else { SW_HIDE });
            }
            let _ = EnableWindow(self.open, !running);
            let can_start = if file {
                self.input.is_some()
            } else {
                self.live_selected().is_some()
            };
            let _ = EnableWindow(self.start, !running && can_start);
            let _ = EnableWindow(self.refresh, !running);
            let _ = EnableWindow(self.source, !running && self.live_has_devices());
            let _ = EnableWindow(self.mic, !running);
            let _ = EnableWindow(self.record, !running);
            let _ = EnableWindow(self.language, !running);
            let _ = EnableWindow(self.subtitles, !file && (running || has_text));
            send(
                self.topmost,
                BM_SETCHECK,
                usize::from(subtitles::topmost(self.sub)),
                0,
            );
            let _ = EnableWindow(self.topmost, subtitles::is_open(self.sub));
            let can_stop = self
                .job
                .as_ref()
                .is_some_and(|job| !job.stop.load(Ordering::Relaxed));
            if !can_stop && GetFocus() == self.stop {
                let _ = SetFocus(Some(self.edit));
            }
            let _ = EnableWindow(self.stop, can_stop);
            let _ = EnableWindow(self.copy, has_text);
            for control in [self.txt, self.srt] {
                let _ = EnableWindow(control, !running && has_text);
            }
            let detail = self.banner.detail.is_some();
            let _ = EnableWindow(self.details, detail);
            let focus = GetFocus();
            if (!self.expanded && focus == self.error_text) || (!detail && focus == self.details) {
                let _ = SetFocus(Some(self.edit));
            }
            for (control, visible) in [
                (self.details, detail),
                (self.error_text, self.expanded && detail),
                (self.aux1, self.banner.actions[0].is_some()),
                (self.aux2, self.banner.actions[1].is_some()),
            ] {
                let _ = ShowWindow(control, if visible { SW_SHOW } else { SW_HIDE });
            }
            BANNER.with(|b| b.set((self.status.0 as usize, self.banner.kind)));
            let _ = InvalidateRect(Some(self.status), None, true);
        }
        self.scroll_button();
    }

    /// The transcript viewport stays fixed when the end button appears or disappears.
    pub(super) fn scroll_button(&self) {
        // SAFETY: read-only queries on live controls.
        unsafe {
            let visible = !self.at_end() && unsafe_text_len(self.edit) != 0;
            if !visible && GetFocus() == self.end {
                let _ = SetFocus(Some(self.edit));
            }
            let _ = ShowWindow(self.end, if visible { SW_SHOW } else { SW_HIDE });
        }
    }
}
