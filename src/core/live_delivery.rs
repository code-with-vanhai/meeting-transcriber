#[cfg(any(test, all(windows, feature = "desktop")))]
use std::io;
use std::sync::Mutex;

use super::Cue;

pub(crate) struct Update {
    pub(crate) partial: [Option<Cue>; 2],
    pub(crate) finals: Vec<Cue>,
    pub(crate) elapsed: u64,
    pub(crate) gaps: u64,
}

/// One pending UI snapshot; replacing text never discards finalized lines.
#[derive(Default)]
pub(crate) struct Mailbox(Mutex<Option<Update>>);

impl Mailbox {
    pub(crate) fn take(&self) -> Option<Update> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    pub(crate) fn publish(&self, mut next: Update) {
        let mut slot = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(old) = slot.as_mut() {
            old.finals.append(&mut next.finals);
            next.finals = std::mem::take(&mut old.finals);
        }
        *slot = Some(next);
    }
}

/// Drain the queue for accounting, but never send more audio to ASR after the
/// grace period, cancellation or the first error.
pub(crate) fn drain_tail<T, E>(
    packets: impl IntoIterator<Item = T>,
    mut result: Result<(), E>,
    mut within_grace: impl FnMut() -> bool,
    mut accept: impl FnMut(T) -> Result<(), E>,
) -> (Result<(), E>, bool) {
    let mut dropped = false;
    for packet in packets {
        if result.is_ok() && within_grace() {
            result = accept(packet);
            dropped |= result.is_err();
        } else {
            dropped = true;
        }
    }
    (result, dropped)
}

#[cfg(any(test, all(windows, feature = "desktop")))]
pub(crate) fn stop_microphone<T, F>(
    microphone: &mut Option<T>,
    requested: bool,
    feed: &mut F,
    finish: impl FnOnce(T, &mut F) -> (io::Result<()>, bool, bool),
    flush: impl FnOnce(&mut F) -> io::Result<()>,
) -> bool {
    if !requested {
        return false;
    }
    let Some(channel) = microphone.take() else {
        return false;
    };
    let (capture, skipped, preserve) = finish(channel, feed);
    let decoded = preserve && flush(feed).is_err();
    skipped || capture.is_err() || decoded
}

#[cfg(any(test, all(windows, feature = "desktop")))]
pub(crate) fn preserve_tail(user_stopped: bool, captures: &[&io::Result<()>]) -> bool {
    let mut lost = false;
    for error in captures.iter().filter_map(|capture| capture.as_ref().err()) {
        if error.kind() != io::ErrorKind::NotConnected {
            return false;
        }
        lost = true;
    }
    user_stopped || lost
}

