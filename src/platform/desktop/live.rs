//! Live tab: speaker endpoint selection, microphone opt-in, echo warning and
//! session state. Capture itself lives in `live_capture`/`worker`.

use super::super::live_capture;
use super::*;

#[derive(Default)]
pub(super) struct Live {
    devices: Vec<Endpoint>,
    /// Explicitly chosen endpoint id; survives refreshes while still present.
    chosen: Option<String>,
    pub(super) lost_banner: Option<Banner>,
    pub(super) headphones_dismissed: bool,
    gaps: u64,
    anchor: Option<(u64, u64)>,
    clock_second: Option<u64>,
    pub(super) export_srt: bool,
    recording: usize,
    saved_audio: Vec<PathBuf>,
    recording_errors: Vec<String>,
}

pub(super) struct Endpoint {
    id: String,
    name: String,
    preferred: bool,
    headphones: bool,
}

impl Ui {
    pub(super) fn has_devices(&self) -> bool {
        !self.live.devices.is_empty()
    }

    pub(super) fn live_has_devices(&self) -> bool {
        !self.live.devices.is_empty()
    }

    pub(super) fn live_selected(&self) -> Option<&Endpoint> {
        // SAFETY: synchronous query of a live combo box.
        let index = unsafe { send(self.source, CB_GETCURSEL, 0, 0) }.0;
        usize::try_from(index)
            .ok()
            .and_then(|index| self.live.devices.get(index))
    }

    fn live_mic_checked(&self) -> bool {
        // SAFETY: synchronous query of a live checkbox.
        unsafe { send(self.mic, BM_GETCHECK, 0, 0) }.0 == BST_CHECKED.0 as isize
    }

    pub(super) fn record_checked(&self) -> bool {
        // SAFETY: the checkbox is owned by this UI thread.
        unsafe { send(self.record, BM_GETCHECK, 0, 0) }.0 == BST_CHECKED.0 as isize
    }

    fn live_running_mic(&self, job: &Job) -> bool {
        match job.mode {
            Mode::Live { ref mic_stop, .. } => mic_stop
                .as_ref()
                .is_some_and(|stop| !stop.load(Ordering::Relaxed)),
            Mode::File { .. } => false,
        }
    }

    /// Rescans render endpoints, keeping an explicit choice when it still exists.
    pub(super) fn live_refresh(&mut self) {
        if self.job.is_some() {
            return;
        }
        let previous = self.live.chosen.as_deref();
        let scanned = live_capture::devices();
        self.live.devices = match &scanned {
            Ok(devices) => devices
                .iter()
                .map(|d| Endpoint {
                    id: d.id.clone(),
                    name: d.name.clone(),
                    headphones: d.headphones,
                    preferred: d.preferred,
                })
                .collect(),
            Err(_) => Vec::new(),
        };
        let select = if let Some(previous) = previous {
            self.live
                .devices
                .iter()
                .position(|endpoint| endpoint.id == previous)
        } else {
            self.live
                .devices
                .iter()
                .position(|endpoint| endpoint.preferred)
                .or_else(|| (!self.live.devices.is_empty()).then_some(0))
        };
        // SAFETY: synchronous combo box messages; the buffer outlives CB_ADDSTRING.
        unsafe {
            send(self.source, CB_RESETCONTENT, 0, 0);
            for endpoint in &self.live.devices {
                let mut text: Vec<u16> = endpoint.name.encode_utf16().chain(Some(0)).collect();
                send(self.source, CB_ADDSTRING, 0, text.as_mut_ptr() as isize);
            }
            send(self.source, CB_SETCURSEL, select.unwrap_or(usize::MAX), 0);
        }
        self.live_describe();
        self.controls();
        if self.job.is_none() {
            self.live_show_banner();
        }
    }

    fn live_describe(&self) {
        set(self.source_label, "Tiếng loa máy tính");
    }

    pub(super) fn live_changed(&mut self) {
        self.live.chosen = self.live_selected().map(|e| e.id.clone());
        self.live_describe();
        if self.job.is_none() {
            self.live_show_banner();
        }
        self.controls();
    }

    fn live_headphones(&self) -> bool {
        self.live_selected().is_some_and(|e| e.headphones)
    }

