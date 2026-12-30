//! Flush long pauses and retain a bounded, unmodified lead-in for the next turn.
use std::{cell::Cell, collections::VecDeque, io, time::Instant};

use tinyasr::{Event, Options, Session, VadState, SAMPLE_RATE};

use super::asr::{Language, Models};

const RATE: usize = SAMPLE_RATE as usize;
const FILE_TAIL: usize = RATE * 12 / 10;
const LIVE_TAIL: usize = RATE * 4;
const VAD_CHUNK: usize = 512;
const INITIAL_IDLE: usize = RATE * 4;
const SPOKEN_IDLE: usize = RATE * 20;
const FRAME: usize = RATE * 40 / 1000;
// A conservative wake threshold: the decoder still decides whether to emit text.
const WAKE_PROBABILITY: f32 = 0.2;
const LEAD: usize = RATE * 4 / 10;
const LEAD_CAPACITY: usize = LEAD + FRAME - 1;
#[cfg(all(windows, feature = "desktop"))]
static ZERO: [f32; LEAD_CAPACITY] = [0.0; LEAD_CAPACITY];

pub(super) struct Recognizer<'a> {
    models: &'a Models,
    lang: Language,
    live: bool,
    session: Option<Session<'a>>,
    start: u64,
    heard: u64,
    quiet: usize,
    lead: VecDeque<f32>,
    vad: VadState,
    buffered: [f32; VAD_CHUNK],
    pending: usize,
    inactive: usize,
    idle_limit: usize,
    dormant: bool,
    wake_phase: Option<u64>,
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
            lead: VecDeque::with_capacity(LEAD_CAPACITY),
            vad: VadState::new(),
            buffered: [0.0; VAD_CHUNK],
            pending: 0,
            inactive: 0,
            idle_limit: INITIAL_IDLE,
            dormant: false,
            wake_phase: None,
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
        Session::new(&models.decoder, lang.code(), options).map_err(io::Error::other)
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
        while !input.is_empty() {
            if self.pending == 0 && input.len() >= VAD_CHUNK {
                let (block, rest) = input.split_at(VAD_CHUNK);
                self.block(block, &mut emit)?;
                input = rest;
                continue;
            }
            let n = input.len().min(VAD_CHUNK - self.pending);
            self.buffered[self.pending..self.pending + n].copy_from_slice(&input[..n]);
            self.pending += n;
            input = &input[n..];
            if self.pending != VAD_CHUNK {
                break;
            }
            self.pending = 0;
            let block = self.buffered;
            self.block(&block, &mut emit)?;
        }
        Ok(())
    }

    fn block(&mut self, block: &[f32], emit: &mut impl FnMut(Event, i64)) -> io::Result<()> {
        let voiced = self.models.idle_vad.chunk(&mut self.vad, block) >= WAKE_PROBABILITY;
        if voiced {
            self.inactive = 0;
            // Preserve decoder context across pauses within a conversation.
            self.idle_limit = SPOKEN_IDLE;
            self.dormant = false;
        }
        if self.dormant {
            self.remember(block);
            self.heard += VAD_CHUNK as u64;
        } else {
            self.decode(block, emit)?;
            if !voiced {
                self.inactive += VAD_CHUNK;
                if self.inactive >= self.idle_limit {
                    self.dormant = true;
                    self.wake_phase = Some(self.start % FRAME as u64);
                    self.idle_limit = INITIAL_IDLE;
                    self.close(emit);
                }
            }
        }
        Ok(())
    }

    fn decode(&mut self, mut input: &[f32], emit: &mut impl FnMut(Event, i64)) -> io::Result<()> {
        let tail = self.tail();
        let quiet = |s: f32| s == 0.0;
        while !input.is_empty() {
            if self.session.is_none() {
                let n = input.iter().position(|&s| !quiet(s)).unwrap_or(input.len());
                self.remember(&input[..n]);
                self.heard += n as u64;
                input = &input[n..];
                if input.is_empty() {
                    break;
                }
                let mut session = Self::open(self.models, self.lang, self.live)?;
                let lead = if let Some(phase) = self.wake_phase.take() {
                    // Keep 40 ms frame alignment across an acoustic idle reset.
                    let start = self.heard.saturating_sub(LEAD as u64);
                    let extra = (start + FRAME as u64 - phase) % FRAME as u64;
                    LEAD + extra as usize
                } else {
                    LEAD
                };
                self.lead.drain(..self.lead.len().saturating_sub(lead));
                self.start = self.heard - self.lead.len() as u64;
                self.quiet = 0;
                let offset = self.offset();
                let (head, tail) = self.lead.as_slices();
                for samples in [head, tail] {
                    for event in session.push(samples) {
                        emit(event, offset);
                    }
                }
                self.session = Some(session);
            }
            let mut n = 0;
            for &sample in input {
                n += 1;
                self.quiet = if quiet(sample) { self.quiet + 1 } else { 0 };
                if self.quiet == tail {
                    break;
                }
            }
            self.feed(&input[..n], emit);
            self.remember(&input[..n]);
            self.heard += n as u64;
            if self.quiet == tail {
                self.close(emit);
            }
            input = &input[n..];
        }
        Ok(())
    }

    fn remember(&mut self, samples: &[f32]) {
        let samples = &samples[samples.len().saturating_sub(LEAD_CAPACITY)..];
        let excess = (self.lead.len() + samples.len()).saturating_sub(LEAD_CAPACITY);
        self.lead.drain(..excess);
        self.lead.extend(samples);
    }

    #[cfg(all(windows, feature = "desktop"))]
    pub(super) fn silence(
        &mut self,
        mut count: u64,
        mut emit: impl FnMut(Event, i64),
    ) -> io::Result<()> {
        while count != 0 {
            if self.dormant && self.pending == 0 && count >= LEAD_CAPACITY as u64 {
                self.remember(&ZERO);
                self.heard += count;
                break;
            }
            let n = count.min(VAD_CHUNK as u64) as usize;
            self.push(&ZERO[..n], &mut emit)?;
            count -= n as u64;
        }
        Ok(())
    }

    fn feed(&mut self, samples: &[f32], emit: &mut impl FnMut(Event, i64)) {
        let offset = self.offset();
        if let Some(session) = &mut self.session {
            for event in session.push(samples) {
                emit(event, offset);
            }
        }
    }

    pub(super) fn finish(&mut self, mut emit: impl FnMut(Event, i64)) -> io::Result<()> {
        if self.pending != 0 {
            let pending = std::mem::take(&mut self.pending);
            let block = self.buffered;
            // At EOF there may be less than a VAD block after the last pause.
            self.decode(&block[..pending], &mut emit)?;
        }
        self.close(&mut emit);
        Ok(())
    }

    fn close(&mut self, emit: &mut impl FnMut(Event, i64)) {
        if let Some(mut session) = self.session.take() {
            for event in session.finish() {
                emit(event, self.offset());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::{asr, audio};

    #[test]
    #[ignore = "requires locally provisioned Vietnamese model and speech WAV"]
    fn room_noise_releases_decoder_and_preserves_next_utterance() -> io::Result<()> {
        let model_dir = std::env::var_os("MT_TEST_MODELS")
            .ok_or_else(|| io::Error::other("set MT_TEST_MODELS"))?;
        let speech_path = std::env::var_os("MT_TEST_VI_WAV")
            .ok_or_else(|| io::Error::other("set MT_TEST_VI_WAV"))?;
        let models = asr::models(model_dir.as_ref(), Language::Vietnamese)?;
        let mut speech = Vec::new();
        audio::stream(speech_path.as_ref(), |samples| {
            speech.extend(samples.iter().map(|sample| sample * 0.25));
        })?;

        let spoken_end = speech
            .iter()
            .rposition(|&sample| sample != 0.0)
            .ok_or_else(|| io::Error::other("speech fixture has no signal"))?
            + 1;
        for live in [false, true] {
            let mut engine = Recognizer::new(&models, Language::Vietnamese, live)?;
            let collect = |engine: &mut Recognizer<'_>| -> io::Result<Vec<String>> {
                let mut out = Vec::new();
                let mut emit = |event, _| {
                    if let Event::Commit(words) = event {
                        out.extend(words.into_iter().map(|word| word.text));
                    }
                };
                for block in speech.chunks(160) {
                    engine.push(block, &mut emit)?;
                }
                engine.finish(emit)?;
                Ok(out)
            };
            let clean = collect(&mut engine)?;
            assert!(
                clean.len() >= 2,
                "speech fixture needs at least two recognized words"
            );

            for warm in [false, true] {
                let mut engine = Recognizer::new(&models, Language::Vietnamese, live)?;
                let deadline = if warm {
                    for block in speech[..spoken_end].chunks(160) {
                        engine.push(block, |_, _| {})?;
                    }
                    assert!(engine.session.is_some());
                    assert_eq!(engine.idle_limit, SPOKEN_IDLE);
                    21
                } else {
                    5
                };
                let mut seed = 1_u32;
                let mut noise = [0.; VAD_CHUNK];
                for i in 0..(RATE * 120 / VAD_CHUNK) {
                    for sample in &mut noise {
                        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                        *sample = ((seed as f32 / u32::MAX as f32) * 2.0 - 1.0) * 0.00173;
                    }
                    engine.push(&noise, |_, _| {})?;
                    if i >= RATE * deadline / VAD_CHUNK {
                        assert!(engine.session.is_none(), "decoder reopened on room noise");
                        assert_eq!(engine.lead.len(), LEAD_CAPACITY);
                    }
                }
                assert!(engine.wake_phase.is_some());
                let resumed = collect(&mut engine)?;
                assert!(engine.wake_phase.is_none());
                assert_eq!(
                    resumed.get(..2),
                    clean.get(..2),
                    "first two words after noise; live={live}, warm={warm}"
                );
            }
        }
        Ok(())
    }
}
