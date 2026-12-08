use std::io;
use std::process::Command;

#[test]
fn debug_logging_is_opt_in() -> io::Result<()> {
    let mut cli = Command::new(env!("CARGO_BIN_EXE_rust-lean-starter"));
    let normal = cli.env_remove("RUST_LEAN_DEBUG").output()?;
    assert!(normal.status.success());
    assert_eq!(normal.stdout, b"started\nfinished\n");
    assert!(normal.stderr.is_empty());

    let debug = cli.env("RUST_LEAN_DEBUG", "1").output()?;
    assert!(debug.status.success());
    assert_eq!(debug.stdout, normal.stdout);
    assert_eq!(debug.stderr, b"[debug] Started\n[debug] Finished\n");
    Ok(())
}
