use std::sync::Mutex;

use super::Cue;

pub(crate) struct Update {
    pub(crate) partial: Option<Cue>,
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
                partial: Some(cue(i)),
                finals: vec![cue(i)],
                elapsed: i * 250,
                gaps: 0,
            });
        }
        let update = box_.take().ok_or("missing undrained update")?;
        assert_eq!(update.elapsed, 25_000);
        assert_eq!(update.partial.map(|c| c.text), Some("100".to_owned()));
        assert!((1..=100).eq(update.finals.iter().map(|c| c.start_ms)));
        box_.publish(Update {
            partial: None,
            finals: vec![cue(101)],
            elapsed: 25_250,
            gaps: 1,
        });
        let next = box_.take().ok_or("missing next update")?;
        assert!(next.partial.is_none());
        assert_eq!(next.finals[0].start_ms, 101);
        assert_eq!(next.gaps, 1);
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
