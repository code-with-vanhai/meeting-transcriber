use std::{io, path::Path};

use hound::{SampleFormat, WavReader};

use super::Pcm;

pub(super) fn decode(input: &Path, consume: &mut dyn FnMut(&[f32])) -> io::Result<()> {
    if !input
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("wav"))
    {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "this platform accepts PCM WAV only; MP4 requires Windows",
        ));
    }
    let wav_error = |error| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("PCM WAV decode: {error}"),
        )
    };
    let mut reader = WavReader::open(input).map_err(wav_error)?;
    let spec = reader.spec();
    if spec.sample_format != SampleFormat::Int || !matches!(spec.bits_per_sample, 8 | 16 | 24 | 32)
    {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "expected integer PCM WAV (8/16/24/32 bits)",
        ));
    }
    let mut pcm = Pcm::new(spec.sample_rate, consume)?;
    let mut samples = reader.samples::<i32>();
    let scale = (1_u64 << (spec.bits_per_sample - 1)) as f32 * f32::from(spec.channels);
    while let Some(first) = samples.next() {
        let mut sum = first.map_err(wav_error)? as f32;
        for _ in 1..spec.channels {
            sum += samples
                .next()
                .ok_or_else(|| {
                    io::Error::new(io::ErrorKind::UnexpectedEof, "incomplete PCM frame")
                })?
                .map_err(wav_error)? as f32;
        }
        pcm.frame(sum / scale);
    }
    pcm.flush();
    Ok(())
}
