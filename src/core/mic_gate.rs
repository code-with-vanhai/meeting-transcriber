//! QPC privacy gate shared by recording and recognition, before either queue.
use std::collections::VecDeque;

use super::live_time::TICKS_PER_SAMPLE;

const HISTORY: usize = 128;

pub(crate) struct MicGate {
    changes: VecDeque<(u64, bool)>,
    base: (u64, bool),
}

impl Default for MicGate {
    fn default() -> Self {
        Self {
            changes: VecDeque::new(),
            base: (0, true),
        }
    }
}

impl MicGate {
    pub(crate) fn enabled(&self) -> bool {
        self.changes.back().map_or(self.base.1, |change| change.1)
    }

    pub(crate) fn toggle(&mut self, at: u64) -> bool {
        let enabled = !self.enabled();
        if self.changes.len() == HISTORY {
            self.base = self.changes[0];
            self.changes.pop_front();
        }
        self.changes.push_back((at, enabled));
        enabled
    }

    pub(crate) fn send<E>(
        &self,
        start: u64,
        now: u64,
        pcm: &[i16],
        mut send: impl FnMut(u64, &[i16]) -> Result<(), E>,
    ) -> Result<(), E> {
        // A device timestamp can be ahead of QPC. Never send PCM whose sample
        // interval extends beyond now: it may cross a subsequent mute click.
        let index = |at: u64| (at.saturating_sub(start) / TICKS_PER_SAMPLE) as usize;
        let limit = pcm.len().min(index(now));
        let mut begin =
            (self.base.0.saturating_sub(start).div_ceil(TICKS_PER_SAMPLE) as usize).min(limit);
        let mut enabled = self.base.1;
        for &(at, next) in &self.changes {
            let end = index(at).min(limit);
            if enabled && begin < end {
                send(start + begin as u64 * TICKS_PER_SAMPLE, &pcm[begin..end])?;
            }
            if at > now {
                return Ok(());
            }
            begin = (at.saturating_sub(start).div_ceil(TICKS_PER_SAMPLE) as usize).min(limit);
            enabled = next;
        }
        if enabled && begin < limit {
            send(start + begin as u64 * TICKS_PER_SAMPLE, &pcm[begin..limit])?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_mute_cuts_delayed_packets_for_both_consumers_at_the_original_offsets(
    ) -> Result<(), ()> {
        let mut gate = MicGate::default();
        let t = TICKS_PER_SAMPLE;
        assert!(!gate.toggle(2 * t + 1));
        assert!(gate.toggle(4 * t + 1));
        assert!(!gate.toggle(7 * t));
        assert!(gate.toggle(8 * t));
        let mut sent = Vec::new();
        gate.send(
            0,
            10 * t,
            &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10],
            |start, pcm| {
                sent.push((start / t, pcm.to_vec()));
                Ok::<_, ()>(())
            },
        )?;
        assert_eq!(sent, [(0, vec![0, 1]), (5, vec![5, 6]), (8, vec![8, 9])]);
        Ok(())
    }
}
