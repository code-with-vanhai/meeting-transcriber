mod core;
mod platform;

use crate::core::{AppState, Event};
use crate::platform::{dispatch, CliHost};

fn main() -> std::io::Result<()> {
    let mut state = AppState::default();
    let mut host = CliHost::new();
    for event in [Event::Start, Event::Finish] {
        dispatch(&mut state, event, &mut host)?;
    }
    Ok(())
}
