#[cfg(windows)]
#[path = "capture_encode_bench/windows.rs"]
mod platform;

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    match platform::run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(not(windows))]
fn main() -> std::process::ExitCode {
    eprintln!("capture-encode-bench requires Windows and an interactive DXGI display.");
    std::process::ExitCode::FAILURE
}
