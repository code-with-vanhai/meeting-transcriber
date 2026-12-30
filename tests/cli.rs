use std::{io, process::Command};

#[test]
fn rejects_unsupported_language_before_opening_input() -> io::Result<()> {
    let output = Command::new(env!("CARGO_BIN_EXE_meeting-transcriber"))
        .args([
            "missing.wav",
            "output",
            "--models",
            "models",
            "--lang",
            "fr",
        ])
        .output()?;
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("--lang vi|en"));
    Ok(())
}
