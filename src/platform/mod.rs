mod asr;
mod asr_turn;
mod audio;
#[cfg(all(windows, feature = "desktop"))]
mod desktop;
#[cfg(any(test, all(windows, feature = "desktop")))]
mod diagnostic_shutdown;
#[cfg(any(test, all(windows, feature = "desktop")))]
mod export_file;
#[cfg(all(windows, feature = "desktop"))]
mod live_capture;

use std::{env, fs, io, path::PathBuf};

use crate::core::{srt, txt};
use asr::Language;

const USAGE: &str = "Usage: meeting-transcriber INPUT OUTPUT_DIR --models MODEL_DIR [--lang vi|en]\nOUTPUT_DIR must not exist. Windows: WAV or MP4/AAC; other platforms: PCM WAV.\n";

pub(crate) fn run() -> io::Result<()> {
    #[cfg(all(windows, feature = "desktop"))]
    return desktop::run();
    #[cfg(not(all(windows, feature = "desktop")))]
    run_cli()
}

#[allow(dead_code)]
fn run_cli() -> io::Result<()> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidInput, USAGE);
    let mut args = env::args_os().skip(1);
    let input = args.next().ok_or_else(invalid)?;
    if input == "--help" || input == "-h" {
        print!("{USAGE}");
        return Ok(());
    }
    let output = PathBuf::from(args.next().ok_or_else(invalid)?);
    let mut lang = None;
    let mut models = None;
    while let Some(flag) = args.next() {
        match flag.to_str() {
            Some("--models") if models.is_none() => {
                models = Some(PathBuf::from(args.next().ok_or_else(invalid)?))
            }
            Some("--lang") if lang.is_none() => {
                lang = Some(
                    match args.next().as_deref().and_then(|value| value.to_str()) {
                        Some("vi") => Language::Vietnamese,
                        Some("en") => Language::English,
                        _ => return Err(invalid()),
                    },
                )
            }
            _ => return Err(invalid()),
        }
    }
    let models = models.ok_or_else(invalid)?;
    let lang = lang.unwrap_or_default();
    if output.symlink_metadata().is_ok() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "output directory must not exist",
        ));
    }
    if !fs::metadata(&input)?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "input must be a regular file",
        ));
    }
    let cues = asr::transcribe(input.as_ref(), &models, lang)?;
    export(&output, &cues)
}

fn export(output: &std::path::Path, cues: &[crate::core::Cue]) -> io::Result<()> {
    fs::create_dir(output)?;
    fs::write(output.join("transcript.txt"), txt(cues))?;
    fs::write(output.join("transcript.srt"), srt(cues))?;
    if cues.is_empty() {
        eprintln!("No speech recognized; transcripts are empty.");
    }
    Ok(())
}
