use std::env;
use std::io::{self, StderrLock, StdoutLock, Write};

use crate::core::{AppState, Effect, Event};

pub(crate) trait PlatformHost {
    fn apply(&mut self, effect: Effect) -> io::Result<()>;
}

pub(crate) fn dispatch(
    state: &mut AppState,
    event: Event,
    host: &mut impl PlatformHost,
) -> io::Result<()> {
    for effect in state.step(event) {
        host.apply(effect)?;
    }
    Ok(())
}

pub(crate) struct CliHost {
    debug: bool,
    stdout: StdoutLock<'static>,
    stderr: StderrLock<'static>,
}

impl CliHost {
    pub(crate) fn new() -> Self {
        Self {
            debug: env::var_os("RUST_LEAN_DEBUG").is_some_and(|value| value == "1"),
            stdout: io::stdout().lock(),
            stderr: io::stderr().lock(),
        }
    }
}

impl PlatformHost for CliHost {
    fn apply(&mut self, effect: Effect) -> io::Result<()> {
        if self.debug {
            writeln!(self.stderr, "[debug] {effect:?}")?;
            self.stderr.flush()?;
        }
        let message = match effect {
            Effect::Started => "started",
            Effect::Finished => "finished",
        };
        writeln!(self.stdout, "{message}")?;
        self.stdout.flush()
    }
}
