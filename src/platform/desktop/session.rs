use super::*;

impl Ui {
    pub(super) fn choose(&mut self, path: PathBuf) {
        if self.job.is_some() {
            return;
        }
        if !path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("wav") || e.eq_ignore_ascii_case("mp4"))
        {
            self.fail("Chọn tệp WAV hoặc MP4.", &path.to_string_lossy());
            return;
        }
        set(self.label, &path.to_string_lossy());
        self.input = Some(path);
        set(self.start, "Chép lời");
        self.status("Sẵn sàng (Ctrl+Enter để chép lời).");
        self.controls();
    }

    pub(super) fn launch(&mut self) {
        let Some(input) = self.input.clone() else {
            return;
        };
        if !self.confirm_discard() {
            return;
        }
        // SAFETY: synchronous messages to live controls; timer belongs to the parent.
        let (lang, timer) = unsafe {
            let language = if send(self.language, CB_GETCURSEL, 0, 0).0 == 1 {
                Language::English
            } else {
                Language::Vietnamese
            };
            (language, SetTimer(Some(self.window), 1, 100, None))
        };
        if timer == 0 {
            self.fail("Không bắt đầu được tác vụ.", "Không tạo được bộ hẹn giờ.");
            return;
        }
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop);
        let source = input.clone();
        let (tx, inbox) = mpsc::channel();
        if let Err(error) = thread::Builder::new()
            .name("transcription".into())
            .spawn(move || worker::run(&input, lang, &worker_stop, &tx))
        {
            self.kill_timer();
            self.fail("Không bắt đầu được tác vụ.", &error.to_string());
            return;
        }
        self.job = Some(Job {
            inbox,
            stop,
            duration: None,
            source: Some(source),
        });
        self.status("Đang tải mô hình…");
        self.bar(None);
        self.controls();
        // SAFETY: stop is now enabled and belongs to this UI thread.
        unsafe {
            let _ = SetFocus(Some(self.stop));
        }
    }

    pub(super) fn kill_timer(&self) {
        // SAFETY: this ID was allocated on this window only.
        unsafe {
            let _ = KillTimer(Some(self.window), 1);
        }
    }

    pub(super) fn stop(&mut self) {
        if let Some(job) = &self.job {
            job.stop.store(true, Ordering::Relaxed);
            self.status("Đang dừng… giữ phần đã chép.");
            self.controls();
        }
    }

    pub(super) fn poll(&mut self) {
        while let Some(job) = &mut self.job {
            let event = match job.inbox.try_recv() {
                Ok(event) => event,
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.finish(Err(io::Error::other("Tác vụ kết thúc bất thường.")), false);
                    break;
                }
            };
            let stopping = job.stop.load(Ordering::Relaxed);
            match event {
                Event::Running(duration) => {
                    job.duration = duration;
                    if !stopping {
                        self.status("Đang đọc và chép âm thanh…");
                        self.bar(duration.map(|_| 0));
                    }
                }
                Event::Progress(elapsed, cues) => {
                    let duration = job.duration.filter(|&total| elapsed <= total);
                    let overrun = duration.is_none() && job.duration.take().is_some();
                    if !cues.is_empty() {
                        let first = job.source.take();
                        let text = desktop_text(&cues, false);
                        if let Some(source) = first {
                            self.source = Some(source);
                            self.cues = cues;
                            set(self.edit, &text);
                            self.scroll_end();
                        } else {
                            self.cues.extend(cues);
                            self.append(&text);
                        }
                        self.unsaved = true;
                        self.controls();
                    }
                    if !stopping && self.error.is_none() {
                        if overrun {
                            self.bar(None);
                        }
                        if let Some(total) = duration {
                            let percent =
                                (u128::from(elapsed) * 100 / u128::from(total)).min(99) as usize;
                            set(
                                self.status,
                                &format!(
                                    "Đang chép: {percent}% · {} / {}",
                                    clock(elapsed),
                                    clock(total)
                                ),
                            );
                            // SAFETY: the live progress control has known 0–100 range.
                            unsafe {
                                send(self.progress, PBM_SETPOS, percent, 0);
                            }
                        } else {
                            set(
                                self.status,
                                &format!("Đã xử lý {} · không rõ tổng thời lượng", clock(elapsed)),
                            );
                        }
                    }
                }
                Event::Finished(cues, result, stopped) => {
                    let first = job.source.take();
                    // An empty failed/stopped attempt with no published cues
                    // must not replace the previous transcript or its source.
                    if first.is_none() || !cues.is_empty() || (result.is_ok() && !stopped) {
                        if let Some(source) = first {
                            self.source = Some(source);
                            set(self.edit, &desktop_text(&cues, false));
                            self.scroll_end();
                        } else if let Some(extra) = desktop_text_suffix(&self.cues, &cues) {
                            if !extra.is_empty() {
                                self.append(&desktop_text(extra, false));
                            }
                        } else {
                            set(self.edit, &desktop_text(&cues, false));
                            self.scroll_end();
                        }
                        self.unsaved = !cues.is_empty();
                        self.cues = cues;
                    }
                    self.finish(result, stopped);
                    break;
                }
            }
        }
    }

    fn finish(&mut self, result: io::Result<()>, stopped: bool) {
        self.job = None;
        self.kill_timer();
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
            Ok(()) if stopped => self.status("Đã dừng. Phần đã chép được giữ lại."),
            Ok(()) if self.cues.is_empty() => self.status("Đã xử lý xong; không nhận ra lời nói."),
            Ok(()) => self.status("✓ Đã chép xong; chưa xuất tệp nào."),
        }
        self.controls();
        if std::mem::take(&mut self.closing) {
            self.close();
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
            let mut scroll = SCROLLINFO {
                cbSize: size_of::<SCROLLINFO>() as u32,
                fMask: SIF_ALL,
                ..Default::default()
            };
            let at_end = GetScrollInfo(self.edit, SB_VERT, &mut scroll).is_err()
                || i64::from(scroll.nPos) + i64::from(scroll.nPage) > i64::from(scroll.nMax);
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
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(self.edit), None, true);
        }
    }

    pub(super) fn scroll_end(&self) {
        // SAFETY: all edit operations are synchronous and use scalar arguments.
        unsafe {
            let len = unsafe_text_len(self.edit);
            send(self.edit, EM_SETSEL, len, len as isize);
            send(self.edit, EM_SCROLLCARET, 0, 0);
        }
    }

    pub(super) fn status(&mut self, text: &str) {
        let relayout = self.error.take().is_some();
        self.expanded = false;
        set(self.status, text);
        if relayout {
            self.controls();
            self.layout(false);
        }
    }

    pub(super) fn fail(&mut self, title: &str, error: &str) {
        self.error = Some((format!("× {title}"), error.into()));
        self.expanded = false;
        self.show_error();
    }

    pub(super) fn show_error(&mut self) {
        if let Some((title, detail)) = &self.error {
            set(self.status, title);
            if self.expanded {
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
    }

    pub(super) fn export(&mut self, subtitles: bool) -> bool {
        let Some(source) = self.source.as_ref().filter(|_| !self.cues.is_empty()) else {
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
                self.status(&format!("✓ Đã xuất {}", path.display()));
                true
            }
            Err(error) => {
                self.fail(
                    "Không ghi được. Chọn vị trí khác.",
                    &format!("{}: {error}", path.display()),
                );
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
        if self.job.is_some() {
            self.closing = true;
            self.stop();
        } else if self.confirm_discard() {
            // SAFETY: this thread owns the window and has no active worker.
            unsafe {
                let _ = DestroyWindow(self.window);
            }
        }
    }
}
