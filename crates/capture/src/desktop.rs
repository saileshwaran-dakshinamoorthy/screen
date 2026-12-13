use super::VideoMode;
use std::{
    mem::ManuallyDrop,
    rc::Rc,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
};
use windows::{
    core::{Error, Interface, Result},
    Win32::{
        Foundation::{E_FAIL, E_NOTIMPL},
        Graphics::{
            Direct3D::D3D_DRIVER_TYPE_HARDWARE,
            Direct3D11::*,
            Dxgi::{Common::*, *},
        },
    },
};

pub struct Desktop {
    duplication: IDXGIOutputDuplication,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    pub description: DXGI_ADAPTER_DESC,
    pub source_size: (u32, u32),
    pub source_rect: windows::Win32::Foundation::RECT,
}

impl Desktop {
    pub fn open(output_index: u32) -> Result<Self> {
        let mut device = None;
        let mut context = None;
        // SAFETY: The output slots are writable and the adapter is selected by D3D11.
        unsafe {
            D3D11CreateDevice(
                None::<&IDXGIAdapter>,
                D3D_DRIVER_TYPE_HARDWARE,
                Default::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )?;
        }
        let device = required(device)?;
        let context = required(context)?;
        let dxgi: IDXGIDevice = device.cast()?;
        let multithread: ID3D11Multithread = context.cast()?;
        // SAFETY: All interfaces are live. The duplication and processor share this device.
        unsafe {
            let _ = multithread.SetMultithreadProtected(true);
            let adapter = dxgi.GetAdapter()?;
            let output: IDXGIOutput1 = adapter.EnumOutputs(output_index)?.cast()?;
            let duplication = output.DuplicateOutput(&device)?;
            let desc = duplication.GetDesc();
            if desc.Rotation != DXGI_MODE_ROTATION_IDENTITY {
                return Err(Error::new(E_NOTIMPL, "rotated outputs are unsupported"));
            }
            Ok(Self {
                duplication,
                device,
                context,
                description: adapter.GetDesc()?,
                source_size: (desc.ModeDesc.Width, desc.ModeDesc.Height),
                source_rect: output.GetDesc()?.DesktopCoordinates,
            })
        }
    }

    pub fn device(&self) -> &ID3D11Device {
        &self.device
    }

    pub fn acquire(&self, timeout_ms: u32) -> Result<Option<DesktopFrame<'_>>> {
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource = None;
        // SAFETY: Both out parameters are initialized, writable, and live for the call.
        match unsafe {
            self.duplication
                .AcquireNextFrame(timeout_ms, &mut info, &mut resource)
        } {
            Ok(()) => Ok(Some(DesktopFrame {
                desktop: self,
                resource: required_resource(self, resource)?,
                info,
            })),
            Err(error) if error.code() == DXGI_ERROR_WAIT_TIMEOUT => Ok(None),
            Err(error) => Err(error),
        }
    }
}

fn required_resource(desktop: &Desktop, resource: Option<IDXGIResource>) -> Result<IDXGIResource> {
    if let Some(resource) = resource {
        return Ok(resource);
    }
    // SAFETY: AcquireNextFrame succeeded, so this path must release its frame.
    unsafe { desktop.duplication.ReleaseFrame()? };
    Err(Error::new(E_FAIL, "DXGI returned no desktop resource"))
}

pub struct DesktopFrame<'a> {
    desktop: &'a Desktop,
    resource: IDXGIResource,
    pub info: DXGI_OUTDUPL_FRAME_INFO,
}

impl Drop for DesktopFrame<'_> {
    fn drop(&mut self) {
        // SAFETY: This guard owns one successful AcquireNextFrame call.
        let _ = unsafe { self.desktop.duplication.ReleaseFrame() };
    }
}

pub struct Scaler<'a> {
    desktop: &'a Desktop,
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    video_device: ID3D11VideoDevice,
    video_context: ID3D11VideoContext,
    completion: crate::completion::Completion,
    surfaces: Vec<Rc<Surface>>,
    inputs: [Option<(ID3D11Texture2D, ID3D11VideoProcessorInputView)>; 3],
    next_input: usize,
    mode: VideoMode,
}

