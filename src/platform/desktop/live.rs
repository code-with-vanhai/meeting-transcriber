//! Live tab: speaker endpoint selection, recording, echo warning and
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
    recording: bool,
    saved_audio: Option<PathBuf>,
    recording_error: Option<String>,
    mic_warning: Option<String>,
    mic_muted: bool,
    recording_gap: bool,
    pub(super) model_missing: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum MicStatus {
    Enabled,
    Muted,
    Unavailable,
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

    pub(super) fn mic_status(&self) -> Option<MicStatus> {
        let Mode::Live {
            mic_stop: Some(_), ..
        } = &self.job.as_ref()?.mode
        else {
            return None;
        };
        if self.live.mic_warning.is_some() {
            return Some(MicStatus::Unavailable);
        }
        Some(if self.live.mic_muted {
            MicStatus::Muted
        } else {
            MicStatus::Enabled
        })
    }

    pub(super) fn toggle_live_mic(&mut self) {
        if self
            .mic_status()
            .is_none_or(|status| status == MicStatus::Unavailable)
        {
            return;
        }
        let Some(Job {
            mode: Mode::Live { updates, .. },
            stop,
            ..
        }) = &self.job
        else {
            return;
        };
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let toggled = {
            let mut gate = updates.mic_gate.lock().unwrap_or_else(|e| e.into_inner());
            live_capture::now().map(|at| gate.toggle(at))
        };
        let Ok(enabled) = toggled else {
            self.stop();
            return;
        };
        self.live.mic_muted = !enabled;
        self.partial[1] = None;
        self.update_chat(Some(&format!(
            "Micro {} lúc {}",
            if enabled { "bật" } else { "tắt" },
            clock(self.live_elapsed_ms().unwrap_or(0)),
        )));
        self.show_subtitles(self.partial_text());
        self.live_show_banner();
        self.layout(false);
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
        self.controls();
        if self.job.is_none() {
            self.live_show_banner();
        }
    }

    pub(super) fn live_changed(&mut self) {
        self.live.chosen = self.live_selected().map(|e| e.id.clone());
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
        let stopping = self
            .job
            .as_ref()
            .is_some_and(|job| job.stop.load(Ordering::Relaxed));
        let mic = !stopping && self.mic_status() == Some(MicStatus::Enabled);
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
        } else if (mic || !running && self.live.lost_banner.is_none() && self.record_on)
            && !(self.live_headphones() || self.live.headphones_dismissed)
        {
            Banner {
                kind: Kind::Warning,
                text: "! Loa ngoài có thể lọt vào micro, gây tiếng vọng và lời chép lặp. Nên dùng tai nghe.".into(),
                detail: None,
                actions: [
                    mic.then_some((Aux::MicOff, "Tắt micro")),
                    mic.then_some((Aux::Headphones, "Tôi dùng tai nghe")),
                ],
            }
        } else if running {
            Banner::plain("")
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
            banner_message(
                &mut banner,
                "! Thu âm gián đoạn; có thể thiếu một phần lời chép.",
            );
        }
        if running {
            self.recording_banner(&mut banner, false);
        }
        self.apply_banner(banner);
        self.live_card();
    }

    pub(super) fn live_begin(&mut self) {
        // Start on the endpoint actually displayed; capture opens this ID or reports its loss.
        let Some(endpoint) = self.live_selected() else {
            return;
        };
        let id = endpoint.id.clone();
        if self.live.model_missing {
            return;
        }
        let record = self.record_on;
        let mic_stop = record.then(|| Arc::new(AtomicBool::new(false)));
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
        let recording = record.then(|| crate::core::recording::Request {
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
        self.live.recording = false;
        self.live.saved_audio = None;
        self.live.recording_error = None;
        self.live.recording_gap = false;
        self.live.mic_warning = None;
        self.live.mic_muted = false;
        self.live.anchor = None;
        self.live.lost_banner = None;
        self.live.headphones_dismissed = false;
        self.live.gaps = 0;
        self.live.clock_second = None;
        self.source_path = Some(source);
        set(self.start, "Bắt đầu");
        self.live_show_banner();
    }

    pub(super) fn recording_event(&mut self, update: recording::Update) {
        match update {
            recording::Update::Started(path) => {
                self.live.recording = true;
                self.source_path = Some(path.with_extension("txt"));
            }
            recording::Update::Ended { path, warning } => {
                self.live.recording = false;
                self.live.saved_audio = path;
                self.live.recording_error = warning;
                if self.live.recording_error.is_some() {
                    self.chat_mark("Bản ghi âm dừng lúc");
                }
            }
            recording::Update::Unavailable(warning) => {
                self.live.recording_error = Some(warning);
                self.chat_mark("Bản ghi âm dừng lúc");
            }
            recording::Update::MicUnavailable(warning) => {
                self.live.mic_warning = Some(warning);
                self.partial[1] = None;
                self.chat_mark("Mất micro lúc");
            }
            recording::Update::Gap => {
                self.live.recording_gap = true;
                self.chat_mark("Bản ghi âm gián đoạn lúc");
            }
        }
        self.live_show_banner();
    }

    fn chat_mark(&self, text: &str) {
        self.update_chat(Some(&format!(
            "{text} {}",
            clock(self.live_elapsed_ms().unwrap_or(0))
        )));
    }

    fn recording_banner(&self, banner: &mut Banner, finished: bool) {
        if let Some(reason) = &self.live.recording_error {
            let message = if self.live.saved_audio.is_some() {
                "Chỉ lưu được một phần bản ghi âm."
            } else if finished {
                "Không lưu được bản ghi âm; chưa có tệp âm thanh nào được lưu."
            } else {
                "Không lưu được bản ghi âm; chưa có tệp âm thanh nào được lưu. Phần chép lời vẫn tiếp tục."
            };
            banner_message(banner, message);
            append_detail(banner, reason);
        }
        if let Some(reason) = &self.live.mic_warning {
            banner_message(
                banner,
                if finished {
                    "Micro không khả dụng; lời của bạn không được ghi và chép từ micro khi thiết bị mất."
                } else {
                    "Không dùng được micro. Vẫn đang thu âm thanh máy tính; lời của bạn sẽ không được chép."
                },
            );
            append_detail(banner, reason);
        }
        if self.live.recording_gap {
            banner_message(
                banner,
                "! Bộ đệm bản ghi đã đầy; một đoạn âm thanh bị gián đoạn.",
            );
        }
        if let Some(path) = self.live.saved_audio.as_ref() {
            if let Some(name) = path.file_name() {
                if !banner.text.is_empty() {
                    banner.text.push(' ');
                }
                banner.text.push_str(&format!(
                    "Đã lưu {} trong Documents\\Meeting Transcriber.",
                    name.to_string_lossy()
                ));
            }
            append_detail(banner, &path.to_string_lossy());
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
        self.live_card();
    }

    fn live_card(&self) {
        let Some(job) = &self.job else { return };
        let Mode::Live { .. } = &job.mode else { return };
        let elapsed = self.live_elapsed_ms().unwrap_or(0);
        let action = if self.live.recording {
            "Đang ghi"
        } else {
            "Đang chép lời"
        };
        let device = self
            .live_selected()
            .map_or("Loa máy tính", |e| e.name.as_str());
        let language = match self.language() {
            Language::English => "English",
            Language::Vietnamese => "Tiếng Việt",
        };
        set(
            self.run_label,
            &format!("{action}  {}    {device} · {language}", clock(elapsed)),
        );
        let hint = if job.stop.load(Ordering::Relaxed) {
            "Đang dừng… giữ phần đã chép."
        } else if self.live.recording_error.is_some() {
            "Đang chép lời. Không lưu được bản ghi âm."
        } else if !self.record_on {
            "Không lưu bản ghi âm."
        } else if self.live.anchor.is_none() && !self.live.recording {
            "Đang tải mô hình…"
        } else {
            match self.mic_status() {
                Some(MicStatus::Muted) => {
                    "Đang lưu bản ghi âm. Micro đang tắt: lời của bạn không được ghi và chép."
                }
                Some(MicStatus::Unavailable) => "Đang ghi âm thanh máy tính.",
                _ => "Đang lưu bản ghi âm, gồm micro của bạn.",
            }
        };
        set(self.run_hint, hint);
        set(
            self.mic_toggle,
            if self.mic_status() == Some(MicStatus::Muted) {
                "Bật micro"
            } else {
                "Tắt micro"
            },
        );
        COLORS.with(|c| {
            c.borrow_mut().insert(
                self.run_dot.0 as usize,
                (
                    Kind::Card,
                    if self.live.recording {
                        Kind::Error
                    } else {
                        Kind::Accent
                    },
                ),
            );
        });
        // SAFETY: the status dot belongs to the live UI thread.
        unsafe {
            let _ = InvalidateRect(Some(self.run_dot), None, true);
        }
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
                self.live.model_missing = error.to_string().starts_with("Thiếu mô hình");
                self.fail(
                    if self.live.model_missing {
                        "Thiếu mô hình trong thư mục models cạnh ứng dụng."
                    } else {
                        "Không mở được thiết bị âm thanh."
                    },
                    &error.to_string(),
                );
                self.live.lost_banner = Some(self.banner.clone());
            }
            Err(error) => {
                if error.kind() == io::ErrorKind::NotConnected && !stopped {
                    self.update_chat(Some(&format!("Dừng: mất thiết bị loa lúc {}", clock(at))));
                }
                let banner = Banner {
                    kind: Kind::Error,
                    text: if stopped {
                        "× Đã dừng. Phần đã chép được giữ lại; xem chi tiết về đoạn chưa chép."
                            .into()
                    } else {
                        format!(
                            "× Đã ngừng thu lúc {}. {}Nội dung được giữ lại; không tự thu lại.",
                            clock(at),
                            if error.kind() == io::ErrorKind::NotConnected {
                                "Thiết bị loa không còn khả dụng; "
                            } else {
                                ""
                            },
                        )
                    },
                    detail: Some(error.to_string()),
                    actions: [None, None],
                };
                self.live.lost_banner = Some(banner.clone());
                self.apply_banner(banner);
            }
            Ok(()) => self.success(if self.live.saved_audio.is_none() {
                "Đã dừng. Phần đã chép được giữ lại; chưa xuất tệp nào."
            } else {
                "✓ Đã dừng. Phần đã chép được giữ lại."
            }),
        }
        if self.live.saved_audio.is_some()
            || self.live.recording_error.is_some()
            || self.live.mic_warning.is_some()
            || self.live.recording_gap
        {
            let mut banner = self.banner.clone();
            self.recording_banner(&mut banner, true);
            self.live.lost_banner = Some(banner.clone());
            self.apply_banner(banner);
        }
    }
}

fn banner_message(banner: &mut Banner, message: &str) {
    if banner.kind != Kind::Error {
        banner.kind = Kind::Warning;
    }
    if let Some(text) = banner.text.strip_prefix("✓ ") {
        banner.text = text.to_owned();
    }
    if !banner.text.is_empty() {
        banner.text.push_str(" · ");
    }
    banner.text.push_str(message);
}

fn append_detail(banner: &mut Banner, text: &str) {
    let detail = banner.detail.get_or_insert_with(String::new);
    if !detail.is_empty() {
        detail.push_str("\r\n");
    }
    detail.push_str(text);
}

impl Ui {
    pub(super) fn refresh_devices(&mut self) {
        self.live_refresh();
    }

    pub(super) fn source_changed(&mut self) {
        self.live_changed();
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
        self.partial
            .iter()
            .flatten()
            .next()
            .map_or("", |c| c.text.as_str())
    }
}
