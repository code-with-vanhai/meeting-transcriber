//! Retain short pauses and every nonzero sample. After a long digital pause,
//! flush the turn and keep only a bounded silent lead-in for the next turn.
use std::{cell::Cell, io, time::Instant};

use tinyasr::{Event, Models, Options, Session, SAMPLE_RATE};

use super::asr::Language;

const RATE: usize = SAMPLE_RATE as usize;
const FILE_TAIL: usize = RATE * 12 / 10;
const LIVE_TAIL: usize = RATE * 4;
const LEAD: usize = RATE * 4 / 10;
static ZERO: [f32; LEAD] = [0.0; LEAD];

pub(super) struct Recognizer<'a> {
    models: &'a Models,
    lang: Language,
    live: bool,
    session: Option<Session<'a>>,
    start: u64,
    heard: u64,
    quiet: usize,
}

impl<'a> Recognizer<'a> {
    pub(super) fn new(models: &'a Models, lang: Language, live: bool) -> io::Result<Self> {
        Ok(Self {
            models,
            lang,
            live,
            session: Some(Self::open(models, lang, live)?),
            start: 0,
            heard: 0,
            quiet: 0,
        })
    }

    fn open(models: &'a Models, lang: Language, live: bool) -> io::Result<Session<'a>> {
        let options = if live {
            let start = Instant::now();
            Options {
                low_cpu: true,
                clock: Some(Box::new(move || start.elapsed().as_secs_f64())),
                ..Options::default()
            }
        } else {
            // Use a fixed estimate (two 40 ms model frames) for decoder scheduling.
            // A background CPU load must not change the file recognition strategy.
            let tick = Cell::new(0_u64);
            Options {
                clock: Some(Box::new(move || {
                    let now = tick.get();
                    tick.set(now + 1);
                    now as f64 * 0.08
                })),
                ..Options::default()
            }
        };
        Session::new(models, lang.code(), options).map_err(io::Error::other)
    }

    #[cfg(all(windows, feature = "desktop"))]
    pub(super) fn active(&self) -> bool {
        self.session.is_some()
    }

    fn tail(&self) -> usize {
        if self.live {
            LIVE_TAIL
        } else {
            FILE_TAIL
        }
    }

    fn offset(&self) -> i64 {
        (self.start * 1000 / RATE as u64) as i64
    }

    pub(super) fn push(
        &mut self,
        mut input: &[f32],
        mut emit: impl FnMut(Event, i64),
    ) -> io::Result<()> {
        let tail = self.tail();
        while !input.is_empty() {
            let zeros = input
                .iter()
                .position(|&sample| sample != 0.0)
                .unwrap_or(input.len());
            if zeros != 0 {
                self.silence(zeros as u64, &mut emit);
                input = &input[zeros..];
                continue;
            }
            if self.session.is_none() {
                self.session = Some(Self::open(self.models, self.lang, self.live)?);
                self.start = self.heard - LEAD as u64;
                self.feed(&ZERO, &mut emit);
            }
            let mut n = 0;
            let mut trailing = 0;
            for &sample in input {
                n += 1;
                if sample == 0.0 {
                    trailing += 1;
                    if trailing == tail {
                        break;
                    }
                } else {
                    trailing = 0;
                }
            }
            self.feed(&input[..n], &mut emit);
            self.heard += n as u64;
            self.quiet = trailing;
            input = &input[n..];
            if self.quiet == tail {
                self.finish(&mut emit);
            }
        }
        Ok(())
    }

    pub(super) fn silence(&mut self, count: u64, mut emit: impl FnMut(Event, i64)) {
        let tail = self.tail();
        if self.session.is_some() {
            let mut remaining = count.min((tail - self.quiet) as u64) as usize;
            self.quiet += remaining;
            while remaining != 0 {
                let n = remaining.min(ZERO.len());
                self.feed(&ZERO[..n], &mut emit);
                remaining -= n;
            }
            if self.quiet == tail {
                self.finish(&mut emit);
            }
        }
        self.heard += count;
    }

    fn feed(&mut self, samples: &[f32], emit: &mut impl FnMut(Event, i64)) {
        let offset = self.offset();
        if let Some(session) = &mut self.session {
            for event in session.push(samples) {
                emit(event, offset);
            }
        }
    }

    pub(super) fn finish(&mut self, mut emit: impl FnMut(Event, i64)) {
        if let Some(mut session) = self.session.take() {
            for event in session.finish() {
                emit(event, self.offset());
            }
        }
    }
}
