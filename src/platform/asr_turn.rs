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
const MAX_UNCOMMITTED: u64 = RATE as u64 * 45;
const FRAME: usize = RATE * 40 / 1000;
// A conservative wake threshold: the decoder still decides whether to emit text.
const WAKE_PROBABILITY: f32 = 0.2;
// Both bundled decoder models use tinyasr's default VAD onset threshold.
const SPEECH_PROBABILITY: f32 = 0.5;
const SILENCE_LEAD: usize = RATE * 4 / 10;
// Give TinyASR's fresh VAD and decoder a second of context around a soft onset.
const WAKE_LEAD: usize = RATE;
const LEAD_CAPACITY: usize = WAKE_LEAD + FRAME - 1;
#[cfg(any(test, all(windows, feature = "desktop")))]
static ZERO: [f32; VAD_CHUNK] = [0.0; VAD_CHUNK];

pub(super) struct Recognizer<'a> {
    models: &'a Models,
    lang: Language,
    live: bool,
    session: Option<Session<'a>>,
    start: u64,
    heard: u64,
    last_text: u64,
    committed_through: u64,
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
            last_text: 0,
            committed_through: 0,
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
        let probability = self.models.idle_vad.chunk(&mut self.vad, block);
        self.scored_block(block, probability, emit)
    }

    fn scored_block(
        &mut self,
        block: &[f32],
        probability: f32,
        emit: &mut impl FnMut(Event, i64),
    ) -> io::Result<()> {
        if self.dormant {
            if probability < WAKE_PROBABILITY {
                self.remember(block);
                self.heard += VAD_CHUNK as u64;
                return Ok(());
            }
            self.dormant = false;
        }
        let mut text = false;
        self.decode(block, &mut |event, offset| {
            text |= match &event {
                Event::Partial { open, tail } => !open.is_empty() || !tail.is_empty(),
                Event::Commit(words) => !words.is_empty(),
                _ => false,
            };
            emit(event, offset);
        })?;
        if text {
            self.last_text = self.heard;
        }
        if probability > SPEECH_PROBABILITY || text {
            self.inactive = 0;
            self.idle_limit = SPOKEN_IDLE;
        } else {
            self.inactive = (self.inactive + VAD_CHUNK).min(self.idle_limit);
        }
        // Voiced noise can keep TinyASR's buffer growing without producing
        // words. Changing partials count as progress for long sentences.
        if self.inactive == self.idle_limit
            || self.session.is_some() && self.heard - self.last_text >= SPOKEN_IDLE as u64
        {
            self.dormant = true;
            self.wake_phase = Some(self.start % FRAME as u64);
            self.inactive = 0;
            self.idle_limit = INITIAL_IDLE;
            self.close(emit);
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
                    let start = self.heard.saturating_sub(WAKE_LEAD as u64);
                    let extra = (start + FRAME as u64 - phase) % FRAME as u64;
                    WAKE_LEAD + extra as usize
                } else {
                    SILENCE_LEAD
                };
                self.lead.drain(..self.lead.len().saturating_sub(lead));
                self.start = self.heard - self.lead.len() as u64;
                self.committed_through = self.start;
                self.last_text = self.heard;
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
            // Only a commit trims TinyASR's decoder history. A changing
            // partial cannot extend the hard deadline for uncommitted audio.
            let limit = input
                .len()
                .min((MAX_UNCOMMITTED - (self.heard - self.committed_through)) as usize);
            let mut n = 0;
            for &sample in &input[..limit] {
                n += 1;
                self.quiet = if quiet(sample) { self.quiet + 1 } else { 0 };
                if self.quiet == tail {
                    break;
                }
            }
            self.feed(&input[..n], emit);
            self.remember(&input[..n]);
            self.heard += n as u64;
            if self.quiet == tail || self.heard - self.committed_through == MAX_UNCOMMITTED {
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

    #[cfg(any(test, all(windows, feature = "desktop")))]
    pub(super) fn silence(
        &mut self,
        mut count: u64,
        mut emit: impl FnMut(Event, i64),
    ) -> io::Result<()> {
        while count != 0 {
            if self.dormant && self.pending == 0 {
                let complete = count / VAD_CHUNK as u64 * VAD_CHUNK as u64;
                if complete >= LEAD_CAPACITY as u64 {
                    self.lead.clear();
                    self.lead.resize(LEAD_CAPACITY, 0.0);
                    self.heard += complete;
                    count -= complete;
                    continue;
                }
            }
            let n = count.min((VAD_CHUNK - self.pending) as u64) as usize;
            self.push(&ZERO[..n], &mut emit)?;
            count -= n as u64;
        }
        Ok(())
    }

    fn feed(&mut self, samples: &[f32], emit: &mut impl FnMut(Event, i64)) {
        let offset = self.offset();
        if let Some(session) = &mut self.session {
            for event in session.push(samples) {
                if let Event::Commit(words) = &event {
                    if let Some(word) = words.last() {
                        let end = self.start + (f64::from(word.end) * RATE as f64) as u64;
                        self.committed_through = self
                            .committed_through
                            .max(end.min(self.heard + samples.len() as u64));
                    }
                }
                emit(event, offset);
            }
        }
    }

    pub(super) fn finish(&mut self, mut emit: impl FnMut(Event, i64)) -> io::Result<()> {
        if self.pending != 0 {
            let pending = std::mem::take(&mut self.pending);
            let block = self.buffered;
            // At EOF there may be less than a VAD block after the last pause.
            if !self.dormant {
                self.decode(&block[..pending], &mut emit)?;
            } else {
                self.heard += pending as u64;
            }
        }
        self.close(&mut emit);
        Ok(())
    }

    fn close(&mut self, emit: &mut impl FnMut(Event, i64)) {
        if let Some(mut session) = self.session.take() {
            let mut committed = false;
            for event in session.finish() {
                committed |= matches!(&event, Event::Commit(words) if !words.is_empty());
                emit(event, self.offset());
            }
            if committed {
                // Keep the original frame phase/context length, but don't
                // let the next decoder hear audio just finalized by this one.
                for sample in &mut self.lead {
                    *sample = 0.0;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::{asr, audio};

    #[test]
    #[ignore = "requires locally provisioned Vietnamese model"]
    fn sustained_voiced_noise_without_text_releases_session() -> io::Result<()> {
        let model_dir = std::env::var_os("MT_TEST_MODELS")
            .ok_or_else(|| io::Error::other("set MT_TEST_MODELS"))?;
        let models = asr::models(model_dir.as_ref(), Language::Vietnamese)?;
        let mut engine = Recognizer::new(&models, Language::Vietnamese, true)?;
        let block = [0.0001; VAD_CHUNK];
        for _ in 0..SPOKEN_IDLE.div_ceil(VAD_CHUNK) {
            engine.scored_block(&block, 0.9, &mut |_, _| {})?;
        }
        assert!(engine.dormant && engine.session.is_none());
        assert!(engine.lead.iter().all(|sample| *sample == block[0]));
        engine.push(&block[..1], |_, _| {})?;
        let before = engine.heard;
        engine.silence(100 * VAD_CHUNK as u64 + 16, |_, _| {})?;
        assert_eq!(engine.heard - before, 100 * VAD_CHUNK as u64);
        assert_eq!(engine.pending, 17);
        assert!(engine.lead.iter().all(|sample| *sample == 0.0));
        Ok(())
    }

    #[test]
    #[ignore = "requires locally provisioned Vietnamese model"]
    fn hard_limit_reopens_even_if_text_progress_is_recent() -> io::Result<()> {
        let model_dir = std::env::var_os("MT_TEST_MODELS")
            .ok_or_else(|| io::Error::other("set MT_TEST_MODELS"))?;
        let models = asr::models(model_dir.as_ref(), Language::Vietnamese)?;
        let mut engine = Recognizer::new(&models, Language::Vietnamese, true)?;
        engine.heard = MAX_UNCOMMITTED - 32;
        engine.last_text = engine.heard;
        engine.scored_block(&[0.0001; VAD_CHUNK], 0.9, &mut |_, _| {})?;
        assert_eq!(engine.heard, MAX_UNCOMMITTED - 32 + VAD_CHUNK as u64);
        assert_eq!(engine.start, MAX_UNCOMMITTED - 32);
        assert!(engine.session.is_some() && !engine.dormant);
        Ok(())
    }

    #[test]
    #[ignore = "requires locally provisioned Vietnamese model and speech WAV"]
    fn idle_final_does_not_replay_its_audio_at_next_wake() -> io::Result<()> {
        let model_dir = std::env::var_os("MT_TEST_MODELS")
            .ok_or_else(|| io::Error::other("set MT_TEST_MODELS"))?;
        let speech_path = std::env::var_os("MT_TEST_VI_WAV")
            .ok_or_else(|| io::Error::other("set MT_TEST_VI_WAV"))?;
        let models = asr::models(model_dir.as_ref(), Language::Vietnamese)?;
        let mut speech = Vec::new();
        audio::stream(speech_path.as_ref(), |samples| {
            speech.extend_from_slice(samples)
        })?;
        speech.truncate(
            speech
                .iter()
                .rposition(|&sample| sample != 0.0)
                .unwrap_or(0)
                + 1,
        );
        let mut engine = Recognizer::new(&models, Language::Vietnamese, true)?;
        for block in speech.as_chunks::<VAD_CHUNK>().0 {
            engine.scored_block(block, 0.9, &mut |_, _| {})?;
        }
        // Force the next scored block to reach the acoustic idle deadline
        // while the last utterance is still pending and in the wake lead.
        engine.inactive = engine.idle_limit - VAD_CHUNK;
        let mut committed = false;
        engine.scored_block(&[0.0001; VAD_CHUNK], 0.0, &mut |event, _| {
            committed |= matches!(event, Event::Commit(words) if !words.is_empty());
        })?;
        assert!(
            committed && engine.dormant,
            "fixture must commit on idle close"
        );
        assert!(engine.lead.iter().all(|sample| *sample == 0.0));
        engine.scored_block(&[0.0001; VAD_CHUNK], 0.9, &mut |event, _| {
            assert!(!matches!(event, Event::Commit(words) if !words.is_empty()));
        })?;
        assert!(engine.session.is_some());
        Ok(())
    }

    #[test]
    #[ignore = "requires locally provisioned Vietnamese model and the six-turn wake.wav"]
    fn file_keeps_greetings_after_acoustic_idle() -> io::Result<()> {
        let model_dir = std::env::var_os("MT_TEST_MODELS")
            .ok_or_else(|| io::Error::other("set MT_TEST_MODELS"))?;
        let wake_path = std::env::var_os("MT_TEST_WAKE_WAV")
            .ok_or_else(|| io::Error::other("set MT_TEST_WAKE_WAV"))?;

        let cues = asr::transcribe(wake_path.as_ref(), model_dir.as_ref(), Language::Vietnamese)?;
        assert_eq!(cues.len(), 6, "one cue per utterance");
        let greetings = cues
            .iter()
            .filter(|cue| cue.text.starts_with("Xin chào "))
            .count();
        assert!(
            greetings >= 2,
            "kept {greetings}/6 greetings; continuous File decoding keeps at least 2/6"
        );
        Ok(())
    }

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
                let mut dormant_during_spikes = false;
                for i in 0..(RATE * 120 / VAD_CHUNK) {
                    for sample in &mut noise {
                        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                        *sample = ((seed as f32 / u32::MAX as f32) * 2.0 - 1.0) * 0.00173;
                    }
                    // Weak spikes recur before either idle deadline, but never
                    // qualify as decoder speech. Leave a quiet period at the end.
                    let probability = if i < RATE * 90 / VAD_CHUNK && i % 94 == 0 {
                        0.3
                    } else {
                        engine.models.idle_vad.chunk(&mut engine.vad, &noise)
                    };
                    engine.scored_block(&noise, probability, &mut |_, _| {})?;
                    if i < RATE * 90 / VAD_CHUNK && engine.dormant {
                        dormant_during_spikes = true;
                    }
                    if i >= RATE * (90 + deadline) / VAD_CHUNK {
                        assert!(engine.session.is_none(), "decoder reopened on room noise");
                        assert_eq!(engine.lead.len(), LEAD_CAPACITY);
                    }
                    if engine.session.is_some() {
                        // A delayed final from the preceding utterance can renew
                        // the long deadline after the noise has already started.
                        let limit = if warm {
                            SPOKEN_IDLE + spoken_end + RATE * 8
                        } else {
                            INITIAL_IDLE
                        };
                        assert!(
                            engine.heard - engine.start <= (limit + LEAD_CAPACITY + VAD_CHUNK) as u64,
                            "weak spikes kept decoder buffer alive: live={live}, warm={warm}, i={i}"
                        );
                    }
                }
                assert!(dormant_during_spikes, "weak spikes prevented dormancy");
                assert!(engine.wake_phase.is_some());
                engine.push(&noise[..VAD_CHUNK - 1], |_, _| {})?;
                engine.finish(|_, _| panic!("unexpected output from dormant tail"))?;
                assert!(
                    engine.wake_phase.is_some(),
                    "finish reopened dormant session"
                );
                let onset_ms = engine.heard * 1000 / RATE as u64;
                let end_ms = (engine.heard + speech.len() as u64) * 1000 / RATE as u64;
                let mut resumed = false;
                let mut emit = |event, offset| {
                    let Event::Commit(words) = event else {
                        return;
                    };
                    let Some(cue) = asr::cue(words.iter(), offset) else {
                        return;
                    };
                    assert!(
                        cue.start_ms >= onset_ms.saturating_sub(400)
                            && cue.start_ms < cue.end_ms
                            && cue.end_ms <= end_ms + 40,
                        "mistimed cue {}..{} after noise at {onset_ms}..{end_ms}; live={live}, warm={warm}",
                        cue.start_ms,
                        cue.end_ms
                    );
                    resumed = true;
                };
                for block in speech.chunks(160) {
                    engine.push(block, &mut emit)?;
                }
                engine.finish(emit)?;
                assert!(engine.wake_phase.is_none());
                assert!(
                    resumed,
                    "missing speech after noise; live={live}, warm={warm}"
                );
            }
        }
        Ok(())
    }
}
