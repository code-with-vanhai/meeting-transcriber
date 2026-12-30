use std::{io, process::Command};

#[test]
fn probe_rejects_invalid_pid_and_duration() -> io::Result<()> {
    for (pid, seconds) in [
        ("0", "60"),
        ("12", "0"),
        ("abc", "60"),
        ("12", "4294967296"),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_meeting-transcriber"))
            .args(["probe", pid, seconds, "output", "--models", "missing"])
            .output()?;
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("probe PID SECONDS"));
    }
    Ok(())
}

#[cfg(not(windows))]
#[test]
fn probe_does_not_try_to_capture_on_other_platforms() -> io::Result<()> {
    let output = Command::new(env!("CARGO_BIN_EXE_meeting-transcriber"))
        .args(["probe", "12", "60", "output", "--models", "missing"])
        .output()?;
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("probe requires Windows"));
    Ok(())
}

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
