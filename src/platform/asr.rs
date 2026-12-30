use std::{
    io,
    path::Path,
    time::{Duration, Instant},
};

use tinyasr::{Event, Vad, Word};

use super::{asr_turn::Recognizer, audio};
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

    pub(super) fn code(self) -> &'static str {
        match self {
            Self::Vietnamese => "vi",
            Self::English => "en",
        }
    }
}

pub(super) struct Models {
    pub(super) decoder: tinyasr::Models,
    pub(super) idle_vad: Vad,
}

pub(super) fn models(model_dir: &Path, lang: Language) -> io::Result<Models> {
    let vad_path = model_dir.join("silero_vad.onnx");
    let mut models =
        tinyasr::Models::load_file(model_dir.join(lang.model()), &vad_path).map_err(|error| {
            io::Error::other(format!(
                "load {} from {}: {error}",
                lang.model(),
                model_dir.display()
            ))
        })?;
    models.set_threads(std::thread::available_parallelism().map_or(1, |n| n.get().min(4)));
    let idle_vad = Vad::from_onnx(&std::fs::read(vad_path)?).map_err(io::Error::other)?;
    Ok(Models {
        decoder: models,
        idle_vad,
    })
}

pub(super) fn transcribe(input: &Path, model_dir: &Path, lang: Language) -> io::Result<Vec<Cue>> {
    let start = Instant::now();
    let models = models(model_dir, lang)?;
    let mut engine = Recognizer::new(&models, lang, false)?;
    let load = start.elapsed();
    let mut transcript = Transcript::default();
    let mut inference = Duration::ZERO;
    let mut samples = 0_u64;
    let mut result = Ok(());
    audio::stream(input, |chunk| {
        if result.is_ok() {
            let start = Instant::now();
            result = engine.push(chunk, |event, offset| {
                commit(&mut transcript, event, offset)
            });
            inference += start.elapsed();
            samples += chunk.len() as u64;
        }
    })?;
    result?;
    let start = Instant::now();
    engine.finish(|event, offset| commit(&mut transcript, event, offset))?;
    inference += start.elapsed();
    let duration_ms = samples * 1000 / u64::from(tinyasr::SAMPLE_RATE);
    eprintln!(
        "model_load_ms={:.2} inference_ms={:.2} audio_ms={duration_ms}",
        load.as_secs_f64() * 1000.0,
        inference.as_secs_f64() * 1000.0
    );
    Ok(transcript.finish(duration_ms))
}

pub(super) fn commit(transcript: &mut Transcript, event: Event, offset: i64) {
    if let Event::Commit(words) = event {
        if let Some(cue) = cue(words.iter(), offset) {
            transcript.commit(cue);
        }
    }
}

pub(super) fn cue<'a>(words: impl Iterator<Item = &'a Word>, offset: i64) -> Option<Cue> {
    let mut words = words.peekable();
    let ms =
        |seconds: f32| ((f64::from(seconds) * 1000.0).round() as u64).saturating_add_signed(offset);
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