#[cfg(any(test, all(windows, feature = "desktop")))]
pub(crate) fn capture_result(
    results: impl IntoIterator<Item = io::Result<()>>,
    skipped: bool,
) -> io::Result<()> {
    let mut errors = results.into_iter().filter_map(Result::err);
    let first = errors.next();
    let next = errors.next();
    if !skipped && next.is_none() {
        return first.map_or(Ok(()), Err);
    }
    let kind = first.as_ref().map_or(io::ErrorKind::Other, io::Error::kind);
    let mut notices = Vec::new();
    for error in first.into_iter().chain(next).chain(errors) {
        let text = error.to_string();
        if !notices.contains(&text) {
            notices.push(text);
        }
    }
    if skipped {
        notices.push("Một phần âm thanh chưa được chép khi dừng.".into());
    }
    Err(io::Error::new(kind, notices.join(" ")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cue(n: u64) -> Cue {
        Cue {
            start_ms: n,
            end_ms: n + 1,
            text: n.to_string(),
        }
    }

    #[test]
    fn ui_stalled_for_25_seconds_gets_all_finals_and_the_newest_partial() -> Result<(), &'static str>
    {
        let box_ = Mailbox::default();
        for i in 1..=100 {
            box_.publish(Update {
                partial: [Some(cue(i)), None],
                finals: vec![cue(i)],
                elapsed: i * 250,
                gaps: 0,
            });
        }
        let update = box_.take().ok_or("missing undrained update")?;
        assert_eq!(update.elapsed, 25_000);
        assert_eq!(
            update.partial[0].as_ref().map(|c| c.text.as_str()),
            Some("100")
        );
        assert!((1..=100).eq(update.finals.iter().map(|c| c.start_ms)));
        box_.publish(Update {
            partial: [None, None],
            finals: vec![cue(101)],
            elapsed: 25_250,
            gaps: 1,
        });
        let next = box_.take().ok_or("missing next update")?;
        assert!(next.partial.iter().all(Option::is_none));
        assert_eq!(next.finals[0].start_ms, 101);
        assert_eq!(next.gaps, 1);
        Ok(())
    }

    #[test]
    fn ended_mic_skips_expired_tail_without_stopping_speaker() {
        let mut mic = Some(1..=4);
        let mut speaker = Vec::new();
        let mut mic_committed = Vec::new();
        for packet in 1..=3 {
            speaker.push(packet);
            let mut elapsed_ms = 0;
            let warned = stop_microphone(
                &mut mic,
                packet >= 2,
                &mut mic_committed,
                |backlog, committed| {
                    let (result, skipped) = drain_tail(
                        backlog,
                        Ok(()),
                        || {
                            elapsed_ms += 400;
                            elapsed_ms < 750
                        },
                        |packet| {
                            committed.push(packet);
                            Ok(())
                        },
                    );
                    (result, skipped, true)
                },
                |committed| {
                    committed.push(0);
                    Ok(())
                },
            );
            assert_eq!(warned, packet == 2);
        }
        assert_eq!(speaker, [1, 2, 3]);
        assert_eq!(mic_committed, [1, 0]);
        assert!(mic.is_none());
    }

    #[test]
    fn ended_mic_does_not_finalize_cancelled_or_overloaded_audio() {
        for error in [io::ErrorKind::Interrupted, io::ErrorKind::Other] {
            let mut mic = Some(());
            let mut finalized = false;
            assert!(stop_microphone(
                &mut mic,
                true,
                &mut finalized,
                |(), _| (Err(error.into()), true, false),
                |finalized| {
                    *finalized = true;
                    Ok(())
                },
            ));
            assert!(!finalized);
        }
    }

    #[test]
    fn device_loss_preserves_queued_audio_on_either_channel_but_overload_does_not() {
        let lost = Err(io::Error::from(io::ErrorKind::NotConnected));
        let overload = Err(io::Error::other("overload"));
        for captures in [[&lost, &Ok(())], [&Ok(()), &lost]] {
            let preserve = preserve_tail(false, &captures);
            for capture in captures {
                let mut heard = vec![1];
                let (decode, skipped) = drain_tail(
                    [2, 3],
                    Ok::<_, io::Error>(()),
                    || preserve,
                    |packet| {
                        heard.push(packet);
                        Ok(())
                    },
                );
                assert!(decode.is_ok());
                assert_eq!(heard, [1, 2, 3]);
                assert!(!skipped);
                let result = capture_result(
                    [
                        capture
                            .as_ref()
                            .map(|_| ())
                            .map_err(|error| io::Error::from(error.kind())),
                        decode,
                    ],
                    skipped,
                );
                assert_eq!(result.is_err(), capture.is_err());
                assert!(!preserve_tail(false, &[capture, &overload]));
            }
        }
    }

    #[test]
    fn missing_device_keeps_error_kind_and_skipped_audio_is_reported_once() -> io::Result<()> {
        let error = capture_result(
            [
                Err(io::Error::new(io::ErrorKind::NotFound, "speaker")),
                Err(io::Error::other("capture")),
                Err(io::Error::other("capture")),
            ],
            true,
        )
        .err()
        .ok_or_else(|| io::Error::other("expected capture failure"))?;
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert_eq!(
            error.to_string(),
            "speaker capture Một phần âm thanh chưa được chép khi dừng."
        );
        Ok(())
    }

    #[test]
    fn normal_stop_preserves_tail_but_close_failure_and_deadline_skip_backlog() {
        for (budget, failed, expected) in
            [(16, false, 4), (0, false, 0), (16, true, 0), (1, false, 1)]
        {
            let mut ticks = 0;
            let mut finalized = vec![0];
            let capture = if failed { Err("overload") } else { Ok(()) };
            let (result, dropped) = drain_tail(
                1..=4,
                capture,
                || {
                    ticks += 1;
                    ticks <= budget
                },
                |packet| {
                    finalized.push(packet);
                    Ok(())
                },
            );
            assert_eq!(result, capture);
            assert!(finalized.into_iter().eq(0..=expected));
            assert_eq!(dropped, expected != 4);
        }
    }
}
