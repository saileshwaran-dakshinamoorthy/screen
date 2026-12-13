use crate::{H264Config, HardwareDevice, HardwareEncoder, SoftwareEncoder};
use remote_capture::{Desktop, Nv12Frame, VideoMode};
use windows::{
    core::{Error, Result},
    Win32::{
        Foundation::{E_FAIL, E_INVALIDARG},
        Media::MediaFoundation::{IMFMediaBuffer, MFSampleExtension_CleanPoint},
    },
};

pub trait FrameEncoder {
    fn mode(&self) -> VideoMode;
    fn name(&self) -> &str;
    fn encode_into(
        &mut self,
        frame: &Nv12Frame,
        output: &mut Vec<u8>,
        maximum: usize,
    ) -> Result<bool>;
    fn request_keyframe(&mut self) -> Result<()>;
    fn set_bitrate(&mut self, bitrate: u32) -> Result<()>;
}
struct Locked(IMFMediaBuffer);
impl Drop for Locked {
    fn drop(&mut self) {
        // SAFETY: This guard owns one successful buffer Lock.
        let _ = unsafe { self.0.Unlock() };
    }
}
impl FrameEncoder for HardwareEncoder<'_> {
    fn mode(&self) -> VideoMode {
        self.mode()
    }
    fn name(&self) -> &str {
        self.name()
    }
    fn encode_into(
        &mut self,
        frame: &Nv12Frame,
        output: &mut Vec<u8>,
        maximum: usize,
    ) -> Result<bool> {
        if maximum > 512 * 1024 || output.len() >= maximum || output.capacity() < maximum {
            return Err(Error::new(
                E_INVALIDARG,
                "reserve the bounded packet buffer before encoding",
            ));
        }
        let sample = self.encode(frame)?;
        // SAFETY: The sample and contiguous buffer remain owned until copying
        // finishes. The lock guard unlocks on all errors, including size checks.
        unsafe {
            let keyframe = sample.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0;
            let buffer = sample.ConvertToContiguousBuffer()?;
            let mut pointer = std::ptr::null_mut();
            let mut length = 0;
            buffer.Lock(&mut pointer, None, Some(&mut length))?;
            let _locked = Locked(buffer);
            if pointer.is_null() || length == 0 || length as usize > maximum - output.len() {
                return Err(Error::new(E_FAIL, "encoder packet exceeds bounds"));
            }
            output.extend_from_slice(std::slice::from_raw_parts(pointer, length as usize));
            Ok(keyframe)
        }
    }
    fn request_keyframe(&mut self) -> Result<()> {
        self.request_keyframe()
    }
    fn set_bitrate(&mut self, bitrate: u32) -> Result<()> {
        self.set_bitrate(bitrate)
    }
}
impl FrameEncoder for SoftwareEncoder<'_> {
    fn mode(&self) -> VideoMode {
        VideoMode::Hd30
    }
    fn name(&self) -> &str {
        "libx264 software"
    }
    fn encode_into(
        &mut self,
        frame: &Nv12Frame,
        output: &mut Vec<u8>,
        maximum: usize,
    ) -> Result<bool> {
        self.encode_into(frame, output, maximum)
    }
    fn request_keyframe(&mut self) -> Result<()> {
        self.request_keyframe();
        Ok(())
    }
    fn set_bitrate(&mut self, bitrate: u32) -> Result<()> {
        self.set_bitrate(bitrate)
    }
}

pub enum EncoderBackend<'a> {
    Hardware(HardwareEncoder<'a>),
    Software(SoftwareEncoder<'a>),
}
impl<'a> EncoderBackend<'a> {
    pub fn open(
        devices: &'a [HardwareDevice<'a>],
        desktop: &'a Desktop,
        requested: VideoMode,
        bitrate: u32,
    ) -> Result<Self> {
        let ladder: &[VideoMode] = match requested {
            VideoMode::FullHd60 => &[VideoMode::FullHd60, VideoMode::Hd60, VideoMode::Hd30],
            VideoMode::Hd60 => &[VideoMode::Hd60, VideoMode::Hd30],
            VideoMode::Hd30 => &[VideoMode::Hd30],
        };
        for &mode in ladder {
            for device in devices {
                if let Ok(encoder) = HardwareEncoder::open(
                    device,
                    desktop,
                    H264Config {
                        bitrate,
                        ..H264Config::for_mode(mode)
                    },
                ) {
                    return Ok(Self::Hardware(encoder));
                }
            }
        }
        Ok(Self::Software(SoftwareEncoder::open(desktop, bitrate)?))
    }
    pub fn software(desktop: &'a Desktop, bitrate: u32) -> Result<Self> {
        Ok(Self::Software(SoftwareEncoder::open(desktop, bitrate)?))
    }
    pub fn downgrade(
        self,
        devices: &'a [HardwareDevice<'a>],
        desktop: &'a Desktop,
        bitrate: u32,
    ) -> Result<Self> {
        let next = match &self {
            Self::Hardware(encoder) => match encoder.mode() {
                VideoMode::FullHd60 => Some(VideoMode::Hd60),
                VideoMode::Hd60 => Some(VideoMode::Hd30),
                VideoMode::Hd30 => None,
            },
            Self::Software(_) => {
                return Err(Error::new(
                    E_FAIL,
                    "software fallback cannot keep the minimum frame budget",
                ))
            }
        };
        // Release the prior activated MFT before reactivating the same device.
        drop(self);
        match next {
            Some(mode) => Self::open(devices, desktop, mode, bitrate),
            None => Self::software(desktop, bitrate),
        }
    }
}
impl FrameEncoder for EncoderBackend<'_> {
    fn mode(&self) -> VideoMode {
        match self {
            Self::Hardware(value) => value.mode(),
            Self::Software(value) => value.mode(),
        }
    }
    fn name(&self) -> &str {
        match self {
            Self::Hardware(value) => value.name(),
            Self::Software(value) => value.name(),
        }
    }
    fn encode_into(
        &mut self,
        frame: &Nv12Frame,
        output: &mut Vec<u8>,
        maximum: usize,
    ) -> Result<bool> {
        match self {
            Self::Hardware(value) => value.encode_into(frame, output, maximum),
            Self::Software(value) => value.encode_into(frame, output, maximum),
        }
    }
    fn request_keyframe(&mut self) -> Result<()> {
        match self {
            Self::Hardware(value) => value.request_keyframe(),
            Self::Software(value) => FrameEncoder::request_keyframe(value),
        }
    }
    fn set_bitrate(&mut self, bitrate: u32) -> Result<()> {
        match self {
            Self::Hardware(value) => value.set_bitrate(bitrate),
            Self::Software(value) => value.set_bitrate(bitrate),
        }
    }
}
