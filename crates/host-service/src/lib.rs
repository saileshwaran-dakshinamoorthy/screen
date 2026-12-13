//! Windows service supervisor for the interactive host helper.
#[cfg(windows)]
mod supervisor;
#[cfg(windows)]
pub use supervisor::dispatch;
