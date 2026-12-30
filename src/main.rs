#![cfg_attr(all(windows, feature = "desktop"), windows_subsystem = "windows")]

mod core;
mod platform;

fn main() -> std::process::ExitCode {
    match platform::run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("meeting-transcriber: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}
