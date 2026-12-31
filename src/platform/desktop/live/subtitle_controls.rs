//! Detached subtitle window controls.
use super::*;

impl Ui {
    pub(in crate::platform::desktop) fn toggle_subtitles(&mut self) {
        if subtitles::is_open(self.sub) {
            subtitles::close(&mut self.sub);
        } else {
            match subtitles::open(self.window, self.subtitle_lines(), self.partial_text()) {
                Ok(window) => self.sub = window,
                Err(error) => {
                    diagnostics::event(
                        self.job.as_ref().map_or(0, |job| job.log_id),
                        format_args!(
                            "event=subtitle_open_error error_code={}",
                            diagnostics::error_code(&error)
                        ),
                    );
                    self.fail("Không mở được phụ đề.", &error.to_string());
                }
            }
        }
        self.controls();
    }

    pub(in crate::platform::desktop) fn subtitle_lines(&self) -> [&str; 2] {
        [
            self.cues.iter().nth_back(1).map_or("", |c| c.text.as_str()),
            self.cues.last().map_or("", |c| c.text.as_str()),
        ]
    }

    pub(in crate::platform::desktop) fn partial_text(&self) -> &str {
        self.partial
            .iter()
            .flatten()
            .next()
            .map_or("", |c| c.text.as_str())
    }
}
