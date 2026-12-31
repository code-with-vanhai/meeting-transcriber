use super::*;

impl Ui {
    pub(super) fn choose(&mut self, path: PathBuf) {
        if self.job.is_some() {
            return;
        }
        self.set_tab(Tab::File);
        if !path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("wav") || e.eq_ignore_ascii_case("mp4"))
        {
            diagnostics::event(
                0,
                format_args!("event=file_rejected reason=unsupported_format error_code=0"),
            );
            self.fail("Chọn một tệp WAV hoặc MP4.", &path.to_string_lossy());
            return;
        }
        set(self.label, &path.to_string_lossy());
        self.input = Some(path);
        set(self.start, "Chép lời");
        self.status("Sẵn sàng (Ctrl+Enter để chép lời).");
        self.controls();
    }

    pub(super) fn language(&self) -> Language {
        // SAFETY: synchronous query of a live combo box.
        let selected = unsafe { send(self.language, CB_GETCURSEL, 0, 0) };
        if selected.0 == 1 {
            Language::English
        } else {
            Language::Vietnamese
        }
    }

    /// Shared by file and live: confirms the previous transcript may be replaced,
    /// clears it and spawns `body` on a worker thread with a fresh stop flag.
    pub(super) fn begin(
        &mut self,
        mode: Mode,
        body: impl FnOnce(&AtomicBool, &mpsc::SyncSender<Event>, u64) + Send + 'static,
    ) -> bool {
        if !self.confirm_discard() {
            return false;
        }
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, inbox) = mpsc::sync_channel(16);
        let worker_stop = Arc::clone(&stop);
        let log_id = diagnostics::session();
        let spawned = thread::Builder::new()
            .name("transcription".into())
            .spawn(move || body(&worker_stop, &tx, log_id));
        if let Err(error) = spawned {
            diagnostics::event(
                log_id,
                format_args!(
                    "event=worker_start_error error_code={}",
                    diagnostics::error_code(&error)
                ),
            );
            self.fail("Không bắt đầu được tác vụ.", &error.to_string());
            return false;
        }
        self.live.lost_banner = None;
        self.cues.clear();
        self.partial = [None, None];
        self.chat_tab = self.tab;
        chat_view::reset(self.edit);
        self.show_subtitles("");
        self.unsaved = false;
        self.expanded = false;
        self.job = Some(Job {
            inbox,
            stop,
            mode,
            log_id,
        });
        self.controls();
        self.layout(false);
        // SAFETY: stop is now enabled and belongs to this UI thread.
        unsafe {
            let _ = SetFocus(Some(self.stop));
        }
        true
    }

    pub(super) fn launch(&mut self) {
        let Some(input) = self.input.clone() else {
            return;
        };
        let lang = self.language();
        let source = input.clone();
        if !self.begin(Mode::File { duration: None }, move |stop, tx, log_id| {
            worker::run(&input, lang, stop, tx, log_id)
        }) {
            return;
        }
        self.source_path = Some(source);
        self.status("Đang tải mô hình…");
        self.bar(None);
    }

    pub(super) fn stop(&mut self) {
        if let Some(job) = &self.job {
            job.stop.store(true, Ordering::Relaxed);
            if matches!(job.mode, Mode::Live { .. }) {
                self.live_show_banner();
            } else {
                self.status("Đang dừng… giữ phần đã chép.");
            }
            self.controls();
        }
    }

    /// Drains worker events at most four times a second for partial text.
    pub(super) fn poll(&mut self) {
        let mut latest = None;
        loop {
            let received = match self.job.as_ref() {
                Some(job) => match &job.mode {
                    Mode::Live { updates, .. } => updates
                        .mailbox
                        .take()
                        .map_or_else(|| job.inbox.try_recv(), |update| Ok(Event::Live(update))),
                    Mode::File { .. } => job.inbox.try_recv(),
                },
                None => return,
            };
            let event = match received {
                Ok(event) => event,
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.finish(Err(io::Error::other("Tác vụ kết thúc bất thường.")), false);
                    return;
                }
            };
            let (file, stopping) = match self
                .job
                .as_ref()
                .map(|j| (&j.mode, j.stop.load(Ordering::Relaxed)))
            {
                Some((Mode::File { .. }, s)) => (true, s),
                Some((Mode::Live { .. }, s)) => (false, s),
                None => return,
            };
            match event {
                Event::Running(total) if file => {
                    if let Some(Mode::File { duration, .. }) =
                        self.job.as_mut().map(|j| &mut j.mode)
                    {
                        *duration = total;
                    }
                    if !stopping {
                        self.file_progress_banner("Đang đọc và chép âm thanh…");
                        self.bar(total.map(|_| 0));
                    }
                }
                Event::Progress(elapsed, cues) if file => {
                    self.file_progress(elapsed, cues, stopping)
                }
                Event::Live(update) if !file => {
                    self.live_event(update.elapsed, update.gaps);
                    if !update.finals.is_empty() {
                        let first = self.cues.is_empty();
                        self.cues.extend(update.finals);
                        self.unsaved = true;
                        if first {
                            self.controls();
                        }
                    }
                    latest = Some(update.partial);
                }
                Event::Recording(update) if !file => self.recording_event(update),
                Event::MicDevice(name) if !file => self.mic_device(name),
                Event::Finished(cues, result, stopped) => {
                    self.settle(&cues);
                    self.finish(result, stopped);
                    return;
                }
                _ => {}
            }
        }
        if let Some(mut partial) = latest {
            if self.mic_unavailable() {
                partial[1] = None;
            }
            self.partial = partial;
            self.update_chat(None);
            self.show_subtitles(self.partial_text());
        }
    }

    fn file_progress(&mut self, elapsed: u64, cues: Vec<Cue>, stopping: bool) {
        let Some(job) = &mut self.job else { return };
        let Mode::File { duration } = &mut job.mode else {
            return;
        };
        let total = duration.filter(|&total| elapsed <= total);
        let overrun = total.is_none() && duration.take().is_some();
        if !cues.is_empty() {
            self.cues.extend(cues);
            self.update_chat(None);
            self.unsaved = true;
            self.controls();
        }
        if !stopping && self.banner.kind == Kind::Neutral {
            if overrun {
                self.bar(None);
            }
            if let Some(total) = total {
                let percent = (u128::from(elapsed) * 100 / u128::from(total)).min(99) as usize;
                self.file_progress_banner(&format!(
                    "Đang chép: {percent}% · {} / {}",
                    clock(elapsed),
                    clock(total)
                ));
                // SAFETY: the live progress control has a known 0–100 range.
                unsafe {
                    send(self.progress, PBM_SETPOS, percent, 0);
                }
            } else {
                self.file_progress_banner(&format!(
                    "Đã xử lý {} · không rõ tổng thời lượng",
                    clock(elapsed)
                ));
            }
        }
    }

    /// Applies the worker's final list without rewriting or reordering lines
    /// already shown: only a suffix is appended when the prefix matches.
    fn settle(&mut self, finals: &[Cue]) {
        self.partial = [None, None];
        match desktop_text_suffix(&self.cues, finals) {
            Some(extra) => self.cues.extend(extra.iter().cloned()),
            None => {
                self.cues = finals.to_vec();
                chat_view::reset(self.edit);
            }
        }
        self.update_chat(None);
        self.show_subtitles("");
        self.unsaved = !self.cues.is_empty();
    }

    fn finish(&mut self, result: io::Result<()>, stopped: bool) {
        if let Some(job) = &self.job {
            let reason = if result.is_err() {
                "error"
            } else if self.closing {
                "window_close"
            } else if stopped {
                "user_stop"
            } else {
                "completed"
            };
            let error = result.as_ref().err();
            let code = error.map_or(0, diagnostics::error_code);
            let kind = diagnostics::error_kind(error);
            diagnostics::event(
                job.log_id,
                format_args!("event=job_stop reason={reason} error_code={code} error_kind={kind}"),
            );
        }
        let live = matches!(self.job.as_ref().map(|j| &j.mode), Some(Mode::Live { .. }));
        self.job = None;
        if live {
            subtitles::close(&mut self.sub);
            self.live_finish(result, stopped);
        } else {
            self.finish_file(result, stopped);
        }
        self.controls();
        self.layout(false);
        if std::mem::take(&mut self.closing) {
            self.close();
        }
    }

    fn finish_file(&mut self, result: io::Result<()>, stopped: bool) {
        self.bar(Some(if result.is_ok() && !stopped { 100 } else { 0 }));
        set(
            self.start,
            if result.is_ok() {
                "Chép lại"
            } else {
                "Chép lời"
            },
        );
        match result {
            Err(error) if error.kind() == io::ErrorKind::NotFound => self.fail(
                "Thiếu mô hình trong thư mục models cạnh ứng dụng.",
                &error.to_string(),
            ),
            Err(error) => self.fail(
                "Không chép hết tệp. Kiểm tra chi tiết hoặc chọn tệp khác.",
                &error.to_string(),
            ),
            Ok(()) if stopped => self.success("✓ Đã dừng. Phần đã chép được giữ lại."),
            Ok(()) if self.cues.is_empty() => self.status("Đã xử lý xong; không nhận ra lời nói."),
            Ok(()) => self.success("✓ Đã chép xong; chưa xuất tệp nào."),
        }
    }

    pub(super) fn bar(&self, percent: Option<usize>) {
        // SAFETY: the progress window is owned by this thread; only its marquee style bit changes.
        unsafe {
            let style = GetWindowLongW(self.progress, GWL_STYLE) as u32;
            let style = if percent.is_none() {
                style | PBS_MARQUEE
            } else {
                style & !PBS_MARQUEE
            };
            SetWindowLongW(self.progress, GWL_STYLE, style as i32);
            send(
                self.progress,
                PBM_SETMARQUEE,
                usize::from(percent.is_none()),
                0,
            );
            if let Some(percent) = percent {
                send(self.progress, PBM_SETPOS, percent, 0);
            }
        }
    }

    pub(super) fn update_chat(&self, event: Option<&str>) {
        chat_view::update(self.edit, self.chat_tab, &self.cues, &self.partial, event);
        self.scroll_button();
    }

    pub(super) fn scroll_end(&self) {
        chat_view::end(self.edit);
        self.scroll_button();
    }

    pub(super) fn show_subtitles(&self, partial: &str) {
        if !subtitles::is_open(self.sub) {
            return;
        }
        let older = self.cues.iter().nth_back(1).map_or("", |c| c.text.as_str());
        let latest = self.cues.last().map_or("", |c| c.text.as_str());
        subtitles::text(self.sub, [older, latest], partial);
    }

    pub(super) fn status(&mut self, text: &str) {
        let banner = Banner::plain(text);
        self.apply_banner(banner);
    }

    pub(super) fn success(&mut self, text: &str) {
        self.apply_banner(Banner {
            kind: Kind::Success,
            ..Banner::plain(text)
        });
    }

    pub(super) fn banner_text(&self) -> std::borrow::Cow<'_, str> {
        crate::core::diagnostics::banner_text(
            &self.banner.text,
            self.base_banner_visible(),
            self.log_notice,
        )
    }

    fn file_progress_banner(&mut self, text: &str) {
        self.update_banner(Banner::plain(text), true);
    }

    pub(super) fn apply_banner(&mut self, banner: Banner) {
        self.update_banner(banner, false);
    }

    fn update_banner(&mut self, banner: Banner, keep_log_notice: bool) {
        if self.banner.text != banner.text || self.banner.kind != banner.kind {
            let level = match banner.kind {
                Kind::Warning => Some("warning"),
                Kind::Error => Some("error"),
                Kind::Success => Some("success"),
                _ => None,
            };
            if let Some(level) = level {
                diagnostics::event(
                    self.job.as_ref().map_or(0, |job| job.log_id),
                    format_args!(
                        "event=banner level={level} detail={}",
                        banner.detail.is_some()
                    ),
                );
            }
        }
        let visible = self.banner_visible();
        let notice_cleared = !keep_log_notice && std::mem::take(&mut self.log_notice);
        let relayout = notice_cleared
            || self.banner.text != banner.text
            || self.banner.kind != banner.kind
            || self.banner.detail.is_some() != banner.detail.is_some()
            || self.banner.actions.map(|a| a.map(|x| x.0 as u8))
                != banner.actions.map(|a| a.map(|x| x.0 as u8));
        if banner.detail.is_none() {
            self.expanded = false;
        }
        self.banner = banner;
        set(self.status, &self.banner_text());
        if let Some(detail) = &self.banner.detail {
            set(self.error_text, detail);
        }
        set(
            self.details,
            if self.expanded {
                "Thu gọn"
            } else {
                "Chi tiết"
            },
        );
        for (index, control) in [self.aux1, self.aux2].into_iter().enumerate() {
            if let Some((_, label)) = self.banner.actions[index] {
                set(control, label);
            }
        }
        self.controls();
        if relayout || visible != self.banner_visible() {
            self.layout(false);
        }
    }

    pub(super) fn fail(&mut self, title: &str, error: &str) {
        let banner = Banner {
            kind: Kind::Error,
            text: format!("× {title}"),
            detail: Some(error.into()),
            actions: [None, None],
        };
        self.apply_banner(banner);
    }

    /// Re-renders the detail box after `expanded` changed.
    pub(super) fn show_error(&mut self) {
        if let Some(detail) = &self.banner.detail.clone() {
            set(self.error_text, detail);
        }
        set(
            self.details,
            if self.expanded {
                "Thu gọn"
            } else {
                "Chi tiết"
            },
        );
        self.controls();
        self.layout(false);
    }

    pub(super) fn export(&mut self, subtitles: bool) -> bool {
        let Some(source) = self.source_path.as_ref().filter(|_| !self.cues.is_empty()) else {
            return false;
        };
        let path = match dialogs::file(self.window, Some((source, subtitles))) {
            Ok(Some(path)) => path,
            Ok(None) => return false,
            Err(error) => {
                diagnostics::event(
                    0,
                    format_args!(
                        "event=save_dialog_error error_code={}",
                        diagnostics::error_code(&error)
                    ),
                );
                self.fail("Không mở được hộp thoại lưu.", &error.to_string());
                return false;
            }
        };
        let text = if subtitles {
            desktop_srt(&self.cues)
        } else {
            desktop_text(&self.cues, true)
        };
        let result = super::super::export_file::replace(&path, |file| {
            std::io::Write::write_all(file, text.as_bytes())
        });
        match result {
            Ok(()) => {
                self.unsaved = false;
                self.live.lost_banner = None;
                diagnostics::event(
                    0,
                    format_args!(
                        "event=export_result status=ok format={}",
                        if subtitles { "srt" } else { "txt" }
                    ),
                );
                self.success(&format!("✓ Đã xuất {}", path.display()));
                true
            }
            Err(error) => {
                diagnostics::event(
                    0,
                    format_args!(
                        "event=export_result status=error error_code={}",
                        diagnostics::error_code(&error)
                    ),
                );
                self.live.export_srt = subtitles;
                let banner = Banner {
                    kind: Kind::Error,
                    text: format!("× Không ghi được {}: {error}", path.display()),
                    detail: None,
                    actions: [Some((Aux::Relocate, "Chọn vị trí khác")), None],
                };
                self.apply_banner(banner);
                false
            }
        }
    }

    pub(super) fn confirm_discard(&mut self) -> bool {
        if !self.unsaved {
            return true;
        }
        match dialogs::unsaved(self.window) {
            Some(true) => self.export(false),
            Some(false) => true,
            _ => false,
        }
    }

    pub(super) fn close(&mut self) {
        if let Some(job) = &self.job {
            if let Mode::Live { updates, .. } = &job.mode {
                updates.closing.store(true, Ordering::Relaxed);
            }
            self.closing = true;
            self.stop();
        } else if self.confirm_discard() {
            subtitles::close(&mut self.sub);
            // SAFETY: this thread owns the window and has no active worker.
            unsafe {
                let _ = DestroyWindow(self.window);
            }
        }
    }
}
