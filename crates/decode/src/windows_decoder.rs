use std::mem::ManuallyDrop;
use windows::{
    core::{Interface, Result},
    Win32::{
        Graphics::Direct3D11::ID3D11Device,
        Media::MediaFoundation::*,
        System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER},
    },
};

/// The caller initializes COM and Media Foundation before constructing this
/// decoder and keeps them alive until it is dropped.
pub struct Decoder {
    transform: IMFTransform,
    _manager: IMFDXGIDeviceManager,
}

impl Decoder {
    pub fn open(device: &ID3D11Device, width: u32, height: u32) -> Result<Self> {
        // SAFETY: All COM interfaces and out parameters are live throughout negotiation.
        unsafe {
            let transform: IMFTransform =
                CoCreateInstance(&CLSID_MSH264DecoderMFT, None, CLSCTX_INPROC_SERVER)?;
            let attributes = transform.GetAttributes()?;
            attributes.SetUINT32(&MF_LOW_LATENCY, 1)?;
            if attributes.GetUINT32(&MF_SA_D3D11_AWARE)? == 0 {
                return Err(windows::core::Error::new(
                    windows::Win32::Foundation::E_NOTIMPL,
                    "decoder lacks D3D11 support",
                ));
            }
            let mut token = 0;
            let mut manager = None;
            MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
            let manager = manager.ok_or_else(windows::core::Error::from_thread)?;
            manager.ResetDevice(device, token)?;
            transform.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)?;
            let input = MFCreateMediaType()?;
            input.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            input.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
            input.SetUINT64(
                &MF_MT_FRAME_SIZE,
                (u64::from(width) << 32) | u64::from(height),
            )?;
            input.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            transform.SetInputType(0, &input, 0)?;
            let mut index = 0;
            loop {
                let output = transform.GetOutputAvailableType(0, index)?;
                if output.GetGUID(&MF_MT_SUBTYPE)? == MFVideoFormat_NV12 {
                    transform.SetOutputType(0, &output, 0)?;
                    break;
                }
                index += 1;
            }
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(Self {
                transform,
                _manager: manager,
            })
        }
    }

    pub fn submit(&mut self, access_unit: &[u8], timestamp_100ns: i64) -> Result<()> {
        if access_unit.is_empty() || access_unit.len() > 512 * 1024 {
            return Err(windows::core::Error::new(
                windows::Win32::Foundation::E_INVALIDARG,
                "invalid H.264 access unit length",
            ));
        }
        // SAFETY: Lock returns a writable buffer of the requested length. The
        // copy stays within that allocation and Unlock precedes submission.
        unsafe {
            let buffer = MFCreateMemoryBuffer(access_unit.len() as u32)?;
            let mut pointer = std::ptr::null_mut();
            buffer.Lock(&mut pointer, None, None)?;
            std::ptr::copy_nonoverlapping(access_unit.as_ptr(), pointer, access_unit.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(access_unit.len() as u32)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(timestamp_100ns)?;
            self.transform.ProcessInput(0, &sample, 0)
        }
    }

    pub fn receive(&mut self) -> Result<Option<IMFSample>> {
        // SAFETY: D3D11 decoder output samples are allocated by the transform.
        // Explicitly release both owned COM fields on every HRESULT path.
        unsafe {
            for _ in 0..2 {
                let mut output = MFT_OUTPUT_DATA_BUFFER::default();
                let result =
                    self.transform
                        .ProcessOutput(0, std::slice::from_mut(&mut output), &mut 0);
                let sample = ManuallyDrop::take(&mut output.pSample);
                ManuallyDrop::drop(&mut output.pEvents);
                match result {
                    Ok(()) => return Ok(sample),
                    Err(error) if error.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => {
                        return Ok(None)
                    }
                    Err(error) if error.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                        let mut index = 0;
                        loop {
                            let media_type = self.transform.GetOutputAvailableType(0, index)?;
                            if media_type.GetGUID(&MF_MT_SUBTYPE)? == MFVideoFormat_NV12 {
                                self.transform.SetOutputType(0, &media_type, 0)?;
                                break;
                            }
                            index += 1;
                        }
                    }
                    Err(error) => return Err(error),
                }
            }
            Ok(None)
        }
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: The transform remains live until this destructor finishes.
        unsafe {
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            let _ = self
                .transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
        }
    }
}
