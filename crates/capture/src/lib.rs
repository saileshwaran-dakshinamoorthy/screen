//! Windows desktop duplication and D3D11 conversion to NV12.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VideoMode {
    Hd60,
    FullHd60,
    Hd30,
}

impl VideoMode {
    pub const fn dimensions(self) -> (u32, u32) {
        match self {
            Self::Hd60 | Self::Hd30 => (1280, 720),
            Self::FullHd60 => (1920, 1080),
        }
    }

    pub const fn fps(self) -> u32 {
        match self {
            Self::Hd60 | Self::FullHd60 => 60,
            Self::Hd30 => 30,
        }
    }
}

impl std::fmt::Display for VideoMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (width, height) = self.dimensions();
        write!(f, "{width}x{height}@{}", self.fps())
    }
}

#[cfg(windows)]
mod completion;
#[cfg(windows)]
mod desktop;
#[cfg(windows)]
pub use desktop::*;
