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
        body: impl FnOnce(&AtomicBool, &mpsc::SyncSender<Event>) + Send + 'static,
    ) -> bool {
        if !self.confirm_discard() {
            return false;
        }
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, inbox) = mpsc::sync_channel(16);
        let worker_stop = Arc::clone(&stop);
        let spawned = thread::Builder::new()
            .name("transcription".into())
            .spawn(move || body(&worker_stop, &tx));
        if let Err(error) = spawned {
            self.fail("Không bắt đầu được tác vụ.", &error.to_string());
            return false;
        }
        self.live.lost_banner = None;
        self.cues.clear();
        self.partial = None;
        self.show_partial(None);
        set(self.edit, "");
        self.unsaved = false;
        self.expanded = false;
        self.job = Some(Job { inbox, stop, mode });
        self.controls();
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
        if !self.begin(Mode::File { duration: None }, move |stop, tx| {
            worker::run(&input, lang, stop, tx)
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
            if let Mode::Live {
                mic_stop: Some(mic_stop),
                ..
            } = &job.mode
            {
                mic_stop.store(true, Ordering::Relaxed);
            }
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
                        self.status("Đang đọc và chép âm thanh…");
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
                        self.append(&desktop_text(&update.finals, false));
                        self.cues.extend(update.finals);
                        self.unsaved = true;
                        if first {
                            self.controls();
                        }
                    }
                    latest = Some(update.partial);
                }
                Event::Recording(update) if !file => self.recording_event(update),
                Event::Finished(cues, result, stopped) => {
                    self.settle(&cues);
                    self.finish(result, stopped);
                    return;
                }
                _ => {}
            }
        }
        if let Some(partial) = latest {
            self.show_partial(partial);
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
            self.append(&desktop_text(&cues, false));
            self.cues.extend(cues);
            self.unsaved = true;
            self.controls();
        }
        if !stopping && self.banner.kind == Kind::Neutral {
            if overrun {
                self.bar(None);
            }
            if let Some(total) = total {
                let percent = (u128::from(elapsed) * 100 / u128::from(total)).min(99) as usize;
                self.status(&format!(
                    "Đang chép: {percent}% · {} / {}",
                    clock(elapsed),
                    clock(total)
                ));
                // SAFETY: the live progress control has a known 0–100 range.
                unsafe {
                    send(self.progress, PBM_SETPOS, percent, 0);
                }
            } else {
                self.status(&format!(
                    "Đã xử lý {} · không rõ tổng thời lượng",
                    clock(elapsed)
                ));
            }
        }
    }

    /// Applies the worker's final list without rewriting or reordering lines
    /// already shown: only a suffix is appended when the prefix matches.
    fn settle(&mut self, finals: &[Cue]) {
        self.show_partial(None);
        self.partial = None;
        match desktop_text_suffix(&self.cues, finals) {
            Some(extra) if !extra.is_empty() => {
                self.cues.extend(extra.iter().cloned());
                let text = desktop_text(extra, false);
                self.append(&text);
            }
            Some(_) => {}
            None => {
                set(self.edit, &desktop_text(finals, false));
                self.cues = finals.to_vec();
                self.scroll_end();
            }
        }
        self.unsaved = !self.cues.is_empty();
    }

    fn finish(&mut self, result: io::Result<()>, stopped: bool) {
        let live = matches!(self.job.as_ref().map(|j| &j.mode), Some(Mode::Live { .. }));
        self.job = None;
        if live {
            self.live_finish(result, stopped);
        } else {
            self.finish_file(result, stopped);
        }
        self.controls();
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

    pub(super) fn append(&self, text: &str) {
        let wide: Vec<_> = text.encode_utf16().chain(Some(0)).collect();
        // SAFETY: synchronous edit messages; the wide buffer outlives EM_REPLACESEL.
        unsafe {
            let (a, b) = selection(self.edit);
            let line = send(self.edit, EM_GETFIRSTVISIBLELINE, 0, 0).0;
            let at_end = self.at_end();
            send(self.edit, WM_SETREDRAW, 0, 0);
            let len = unsafe_text_len(self.edit);
            send(self.edit, EM_SETSEL, len, len as isize);
            send(self.edit, EM_REPLACESEL, 0, wide.as_ptr() as isize);
            if a != b || !at_end {
                send(self.edit, EM_SETSEL, a as usize, b as isize);
                let current = send(self.edit, EM_GETFIRSTVISIBLELINE, 0, 0).0;
                send(self.edit, EM_LINESCROLL, 0, line - current);
            } else {
                send(self.edit, EM_SCROLLCARET, 0, 0);
            }
            send(self.edit, WM_SETREDRAW, 1, 0);
            let _ = InvalidateRect(Some(self.edit), None, true);
        }
    }

    pub(super) fn at_end(&self) -> bool {
        // SAFETY: read-only scroll query on a live control.
        unsafe {
            let mut scroll = SCROLLINFO {
                cbSize: size_of::<SCROLLINFO>() as u32,
                fMask: SIF_ALL,
                ..Default::default()
            };
            GetScrollInfo(self.edit, SB_VERT, &mut scroll).is_err()
                || i64::from(scroll.nPos) + i64::from(scroll.nPage) > i64::from(scroll.nMax)
        }
    }

    pub(super) fn scroll_end(&self) {
        // SAFETY: all edit operations are synchronous and use scalar arguments.
        unsafe {
            let len = unsafe_text_len(self.edit);
            send(self.edit, EM_SETSEL, len, len as isize);
            send(self.edit, EM_SCROLLCARET, 0, 0);
        }
        self.scroll_button();
    }

    /// Partial box and subtitle line, replaced in place and never scrolling.
    pub(super) fn show_partial(&mut self, partial: Option<Cue>) {
        let now = Instant::now();
        let text = match &partial {
            Some(cue) => cue.text.clone(),
            None => String::new(),
        };
        if let Some(at) = self.partial_at {
            if partial.is_some() && now.duration_since(at).as_millis() < 250 {
                return;
            }
        }
        self.partial_at = Some(now);
        self.partial = partial;
        let running = self.job.is_some();
        set(
            self.partial_box,
            if text.is_empty() && running {
                "đang nhận…"
            } else {
                &text
            },
        );
        self.show_subtitles(&text);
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

    pub(super) fn apply_banner(&mut self, banner: Banner) {
        let relayout = self.expanded
            || banner.detail.is_some()
            || self.banner.detail.is_some()
            || self.banner.actions.map(|a| a.map(|x| x.0 as u8))
                != banner.actions.map(|a| a.map(|x| x.0 as u8));
        self.expanded = false;
        self.banner = banner;
        let title = self.banner.text.clone();
        set(self.status, &title);
        if let Some(detail) = &self.banner.detail {
            set(self.error_text, detail);
        }
        set(self.details, "Chi tiết");
        for (index, control) in [self.aux1, self.aux2].into_iter().enumerate() {
            if let Some((_, label)) = self.banner.actions[index] {
                set(control, label);
            }
        }
        self.controls();
        if relayout {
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
                self.success(&format!("✓ Đã xuất {}", path.display()));
                true
            }
            Err(error) => {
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
            // SAFETY: this thread owns the window and has no active worker.
            unsafe {
                if subtitles::is_open(self.sub) {
                    subtitles::save(self.sub);
                    let _ = DestroyWindow(self.sub);
                }
                let _ = DestroyWindow(self.window);
            }
        }
    }
}
