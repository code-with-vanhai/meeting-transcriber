use std::{
    io,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::SyncSender,
    },
    time::{Duration, Instant},
};

use crate::core::{Cue, Transcript};

use super::super::{
    asr::{self, Language},
    audio::decoder,
};

#[path = "live_worker.rs"]
mod live;
pub(super) use live::run_live;

pub(super) enum Event {
    Running(Option<u64>),
    Progress(u64, Vec<Cue>),
    /// Partial, new finals, elapsed ms, whether another app is audible, discontinuity count.
    Live(Option<Cue>, Vec<Cue>, u64, bool, u64),
    Finished(Vec<Cue>, io::Result<()>, bool),
}

fn load(lang: Language) -> io::Result<tinyasr::Models> {
    let mut dir = std::env::current_exe()?;
    dir.set_file_name("models");
    for name in [lang.model(), "silero_vad.onnx"] {
        let path = dir.join(name);
        if !path.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!(
                    "Thiếu mô hình {}. Đặt tệp đã giải nén vào thư mục models cạnh ứng dụng.",
                    path.display()
                ),
            ));
        }
    }
    asr::models(&dir, lang)
}

fn drain(engine: &mut tinyasr::Transcription<'_>, transcript: &mut Transcript) {
    for words in engine.by_ref() {
        if let Some(cue) = asr::cue(words.iter()) {
            transcript.commit(cue);
        }
    }
}

pub(super) fn run(input: &Path, lang: Language, stop: &AtomicBool, tx: &SyncSender<Event>) {
    let stopped = || stop.load(Ordering::Relaxed);
    let mut transcript = Transcript::default();
    let mut samples = 0_u64;
    let mut shown = 0;
    let ms = |samples| samples * 1000 / u64::from(tinyasr::SAMPLE_RATE);
    let result = (|| {
        let models = load(lang)?;
        if stopped() {
            return Ok(());
        }
        let mut engine = asr::file_session(&models, lang)?;
        let mut last = Instant::now();
        decoder::decode_controlled(
            input,
            &mut |chunk| {
                if stopped() {
                    return;
                }
                engine.push(chunk);
                samples += chunk.len() as u64;
                drain(&mut engine, &mut transcript);
                if last.elapsed() >= Duration::from_millis(200) {
                    let finals = transcript.finals();
                    let _ = tx.send(Event::Progress(ms(samples), finals[shown..].to_vec()));
                    shown = finals.len();
                    last = Instant::now();
                }
            },
            stopped,
            Some(|duration| {
                let _ = tx.send(Event::Running(duration));
            }),
        )?;
        if !stopped() {
            engine.finish();
            drain(&mut engine, &mut transcript);
        }
        Ok(())
    })();
    let _ = tx.send(Event::Finished(
        transcript.finish(ms(samples)),
        result,
        stopped(),
    ));
}
