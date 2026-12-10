mod core;
mod platform;

use crate::core::{AppState, Event};
use crate::platform::{dispatch, CliHost};

fn main() -> std::io::Result<()> {
    let mut state = AppState::default();
    let mut host = CliHost::new();
    // This demo supplies the timer event immediately rather than waiting on a clock.
    for event in [Event::Start, Event::TimerElapsed] {
        dispatch(&mut state, event, &mut host)?;
    }
    Ok(())
}
