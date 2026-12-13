#[cfg(windows)]
#[path = "../../business.rs"]
mod business;
#[cfg(windows)]
#[path = "../../business_http.rs"]
mod business_http;
#[cfg(windows)]
#[path = "../../business_ui.rs"]
mod business_ui;
#[cfg(windows)]
mod live;
#[cfg(windows)]
#[path = "../../session_panel.rs"]
mod panel;
#[cfg(windows)]
#[path = "../../session_logic.rs"]
mod session_logic;

fn main() {
    if std::env::args().any(|arg| arg == "--build-info") {
        println!(
            "{{\"version\":\"{}\",\"developmentPairing\":{}}}",
            env!("CARGO_PKG_VERSION"),
            cfg!(feature = "development-pairing")
        );
        return;
    }
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .with_writer(std::io::stderr)
        .try_init();
    #[cfg(windows)]
    if let Err(error) = live::run() {
        let args: Vec<_> = std::env::args().collect();
        if business::enabled(&args) || args.len() == 1 {
            business_ui::show_error(&error.to_string());
        }
        eprintln!("{error}");
        std::process::exit(1);
    }
    #[cfg(not(windows))]
    {
        eprintln!("Guide Bot viewer requires Windows.");
        std::process::exit(1);
    }
}
