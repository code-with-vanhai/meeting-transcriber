#![forbid(unsafe_code)]

#[cfg(any(test, all(windows, feature = "desktop")))]
pub(crate) mod diagnostics;

#[cfg(any(test, all(windows, feature = "desktop")))]
pub(crate) mod desktop_command;

#[cfg(any(test, all(windows, feature = "desktop")))]
pub(crate) mod chat;
mod export;
#[cfg(any(test, all(windows, feature = "desktop")))]
pub(crate) mod live_delivery;
#[cfg(any(test, all(windows, feature = "desktop")))]
pub(crate) mod live_time;
#[cfg(any(test, all(windows, feature = "desktop")))]
pub(crate) mod pcm48;
#[cfg(any(test, all(windows, feature = "desktop")))]
pub(crate) mod recording;
#[cfg(any(test, all(windows, feature = "desktop")))]
pub(crate) mod recording_status;
#[cfg(any(test, all(windows, feature = "desktop")))]
pub(crate) mod source;
#[cfg(any(test, all(windows, feature = "desktop")))]
pub(crate) mod teams_mic;
#[cfg(all(windows, feature = "desktop"))]
pub(crate) use export::{clock, desktop_srt, desktop_text, desktop_text_suffix};
pub(crate) use export::{srt, txt};

#[cfg_attr(all(windows, feature = "desktop"), derive(Clone))]
pub(crate) struct Cue {
    pub start_ms: u64,
    pub end_ms: u64,
    pub text: String,
}

#[derive(Default)]
pub(crate) struct Transcript {
    final_cues: Vec<Cue>,
}

impl Transcript {
    pub fn commit(&mut self, mut cue: Cue) {
        if let Some(previous) = self.final_cues.last() {
            cue.start_ms = cue.start_ms.max(previous.end_ms);
        }
        if cue.end_ms > cue.start_ms && !cue.text.is_empty() {
            self.final_cues.push(cue);
        }
    }

    #[cfg(all(windows, feature = "desktop"))]
    pub fn finals(&self) -> &[Cue] {
        &self.final_cues
    }

    pub fn finish(self, duration_ms: u64) -> Vec<Cue> {
        let mut cues = self.final_cues;
        cues.retain_mut(|cue| {
            cue.end_ms = cue.end_ms.min(duration_ms);
            cue.start_ms < cue.end_ms
        });
        cues
    }
}