impl<'a> Scaler<'a> {
    pub fn open(desktop: &'a Desktop, mode: VideoMode) -> Result<Self> {
        let video_device: ID3D11VideoDevice = desktop.device.cast()?;
        let video_context: ID3D11VideoContext = desktop.context.cast()?;
        let (width, height) = mode.dimensions();
        let (source_width, source_height) = desktop.source_size;
        let rate = DXGI_RATIONAL {
            Numerator: mode.fps(),
            Denominator: 1,
        };
        let config = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: rate,
            InputWidth: source_width,
            InputHeight: source_height,
            OutputFrameRate: rate,
            OutputWidth: width,
            OutputHeight: height,
            Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
        };
        // SAFETY: The enumerator and processor use the same device and validated mode.
        let (enumerator, processor) = unsafe {
            let enumerator = video_device.CreateVideoProcessorEnumerator(&config)?;
            let input = enumerator.CheckVideoProcessorFormat(DXGI_FORMAT_B8G8R8A8_UNORM)?;
            let output = enumerator.CheckVideoProcessorFormat(DXGI_FORMAT_NV12)?;
            if input & D3D11_VIDEO_PROCESSOR_FORMAT_SUPPORT_INPUT.0 as u32 == 0
                || output & D3D11_VIDEO_PROCESSOR_FORMAT_SUPPORT_OUTPUT.0 as u32 == 0
            {
                return Err(Error::new(
                    E_NOTIMPL,
                    "BGRA to NV12 video processing unavailable",
                ));
            }
            let processor = video_device.CreateVideoProcessor(&enumerator, 0)?;
            video_context.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
            let destination = fitted_rect(source_width, source_height, width, height);
            video_context.VideoProcessorSetStreamDestRect(&processor, 0, true, Some(&destination));
            (enumerator, processor)
        };
        let completion = crate::completion::Completion::open(&desktop.device, &desktop.context)?;
        let mut surfaces = Vec::with_capacity(8);
        for _ in 0..2 {
            surfaces.push(create_surface(desktop, mode, &video_device, &enumerator)?);
        }
        Ok(Self {
            desktop,
            enumerator,
            processor,
            video_device,
            video_context,
            completion,
            surfaces,
            inputs: std::array::from_fn(|_| None),
            next_input: 0,
            mode,
        })
    }

    /// Submit GPU scaling and color conversion while the acquired desktop frame is valid.
    pub fn scale(&mut self, frame: &DesktopFrame<'_>) -> Result<Nv12Frame> {
        if !std::ptr::eq(frame.desktop, self.desktop) {
            return Err(Error::new(
                E_FAIL,
                "capture frame belongs to a different desktop",
            ));
        }
        let source: ID3D11Texture2D = frame.resource.cast()?;
        // A frame lease must remain live until its consumer finishes. Reuse
        // only an output owned solely by the scaler; never allocate per frame.
        let surface = self
            .surfaces
            .iter()
            .find(|surface| {
                Rc::strong_count(surface) == 1 && surface.readers.load(Ordering::Acquire) == 0
            })
            .cloned();
        let surface = match surface {
            Some(surface) => surface,
            None if self.surfaces.len() < 8 => {
                let surface = create_surface(
                    self.desktop,
                    self.mode,
                    &self.video_device,
                    &self.enumerator,
                )?;
                self.surfaces.push(surface.clone());
                surface
            }
            None => {
                return Err(Error::new(
                    E_FAIL,
                    "all GPU output surfaces are still leased",
                ))
            }
        };
        let slot = match self.inputs.iter().position(|entry| {
            entry
                .as_ref()
                .is_some_and(|(texture, _)| texture.as_raw() == source.as_raw())
        }) {
            Some(slot) => slot,
            None => {
                let mut view = None;
                // SAFETY: The acquired source and cached view use this device.
                unsafe {
                    self.video_device.CreateVideoProcessorInputView(
                        &source,
                        &self.enumerator,
                        &D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                            ..Default::default()
                        },
                        Some(&mut view),
                    )?;
                }
                let slot = self.next_input;
                self.next_input = (self.next_input + 1) % self.inputs.len();
                self.inputs[slot] = Some((source, required(view)?));
                slot
            }
        };
        let input = Some(
            self.inputs[slot]
                .as_ref()
                .expect("initialized input view")
                .1
                .clone(),
        );
        // SAFETY: The cached views stay live through GPU completion. The
        // captured desktop guard is retained until the fence has signaled.
        unsafe {
            let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                pInputSurface: ManuallyDrop::new(input),
                ..Default::default()
            };
            let result = self.video_context.VideoProcessorBlt(
                &self.processor,
                &surface.output,
                0,
                std::slice::from_ref(&stream),
            );
            ManuallyDrop::drop(&mut stream.pInputSurface);
            result?;
        }
        self.completion.wait(&self.desktop.context)?;
        Ok(Nv12Frame {
            surface,
            mode: self.mode,
            protected: frame.info.ProtectedContentMaskedOut.as_bool(),
        })
    }
}

