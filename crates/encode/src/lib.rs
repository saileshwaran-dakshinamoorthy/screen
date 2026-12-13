//! Windows hardware H.264 encoding.

#[cfg(windows)]
mod events;
#[cfg(windows)]
mod hardware;
#[cfg(windows)]
pub use hardware::*;
#[cfg(windows)]
mod software;
#[cfg(windows)]
pub use software::SoftwareBenchmark;
#[cfg(windows)]
mod x264;
#[cfg(windows)]
pub use x264::{SoftwareEncoder, X264};
#[cfg(windows)]
mod backend;
#[cfg(windows)]
pub use backend::{EncoderBackend, FrameEncoder};