    /// Single place deciding what the live banner shows.
    pub(super) fn live_show_banner(&mut self) {
        let running = self
            .job
            .as_ref()
            .is_some_and(|j| matches!(j.mode, Mode::Live { .. }));
        let mic = if running {
            self.job.as_ref().is_some_and(|j| self.live_running_mic(j))
        } else {
            self.live_mic_checked()
        };
        let mut banner = if !self.has_devices() {
            Banner {
                kind: Kind::Warning,
                text: "! Không có thiết bị phát âm thanh khả dụng. Kết nối thiết bị rồi làm mới."
                    .into(),
                detail: None,
                actions: [Some((Aux::Refresh, "Làm mới")), None],
            }
        } else if self.live_selected().is_none() {
            Banner {
                kind: Kind::Warning,
                text: "! Thiết bị đã chọn không còn khả dụng. Chọn thiết bị khác để bắt đầu."
                    .into(),
                detail: None,
                actions: [None, None],
            }
        } else if mic && !(self.live_headphones() || self.live.headphones_dismissed) {
            Banner {
                kind: Kind::Warning,
                text: "! Micro đang bật cùng loa ngoài: nội dung họp có thể bị chép hai lần. Dùng tai nghe hoặc tắt micro.".into(),
                detail: None,
                actions: [
                    Some((Aux::MicOff, "Tắt micro")),
                    Some((Aux::Headphones, "Tôi dùng tai nghe")),
                ],
            }
        } else if running {
            Banner::plain(
                if self
                    .job
                    .as_ref()
                    .is_some_and(|job| job.stop.load(Ordering::Relaxed))
                {
                    "Đang dừng… giữ phần đã chép."
                } else {
                    "● Đang thu… (Esc để dừng)"
                },
            )
        } else if let Some(lost) = &self.live.lost_banner {
            lost.clone()
        } else {
            Banner::plain(if self.cues.is_empty() {
                "Sẵn sàng (Ctrl+Enter để bắt đầu thu)."
            } else {
                "Phiên đã kết thúc. Xuất bản chép hoặc bắt đầu phiên mới (Ctrl+Enter)."
            })
        };
        if running && self.live.gaps != 0 {
            banner
                .text
                .push_str(" · ! Thu âm gián đoạn; có thể thiếu một phần lời chép.");
        }
        if running {
            self.recording_banner(&mut banner, false);
        }
        self.apply_banner(banner);
    }

    pub(super) fn live_begin(&mut self) {
        // Start on the endpoint actually displayed; capture opens this ID or reports its loss.
        let Some(endpoint) = self.live_selected() else {
            return;
        };
        let id = endpoint.id.clone();
        let mic_stop = self
            .live_mic_checked()
            .then(|| Arc::new(AtomicBool::new(false)));
        let updates = Arc::new(worker::LiveUpdates::default());
        let mode = Mode::Live {
            mic_stop: mic_stop.clone(),
            updates: Arc::clone(&updates),
        };
        let lang = self.language();
        let stem = settings::live_name();
        let name = format!("{stem}.txt");
        let documents = settings::documents();
        let source = documents
            .as_ref()
            .map_or_else(|| PathBuf::from(&name), |folder| folder.join(&name));
        let recording = self
            .record_checked()
            .then(|| crate::core::recording::Request {
                folder: documents.map(|dir| dir.join("Meeting Transcriber")),
                stem,
            });
        if !self.begin(mode, move |stop, tx| {
            worker::run_live(
                &id,
                mic_stop.as_deref(),
                lang,
                stop,
                tx,
                &updates,
                recording,
            )
        }) {
            return;
        }
        self.live.recording = 0;
        self.live.saved_audio.clear();
        self.live.recording_errors.clear();
        self.live.anchor = None;
        self.live.lost_banner = None;
        self.live.headphones_dismissed = false;
        self.live.gaps = 0;
        self.live.clock_second = None;
        self.source_path = Some(source);
        set(self.start, "Bắt đầu");
        self.status("Đang tải mô hình…");
        self.bar(None);
        self.live_describe();
    }

    pub(super) fn recording_event(&mut self, update: recording::Update) {
        match update {
            recording::Update::Started { speaker } => {
                self.live.recording += 1;
                if let Some(path) = speaker {
                    self.source_path = Some(path.with_extension("txt"));
                }
            }
            recording::Update::Ended { path, warning } => {
                self.live.recording -= 1;
                self.live.saved_audio.extend(path);
                self.live.recording_errors.extend(warning);
            }
            recording::Update::Unavailable(warning) => self.live.recording_errors.push(warning),
        }
        self.live_show_banner();
    }

    fn recording_banner(&self, banner: &mut Banner, finished: bool) {
        if self.live.recording != 0 && !finished {
            banner.text.push_str(" · Đang lưu bản ghi âm.");
        }
        if !self.live.recording_errors.is_empty() {
            if !matches!(banner.kind, Kind::Error) {
                banner.kind = Kind::Warning;
            }
            banner
                .text
                .push_str(" · Không lưu được toàn bộ bản ghi âm.");
            let detail = banner.detail.get_or_insert_with(String::new);
            for error in &self.live.recording_errors {
                if !detail.is_empty() {
                    detail.push_str("\r\n");
                }
                detail.push_str(error);
            }
        }
        if finished && !self.live.saved_audio.is_empty() {
            let files = self
                .live
                .saved_audio
                .iter()
                .filter_map(|p| p.file_name())
                .map(|n| n.to_string_lossy())
                .collect::<Vec<_>>()
                .join(", ");
            banner.text.push_str(&format!(
                " Đã lưu {files} trong Documents\\Meeting Transcriber."
            ));
            let detail = banner.detail.get_or_insert_with(String::new);
            for path in &self.live.saved_audio {
                if !detail.is_empty() {
                    detail.push_str("\r\n");
                }
                detail.push_str(&path.to_string_lossy());
            }
        }
    }