fn fitted_rect(
    source_width: u32,
    source_height: u32,
    width: u32,
    height: u32,
) -> windows::Win32::Foundation::RECT {
    let (inner_width, inner_height) = if source_width * height > width * source_height {
        (width, (width * source_height / source_width) & !1)
    } else {
        ((height * source_width / source_height) & !1, height)
    };
    let left = ((width - inner_width) / 2) & !1;
    let top = ((height - inner_height) / 2) & !1;
    windows::Win32::Foundation::RECT {
        left: left as i32,
        top: top as i32,
        right: (left + inner_width) as i32,
        bottom: (top + inner_height) as i32,
    }
}

struct Surface {
    texture: ID3D11Texture2D,
    output: ID3D11VideoProcessorOutputView,
    readers: Arc<AtomicUsize>,
}
fn create_surface(
    desktop: &Desktop,
    mode: VideoMode,
    device: &ID3D11VideoDevice,
    enumerator: &ID3D11VideoProcessorEnumerator,
) -> Result<Rc<Surface>> {
    let texture = create_nv12(desktop, mode, false)?;
    let mut output = None;
    // SAFETY: The output texture and enumerator belong to this D3D11 device.
    unsafe {
        device.CreateVideoProcessorOutputView(
            &texture,
            enumerator,
            &D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                ..Default::default()
            },
            Some(&mut output),
        )?;
    }
    Ok(Rc::new(Surface {
        texture,
        output: required(output)?,
        readers: Arc::new(AtomicUsize::new(0)),
    }))
}
/// Keep this token until Media Foundation releases the input sample. A
/// completed encoded output alone does not prove the input is no longer held.
pub struct EncoderLease {
    readers: Arc<AtomicUsize>,
}
impl Drop for EncoderLease {
    fn drop(&mut self) {
        self.readers.fetch_sub(1, Ordering::Release);
    }
}

/// Keep this lease alive until the GPU/encoder consumer has finished using it.
pub struct Nv12Frame {
    surface: Rc<Surface>,
    pub mode: VideoMode,
    pub protected: bool,
}

impl Nv12Frame {
    pub fn encoder_lease(&self) -> EncoderLease {
        self.surface.readers.fetch_add(1, Ordering::AcqRel);
        EncoderLease {
            readers: self.surface.readers.clone(),
        }
    }
    /// DXGI reports masking for the frame as a whole, without protected rectangles.
    pub fn protected_content_notice(&self) -> Option<&'static str> {
        self.protected
            .then_some("Protected content can't be shared.")
    }

    pub fn texture(&self) -> &ID3D11Texture2D {
        &self.surface.texture
    }
}

fn required<T>(value: Option<T>) -> Result<T> {
    value.ok_or_else(|| Error::new(E_FAIL, "Windows returned a null interface"))
}

fn create_nv12(desktop: &Desktop, mode: VideoMode, staging: bool) -> Result<ID3D11Texture2D> {
    let (width, height) = mode.dimensions();
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_NV12,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: if staging {
            D3D11_USAGE_STAGING
        } else {
            D3D11_USAGE_DEFAULT
        },
        BindFlags: if staging {
            0
        } else {
            D3D11_BIND_RENDER_TARGET.0 as u32
        },
        CPUAccessFlags: if staging {
            D3D11_CPU_ACCESS_READ.0 as u32
        } else {
            0
        },
        MiscFlags: 0,
    };
    let mut texture = None;
    // SAFETY: The descriptor and optional texture out slot are valid.
    unsafe {
        desktop
            .device
            .CreateTexture2D(&desc, None, Some(&mut texture))?
    };
    required(texture)
}

