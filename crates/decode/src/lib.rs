//! D3D11-backed Media Foundation H.264 decoder.
#[cfg(windows)]
mod windows_decoder;
#[cfg(windows)]
pub use windows_decoder::Decoder;
#[cfg(windows)]
mod presenter;
#[cfg(windows)]
pub use presenter::Presenter;
