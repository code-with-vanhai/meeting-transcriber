use std::{
    io,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::SyncSender,
        Mutex,
    },
    time::{Duration, Instant},
};

use crate::core::{
    live_delivery::{Mailbox, Update},
    Cue, Transcript,
};

use super::super::{
    asr::{self, Language},
    asr_turn::Recognizer,
    audio::decoder,
};

#[path = "live_worker.rs"]
mod live;
pub(super) use live::run_live;

pub(super) enum Event {
    Running(Option<u64>),
    Progress(u64, Vec<Cue>),
    /// Partial, new finals, elapsed ms and confirmed discontinuity count.
    Live(Update),
    Recording(super::recording::Update),
    Finished(Vec<Cue>, io::Result<()>, bool),
}

#[derive(Default)]
pub(super) struct LiveUpdates {
    pub(super) mailbox: Mailbox,
    pub(super) closing: AtomicBool,
    pub(super) mic_gate: Mutex<crate::core::mic_gate::MicGate>,
}

fn load(lang: Language) -> io::Result<asr::Models> {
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
        let mut engine = Recognizer::new(&models, lang, false)?;
        let mut result = Ok(());
        let mut last = Instant::now();
        decoder::decode_controlled(
            input,
            &mut |chunk| {
                if stopped() || result.is_err() {
                    return;
                }
                result = engine.push(chunk, |event, offset| {
                    asr::commit(&mut transcript, event, offset)
                });
                samples += chunk.len() as u64;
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
        result?;
        if !stopped() {
            engine.finish(|event, offset| asr::commit(&mut transcript, event, offset))?;
        }
        Ok(())
    })();
    let _ = tx.send(Event::Finished(
        transcript.finish(ms(samples)),
        result,
        stopped(),
    ));
}
