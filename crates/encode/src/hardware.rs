use remote_capture::{Desktop, Nv12Frame, VideoMode};
use std::{
    marker::PhantomData,
    mem::ManuallyDrop,
    ptr,
    rc::Rc,
    time::{Duration, Instant},
};
use windows::{
    core::{Error, Interface, Result, GUID},
    Win32::{
        Foundation::{E_FAIL, E_INVALIDARG, E_NOTIMPL, VARIANT_TRUE},
        Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D},
        Media::MediaFoundation::*,
        System::{
            Com::{CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_MULTITHREADED},
            Variant::{VARIANT, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0, VT_BOOL, VT_UI4},
        },
    },
};

pub struct MediaFoundation(PhantomData<Rc<()>>);

impl MediaFoundation {
    pub fn start() -> Result<Self> {
        // SAFETY: Initialization is balanced on the calling thread by this non-Send guard.
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
            if let Err(error) = MFStartup(MF_VERSION, MFSTARTUP_LITE) {
                CoUninitialize();
                return Err(error);
            }
        }
        Ok(Self(PhantomData))
    }

    pub fn hardware_encoders(&self, desktop: &Desktop) -> Result<Vec<HardwareDevice<'_>>> {
        let luid = desktop.description.AdapterLuid;
        let adapter = (u64::from(luid.HighPart as u32) << 32) | u64::from(luid.LowPart);
        let input = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: MFVideoFormat_NV12,
        };
        let output = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: MFVideoFormat_H264,
        };
        let mut attrs = None;
        let mut entries = ptr::null_mut();
        let mut count = 0;
        // SAFETY: The filters and out slots are valid. Move each COM reference out
        // of the returned array before freeing its storage with CoTaskMemFree.
        unsafe {
            MFCreateAttributes(&mut attrs, 1)?;
            let attrs = required(attrs)?;
            attrs.SetBlob(&MFT_ENUM_ADAPTER_LUID, &adapter.to_le_bytes())?;
            MFTEnum2(
                MFT_CATEGORY_VIDEO_ENCODER,
                MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
                Some(&input),
                Some(&output),
                &attrs,
                &mut entries,
                &mut count,
            )?;
            let mut devices = Vec::with_capacity(count as usize);
            if !entries.is_null() {
                for index in 0..count as usize {
                    if let Some(activation) = entries.add(index).read() {
                        let name = device_name(&activation);
                        devices.push(HardwareDevice {
                            activation,
                            name,
                            _runtime: self,
                        });
                    }
                }
                CoTaskMemFree(Some(entries.cast()));
            }
            Ok(devices)
        }
    }
}

impl Drop for MediaFoundation {
    fn drop(&mut self) {
        // SAFETY: This guard balances its startup on the original thread after all borrowers.
        unsafe {
            let _ = MFShutdown();
            CoUninitialize();
        }
    }
}

pub struct HardwareDevice<'a> {
    activation: IMFActivate,
    pub name: String,
    _runtime: &'a MediaFoundation,
}

fn device_name(activation: &IMFActivate) -> String {
    // SAFETY: The attribute reports the required UTF-16 length excluding the terminator.
    unsafe {
        (|| {
            let length = activation.GetStringLength(&MFT_FRIENDLY_NAME_Attribute)? as usize;
            let mut units = vec![0; length + 1];
            activation.GetString(&MFT_FRIENDLY_NAME_Attribute, &mut units, None)?;
            Ok::<_, Error>(String::from_utf16_lossy(&units[..length]))
        })()
        .unwrap_or_else(|_| "Media Foundation hardware MFT".into())
    }
}

#[derive(Clone, Copy)]
pub struct H264Config {
    pub mode: VideoMode,
    pub bitrate: u32,
    pub slice_bits: Option<u32>,
}

impl H264Config {
    pub fn for_mode(mode: VideoMode) -> Self {
        let bitrate = match mode {
            VideoMode::FullHd60 => 8_000_000,
            VideoMode::Hd60 => 4_000_000,
            VideoMode::Hd30 => 2_500_000,
        };
        Self {
            mode,
            bitrate,
            slice_bits: None,
        }
    }
}

struct ActiveTransform<'a> {
    hardware: &'a HardwareDevice<'a>,
    transform: IMFTransform,
}

