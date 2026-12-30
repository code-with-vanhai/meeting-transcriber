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
