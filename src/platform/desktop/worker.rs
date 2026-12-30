use std::{
    io,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::Sender,
    },
    time::{Duration, Instant},
};

use crate::core::{desktop_text, Cue, Transcript};

use super::super::{
    asr::{self, Language},
    audio::decoder,
};

pub(super) enum Event {
    Running(Option<u64>),
    Progress(u64, String),
    Finished(Vec<Cue>, io::Result<()>, bool, usize),
}

pub(super) fn run(input: &Path, lang: Language, stop: &AtomicBool, tx: &Sender<Event>) {
    let stopped = || stop.load(Ordering::Relaxed);
    let mut transcript = Transcript::default();
    let mut samples = 0_u64;
    let mut shown = 0;
    let ms = |samples| samples * 1000 / u64::from(tinyasr::SAMPLE_RATE);
    let result = (|| {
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
        let models = asr::models(&dir, lang)?;
        if stopped() {
            return Ok(());
        }
        let mut engine = asr::session(&models, lang)?;
        let mut last = Instant::now();
        decoder::decode_controlled(
            input,
            &mut |chunk| {
                if stopped() {
                    return;
                }
                let events = engine.push(chunk);
                samples += chunk.len() as u64;
                asr::apply(&mut transcript, events, |_, _| {});
                if last.elapsed() >= Duration::from_millis(200) {
                    let finals = transcript.finals();
                    let _ = tx.send(Event::Progress(
                        ms(samples),
                        desktop_text(&finals[shown..], false),
                    ));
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
            asr::apply(&mut transcript, engine.finish(), |_, _| {});
        }
        Ok(())
    })();
    let _ = tx.send(Event::Finished(
        transcript.finish(ms(samples)),
        result,
        stopped(),
        shown,
    ));
}