pub struct Readback<'a> {
    desktop: &'a Desktop,
    texture: ID3D11Texture2D,
    mode: VideoMode,
}

impl<'a> Readback<'a> {
    pub fn open(desktop: &'a Desktop, mode: VideoMode) -> Result<Self> {
        Ok(Self {
            desktop,
            texture: create_nv12(desktop, mode, true)?,
            mode,
        })
    }

    pub fn read_into(&mut self, frame: &Nv12Frame, bytes: &mut [u8]) -> Result<()> {
        // The source texture and staging texture must have identical dimensions and device.
        // SAFETY: The texture is a live device child.
        let owner = unsafe { frame.texture().GetDevice()? };
        let (width, height) = self.mode.dimensions();
        if frame.mode != self.mode
            || &owner != self.desktop.device()
            || bytes.len() != (width * height * 3 / 2) as usize
        {
            return Err(Error::new(E_FAIL, "incompatible texture for NV12 readback"));
        }
        let context = &self.desktop.context;
        let width = width as usize;
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: The matching subresources are on the same device. The staging
        // texture is CPU-readable and stays mapped only for the row copies.
        unsafe {
            context.CopyResource(&self.texture, frame.texture());
            context.Map(&self.texture, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            let pitch = mapped.RowPitch as usize;
            if pitch < width || mapped.pData.is_null() {
                context.Unmap(&self.texture, 0);
                return Err(Error::new(E_FAIL, "invalid NV12 row mapping"));
            }
            for (row, bytes) in bytes.chunks_exact_mut(width).enumerate() {
                std::ptr::copy_nonoverlapping(
                    mapped.pData.cast::<u8>().add(row * pitch),
                    bytes.as_mut_ptr(),
                    width,
                );
            }
            context.Unmap(&self.texture, 0);
        }
        Ok(())
    }
    /// Copy directly into a software encoder's writable NV12 planes, including
    /// independent destination strides. No intermediate CPU image is allocated.
    pub fn read_planes(
        &mut self,
        frame: &Nv12Frame,
        y: &mut [u8],
        y_stride: usize,
        uv: &mut [u8],
        uv_stride: usize,
    ) -> Result<()> {
        let (width, height) = self.mode.dimensions();
        let (width, height) = (width as usize, height as usize);
        // SAFETY: The source is a live texture and its owning device is queried.
        let owner = unsafe { frame.texture().GetDevice()? };
        if frame.mode != self.mode
            || &owner != self.desktop.device()
            || y_stride < width
            || uv_stride < width
            || y_stride.checked_mul(height) != Some(y.len())
            || uv_stride.checked_mul(height / 2) != Some(uv.len())
        {
            return Err(Error::new(E_FAIL, "incompatible software encoder planes"));
        }
        let context = &self.desktop.context;
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: Both textures have matching NV12 layouts. Mapping completes
        // the GPU copy; each row copy stays within the validated destination.
        unsafe {
            context.CopyResource(&self.texture, frame.texture());
            context.Map(&self.texture, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            let pitch = mapped.RowPitch as usize;
            if pitch < width || mapped.pData.is_null() {
                context.Unmap(&self.texture, 0);
                return Err(Error::new(E_FAIL, "invalid NV12 mapping"));
            }
            for (row, destination) in y.chunks_exact_mut(y_stride).enumerate() {
                std::ptr::copy_nonoverlapping(
                    mapped.pData.cast::<u8>().add(row * pitch),
                    destination.as_mut_ptr(),
                    width,
                );
            }
            for (row, destination) in uv.chunks_exact_mut(uv_stride).enumerate() {
                std::ptr::copy_nonoverlapping(
                    mapped.pData.cast::<u8>().add((height + row) * pitch),
                    destination.as_mut_ptr(),
                    width,
                );
            }
            context.Unmap(&self.texture, 0);
        }
        Ok(())
    }
}
