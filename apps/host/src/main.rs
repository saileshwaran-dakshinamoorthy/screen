use std::io;

fn main() -> io::Result<()> {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .with_writer(std::io::stderr)
        .try_init();
    #[cfg(windows)]
    {
        let args: Vec<_> = std::env::args().collect();
        if args.iter().any(|arg| arg == "--build-info") {
            println!(
                "{{\"version\":\"{}\",\"developmentPairing\":{}}}",
                env!("CARGO_PKG_VERSION"),
                cfg!(feature = "development-pairing")
            );
            return Ok(());
        }
        if args
            .iter()
            .any(|arg| arg == "--serve" || arg == "--business" || arg == "--open")
        {
            return live::run().map_err(|error| {
                if business::enabled(&args) {
                    business_ui::show_error(&error.to_string());
                }
                io::Error::other(error.to_string())
            });
        }
        let demonstration = args.iter().any(|arg| arg == "--approval-demo");
        if demonstration && !cfg!(feature = "development-pairing") {
            return Err(io::Error::other(
                "Approval demonstrations require a development build.",
            ));
        }
        ui::run(demonstration).map_err(io::Error::other)
    }
    #[cfg(not(windows))]
    {
        Err(io::Error::other("Guide Bot Host requires Windows."))
    }
}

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
#[cfg(windows)]
mod ui;