impl Drop for ActiveTransform<'_> {
    fn drop(&mut self) {
        // SAFETY: The guard owns the activated transform and shuts it down before MF.
        unsafe {
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            let _ = self
                .transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            let _ = self.hardware.activation.ShutdownObject();
        }
    }
}

pub struct HardwareEncoder<'a> {
    active: ActiveTransform<'a>,
    events: crate::events::Events,
    tracked: crate::events::TrackedInputs,
    codec: ICodecAPI,
    device: ID3D11Device,
    _manager: IMFDXGIDeviceManager,
    input_id: u32,
    output_id: u32,
    output_info: MFT_OUTPUT_STREAM_INFO,
    config: H264Config,
    frames_submitted: i64,
    input_credits: usize,
    usable: bool,
    pub accepted_settings: Vec<(&'static str, bool)>,
}

impl<'a> HardwareEncoder<'a> {
    pub fn mode(&self) -> VideoMode {
        self.config.mode
    }
    pub fn name(&self) -> &str {
        &self.active.hardware.name
    }
    pub fn open(hw: &'a HardwareDevice<'a>, desktop: &Desktop, config: H264Config) -> Result<Self> {
        if config.bitrate == 0 || config.slice_bits == Some(0) {
            return Err(Error::new(
                E_INVALIDARG,
                "bitrate and slice size must be nonzero",
            ));
        }
        // SAFETY: MF is initialized. Interfaces and output slots remain live throughout
        // negotiation, and the registered device matches the capture texture owner.
        unsafe {
            let active = ActiveTransform {
                hardware: hw,
                transform: hw.activation.ActivateObject()?,
            };
            let transform = &active.transform;
            let attrs = transform.GetAttributes()?;
            if attrs.GetUINT32(&MF_SA_D3D11_AWARE).unwrap_or(0) == 0
                || attrs.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) == 0
            {
                return Err(Error::new(E_NOTIMPL, "MFT lacks asynchronous D3D11 input"));
            }
            attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
            let low_latency = attrs.SetUINT32(&MF_LOW_LATENCY, 1).is_ok();
            let generator: IMFMediaEventGenerator = transform.cast()?;
            let codec = transform.cast()?;
            let mut token = 0;
            let mut manager = None;
            MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
            let manager = required(manager)?;
            manager.ResetDevice(desktop.device(), token)?;
            transform.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)?;

