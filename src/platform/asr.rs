use std::{
    io,
    path::Path,
    time::{Duration, Instant},
};

use tinyasr::{Models, Transcription, Word, DEFAULT_BEAM};
#[cfg(all(windows, feature = "desktop"))]
use tinyasr::{Options, Session};

use super::audio;
use crate::core::{Cue, Transcript};

#[derive(Clone, Copy, Default)]
pub(super) enum Language {
    #[default]
    Vietnamese,
    English,
}

impl Language {
    pub(super) fn model(self) -> &'static str {
        match self {
            Self::Vietnamese => "vi.tzf",
            Self::English => "en-ru-uk.tzf",
        }
    }

    fn code(self) -> &'static str {
        match self {
            Self::Vietnamese => "vi",
            Self::English => "en",
        }
    }
}

pub(super) fn models(model_dir: &Path, lang: Language) -> io::Result<Models> {
    let mut models = Models::load_file(
        model_dir.join(lang.model()),
        model_dir.join("silero_vad.onnx"),
    )
    .map_err(|error| {
        io::Error::other(format!(
            "load {} from {}: {error}",
            lang.model(),
            model_dir.display()
        ))
    })?;
    models.set_threads(std::thread::available_parallelism().map_or(1, |n| n.get().min(4)));
    Ok(models)
}

pub(super) fn file_session(models: &Models, lang: Language) -> io::Result<Transcription<'_>> {
    Transcription::new(models, lang.code(), DEFAULT_BEAM).map_err(io::Error::other)
}

#[cfg(all(windows, feature = "desktop"))]
pub(super) fn live_session(models: &Models, lang: Language) -> io::Result<Session<'_>> {
    let start = Instant::now();
    let options = Options {
        clock: Some(Box::new(move || start.elapsed().as_secs_f64())),
        low_cpu: true,
        ..Options::default()
    };
    Session::new(models, lang.code(), options).map_err(io::Error::other)
}

pub(super) fn transcribe(input: &Path, model_dir: &Path, lang: Language) -> io::Result<Vec<Cue>> {
    let start = Instant::now();
    let models = models(model_dir, lang)?;
    let mut engine = file_session(&models, lang)?;
    let load = start.elapsed();
    let mut transcript = Transcript::default();
    let mut inference = Duration::ZERO;
    let mut samples = 0_u64;
    audio::stream(input, |chunk| {
        let start = Instant::now();
        engine.push(chunk);
        for words in engine.by_ref() {
            if let Some(cue) = cue(words.iter()) {
                transcript.commit(cue);
            }
        }
        inference += start.elapsed();
        samples += chunk.len() as u64;
    })?;
    let start = Instant::now();
    engine.finish();
    for words in engine {
        if let Some(cue) = cue(words.iter()) {
            transcript.commit(cue);
        }
    }
    inference += start.elapsed();
    let duration_ms = samples * 1000 / u64::from(tinyasr::SAMPLE_RATE);
    eprintln!(
        "model_load_ms={:.2} inference_ms={:.2} audio_ms={duration_ms}",
        load.as_secs_f64() * 1000.0,
        inference.as_secs_f64() * 1000.0
    );
    Ok(transcript.finish(duration_ms))
}

pub(super) fn cue<'a>(words: impl Iterator<Item = &'a Word>) -> Option<Cue> {
    let mut words = words.peekable();
    let ms = |seconds: f32| (f64::from(seconds) * 1000.0).round() as u64;
    let start_ms = ms(words.peek()?.start);
    let mut end_ms = start_ms;
    let mut text = String::new();
    for word in words {
        if !word.join && !text.is_empty() {
            text.push(' ');
        }
        // SubRip uses blank lines as record delimiters.
        for part in word.text.split_inclusive(char::is_whitespace) {
            text.push_str(part.trim_end());
            if part.ends_with(char::is_whitespace) && !text.ends_with(' ') {
                text.push(' ');
            }
        }
        end_ms = end_ms.max(ms(word.end));
    }
    text.truncate(text.trim_end().len());
    Some(Cue {
        start_ms,
        end_ms,
        text,
    })
}