    pub(super) fn live_event(&mut self, elapsed: u64, gaps: u64) {
        let first = self.live.anchor.is_none();
        if let Ok(now) = live_capture::now() {
            self.live.anchor = Some((now, elapsed));
        }
        if first || gaps != self.live.gaps {
            self.live.gaps = gaps;
            self.live_show_banner();
        }
    }

    fn live_elapsed_ms(&self) -> Option<u64> {
        let (at, elapsed) = self.live.anchor?;
        let now = live_capture::now().ok()?;
        Some(elapsed + now.saturating_sub(at) / 10_000)
    }

    /// REC clock in the source row; runs from the 100 ms UI timer.
    pub(super) fn live_clock(&mut self) {
        if !self
            .job
            .as_ref()
            .is_some_and(|j| matches!(j.mode, Mode::Live { .. }))
        {
            return;
        }
        let Some(elapsed) = self.live_elapsed_ms() else {
            return;
        };
        let second = elapsed / 1000;
        if self.live.clock_second == Some(second) {
            return;
        }
        self.live.clock_second = Some(second);
        set(
            self.source_label,
            &format!("Tiếng loa máy tính  ·  ● REC {}", clock(elapsed)),
        );
    }

    pub(super) fn live_finish(&mut self, result: io::Result<()>, stopped: bool) {
        let at = self.live_elapsed_ms().unwrap_or(0);
        self.live.anchor = None;
        self.bar(Some(0));
        set(
            self.start,
            if self.cues.is_empty() {
                "Bắt đầu"
            } else {
                "Bắt đầu (phiên mới)"
            },
        );
        match result {
            Err(error)
                if error.kind() == io::ErrorKind::NotFound && self.live.clock_second.is_none() =>
            {
                self.fail(
                    "Không mở được mô hình hoặc thiết bị âm thanh.",
                    &error.to_string(),
                )
            }
            Err(error) => {
                let banner = Banner {
                    kind: Kind::Error,
                    text: if stopped {
                        "× Đã dừng. Phần đã chép được giữ lại; xem chi tiết về đoạn chưa chép."
                            .into()
                    } else {
                        format!(
                            "× Đã ngừng thu lúc {}. Nội dung được giữ lại; không tự thu lại.",
                            clock(at)
                        )
                    },
                    detail: Some(error.to_string()),
                    actions: [None, None],
                };
                self.live.lost_banner = Some(banner.clone());
                self.apply_banner(banner);
            }
            Ok(()) => self.success(if self.live.saved_audio.is_empty() {
                "✓ Đã dừng. Phần đã chép được giữ lại; chưa xuất tệp nào."
            } else {
                "✓ Đã dừng. Phần đã chép được giữ lại."
            }),
        }
        if !self.live.saved_audio.is_empty() || !self.live.recording_errors.is_empty() {
            let mut banner = self.banner.clone();
            self.recording_banner(&mut banner, true);
            self.live.lost_banner = Some(banner.clone());
            self.apply_banner(banner);
        }
        self.live_describe();
    }
}

impl Ui {
    pub(super) fn refresh_devices(&mut self) {
        self.live_refresh();
    }

    pub(super) fn source_changed(&mut self) {
        self.live_changed();
    }

    pub(super) fn live_banner(&mut self) {
        self.live_show_banner();
    }

    pub(super) fn live_start(&mut self) {
        self.live_begin();
    }

    /// REC clock; called every timer tick.
    pub(super) fn clock_tick(&mut self) {
        self.live_clock();
    }

    pub(super) fn toggle_subtitles(&mut self) {
        // SAFETY: the subtitle window is owned by this thread's main window.
        unsafe {
            if subtitles::is_open(self.sub) {
                subtitles::save(self.sub);
                let _ = DestroyWindow(self.sub);
            } else {
                match subtitles::open(self.window, self.subtitle_lines(), self.partial_text()) {
                    Ok(window) => self.sub = window,
                    Err(error) => self.fail("Không mở được phụ đề.", &error.to_string()),
                }
            }
        }
        self.controls();
    }

    pub(super) fn subtitle_lines(&self) -> [&str; 2] {
        [
            self.cues.iter().nth_back(1).map_or("", |c| c.text.as_str()),
            self.cues.last().map_or("", |c| c.text.as_str()),
        ]
    }

    pub(super) fn partial_text(&self) -> &str {
        self.partial.as_ref().map_or("", |c| c.text.as_str())
    }
}