            let (mut inputs, mut outputs) = (0, 0);
            transform.GetStreamCount(&mut inputs, &mut outputs)?;
            if (inputs, outputs) != (1, 1) {
                return Err(Error::new(
                    E_NOTIMPL,
                    "expected one input and one output stream",
                ));
            }
            let mut input = [0];
            let mut output = [0];
            match transform.GetStreamIDs(&mut input, &mut output) {
                Ok(()) => {}
                Err(error) if error.code() == E_NOTIMPL => {
                    input = [0];
                    output = [0];
                }
                Err(error) => return Err(error),
            }
            let [input_id] = input;
            let [output_id] = output;
            let cbr = || {
                set_number(
                    &codec,
                    CODECAPI_AVEncCommonRateControlMode,
                    eAVEncCommonRateControlMode_CBR.0 as u32,
                )
            };
            let cbr_before = cbr().is_ok();
            let codec_low_latency = set_codec(
                &codec,
                CODECAPI_AVLowLatencyMode,
                VT_BOOL,
                VARIANT_0_0_0 {
                    boolVal: VARIANT_TRUE,
                },
            )
            .is_ok();
            let output = media_type(config, &MFVideoFormat_H264)?;
            output.SetUINT32(&MF_MT_AVG_BITRATE, config.bitrate)?;
            output.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_Base.0 as u32)?;
            transform.SetOutputType(output_id, &output, 0)?;
            transform.SetInputType(input_id, &media_type(config, &MFVideoFormat_NV12)?, 0)?;
            if !cbr_before {
                cbr()?;
            }
            let codec_low_latency = codec_low_latency
                || set_codec(
                    &codec,
                    CODECAPI_AVLowLatencyMode,
                    VT_BOOL,
                    VARIANT_0_0_0 {
                        boolVal: VARIANT_TRUE,
                    },
                )
                .is_ok();
            let mut accepted_settings = vec![
                ("CBR", true),
                ("low latency attribute", low_latency),
                ("codec low latency", codec_low_latency),
            ];
            for (label, key, value) in [
                (
                    "mean bitrate",
                    CODECAPI_AVEncCommonMeanBitRate,
                    config.bitrate,
                ),
                (
                    "one-frame VBV (bytes)",
                    CODECAPI_AVEncCommonBufferSize,
                    (config.bitrate / (8 * config.mode.fps())).max(1),
                ),
                ("zero B-frames", CODECAPI_AVEncMPVDefaultBPictureCount, 0),
                ("speed preset", CODECAPI_AVEncCommonQualityVsSpeed, 0),
                (
                    "one-second GOP",
                    CODECAPI_AVEncMPVGOPSize,
                    config.mode.fps(),
                ),
                (
                    "gradual intra refresh",
                    CODECAPI_AVEncVideoGradualIntraRefresh,
                    config.mode.fps(),
                ),
            ] {
                accepted_settings.push((label, set_number(&codec, key, value).is_ok()));
            }
            if let Some(bits) = config.slice_bits {
                let supported = set_number(&codec, CODECAPI_AVEncSliceControlMode, 1)
                    .and_then(|()| set_number(&codec, CODECAPI_AVEncSliceControlSize, bits))
                    .is_ok();
                accepted_settings.push(("slice size", supported));
            }
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            let output_info = transform.GetOutputStreamInfo(output_id)?;
            let events = crate::events::Events::open(generator)?;
            Ok(Self {
                active,
                events,
                tracked: crate::events::TrackedInputs::new(),
                codec,
                device: desktop.device().clone(),
                _manager: manager,
                input_id,
                output_id,
                output_info,
                config,
                frames_submitted: 0,
                input_credits: 0,
                usable: true,
                accepted_settings,
            })
        }
    }

    /// Ask the driver to encode the next submitted texture as a keyframe.
    pub fn request_keyframe(&mut self) -> Result<()> {
        set_number(&self.codec, CODECAPI_AVEncVideoForceKeyFrame, 1)
    }

    pub fn set_bitrate(&mut self, bitrate: u32) -> Result<()> {
        if !(300_000..=20_000_000).contains(&bitrate) {
            return Err(Error::new(
                E_INVALIDARG,
                "bitrate is outside supported bounds",
            ));
        }
        set_number(&self.codec, CODECAPI_AVEncCommonMeanBitRate, bitrate)?;
        self.config.bitrate = bitrate;
        Ok(())
    }

    /// Encode one immutable GPU surface. An MFT that requires several frames of
    /// look-ahead cannot satisfy this single-frame latency contract.
    pub fn encode(&mut self, frame: &Nv12Frame) -> Result<IMFSample> {
        if !self.usable || frame.mode != self.config.mode {
            return Err(Error::new(
                E_INVALIDARG,
                "encoder unavailable or frame mode mismatch",
            ));
        }
        // SAFETY: The live texture is a device child.
        if unsafe { frame.texture().GetDevice()? } != self.device {
            return Err(Error::new(
                E_INVALIDARG,
                "frame belongs to a different D3D11 device",
            ));
        }
        let result = self.encode_one(frame);
        if result.is_err() {
            self.usable = false;
        }
        result
    }

    fn encode_one(&mut self, frame: &Nv12Frame) -> Result<IMFSample> {
        let deadline = Instant::now() + Duration::from_millis(500);
        while self.input_credits == 0 {
            if self.event(deadline)? == METransformNeedInput.0 as u32 {
                self.input_credits += 1;
            }
        }
        self.input_credits -= 1;
        let timestamp = |index: i64| index * 10_000_000 / i64::from(self.config.mode.fps());
        let start = timestamp(self.frames_submitted);
        self.frames_submitted += 1;
        // SAFETY: The sample owns a reference to the registered device's immutable
        // texture and is submitted only after an METransformNeedInput event.
        unsafe {
            let sample = self.tracked.sample(frame)?;
            let buffer =
                MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, frame.texture(), 0, false)?;
            buffer.SetCurrentLength(buffer.GetMaxLength()?)?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(start)?;
            sample.SetSampleDuration(timestamp(self.frames_submitted) - start)?;
            self.active
                .transform
                .ProcessInput(self.input_id, &sample, 0)?;
        }
        loop {
            match self.event(deadline)? {
                event if event == METransformNeedInput.0 as u32 => self.input_credits += 1,
                event if event == METransformHaveOutput.0 as u32 => {
                    if let Some(sample) = self.output()? {
                        // SAFETY: The transform returned an owned, live sample.
                        if unsafe { sample.GetTotalLength()? } != 0 {
                            return Ok(sample);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn event(&self, deadline: Instant) -> Result<u32> {
        self.events.receive(deadline)
    }

    fn output(&mut self) -> Result<Option<IMFSample>> {
        let transform = &self.active.transform;
        let flags = MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0;
        // SAFETY: Supply one output slot with a sample only when the MFT requires one.
        // Both COM fields are released or taken regardless of the returned HRESULT.
        unsafe {
            let sample = if self.output_info.dwFlags & flags as u32 != 0 {
                None
            } else {
                let sample = MFCreateSample()?;
                let buffer = MFCreateAlignedMemoryBuffer(
                    self.output_info.cbSize,
                    self.output_info.cbAlignment.saturating_sub(1),
                )?;
                sample.AddBuffer(&buffer)?;
                Some(sample)
            };
            let mut data = MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: self.output_id,
                pSample: ManuallyDrop::new(sample),
                ..Default::default()
            };
            let result = transform.ProcessOutput(0, std::slice::from_mut(&mut data), &mut 0);
            let sample = ManuallyDrop::take(&mut data.pSample);
            ManuallyDrop::drop(&mut data.pEvents);
            match result {
                Ok(()) => Ok(sample),
                Err(error) if error.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    let output = transform.GetOutputAvailableType(self.output_id, 0)?;
                    let (width, height) = self.config.mode.dimensions();
                    if output.GetGUID(&MF_MT_SUBTYPE)? != MFVideoFormat_H264
                        || output.GetUINT64(&MF_MT_FRAME_SIZE)?
                            != (u64::from(width) << 32) | u64::from(height)
                    {
                        return Err(error);
                    }
                    transform.SetOutputType(self.output_id, &output, 0)?;
                    self.output_info = transform.GetOutputStreamInfo(self.output_id)?;
                    Ok(None)
                }
                Err(error) => Err(error),
            }
        }
    }
}

impl Drop for HardwareEncoder<'_> {
    fn drop(&mut self) {
        // Stop callback re-registration before ActiveTransform flushes and
        // shuts down the MFT during field destruction.
        self.events.close();
    }
}

fn media_type(config: H264Config, subtype: &GUID) -> Result<IMFMediaType> {
    let (width, height) = config.mode.dimensions();
    // SAFETY: All keys and values are valid for the newly created media type.
    unsafe {
        let media_type = MFCreateMediaType()?;
        media_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        media_type.SetGUID(&MF_MT_SUBTYPE, subtype)?;
        media_type.SetUINT64(
            &MF_MT_FRAME_SIZE,
            (u64::from(width) << 32) | u64::from(height),
        )?;
        media_type.SetUINT64(&MF_MT_FRAME_RATE, (u64::from(config.mode.fps()) << 32) | 1)?;
        media_type.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1 << 32) | 1)?;
        media_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        Ok(media_type)
    }
}

fn set_number(codec: &ICodecAPI, key: GUID, value: u32) -> Result<()> {
    set_codec(codec, key, VT_UI4, VARIANT_0_0_0 { ulVal: value })
}

fn set_codec(
    codec: &ICodecAPI,
    key: GUID,
    vt: windows::Win32::System::Variant::VARENUM,
    scalar: VARIANT_0_0_0,
) -> Result<()> {
    let value = VARIANT {
        Anonymous: VARIANT_0 {
            Anonymous: ManuallyDrop::new(VARIANT_0_0 {
                vt,
                Anonymous: scalar,
                ..Default::default()
            }),
        },
    };
    // SAFETY: Calls supply only scalar variants whose tag matches the active member.
    unsafe { codec.SetValue(&key, &value) }
}

fn required<T>(value: Option<T>) -> Result<T> {
    value.ok_or_else(|| Error::new(E_FAIL, "Media Foundation returned a null interface"))
}
