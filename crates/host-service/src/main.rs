#[cfg(windows)]
fn main() -> windows_service::Result<()> {
    remote_host_service::dispatch()
}

#[cfg(not(windows))]
fn main() {
    eprintln!("The host service requires Windows.");
    std::process::exit(1);
}
