use std::mem::ManuallyDrop;
use windows::{
    core::{Error, Interface, Result, BOOL},
    Win32::{
        Foundation::{CloseHandle, E_FAIL, HANDLE, HWND, WAIT_OBJECT_0},
        Graphics::{
            Direct3D::D3D_DRIVER_TYPE_HARDWARE,
            Direct3D11::*,
            Dxgi::{Common::*, *},
        },
        Media::MediaFoundation::{IMFDXGIBuffer, IMFSample},
        System::Threading::WaitForSingleObject,
    },
};

/// Owns the shared decoder/render device and a two-buffer flip-model swapchain.
pub struct Presenter {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    swapchain: IDXGISwapChain2,
    latency: HANDLE,
    video_device: ID3D11VideoDevice,
    video_context: ID3D11VideoContext,
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
}

impl Presenter {
    /// The caller keeps this window alive and calls on the window's UI thread.
    pub fn open(window: HWND, width: u32, height: u32) -> Result<Self> {
        let mut device = None;
        let mut context = None;
        // SAFETY: Writable out slots and a live HWND are used to create the device
        // and swapchain. All rendering resources belong to this device.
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
            let device = required(device)?;
            let context = required(context)?;
            let multithread: ID3D11Multithread = context.cast()?;
            let _ = multithread.SetMultithreadProtected(true);
            let dxgi: IDXGIDevice = device.cast()?;
            let adapter = dxgi.GetAdapter()?;
            let factory: IDXGIFactory2 = adapter.GetParent()?;
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: width,
                Height: height,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                AlphaMode: DXGI_ALPHA_MODE_IGNORE,
                Flags: DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT.0 as u32,
                ..Default::default()
            };
            let swapchain: IDXGISwapChain2 = factory
                .CreateSwapChainForHwnd(&device, window, &desc, None, None::<&IDXGIOutput>)?
                .cast()?;
            factory.MakeWindowAssociation(window, DXGI_MWA_NO_ALT_ENTER)?;
            swapchain.SetMaximumFrameLatency(1)?;
            let video_device: ID3D11VideoDevice = device.cast()?;
            let video_context: ID3D11VideoContext = context.cast()?;
            let content = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputFrameRate: DXGI_RATIONAL {
                    Numerator: 60,
                    Denominator: 1,
                },
                InputWidth: width,
                InputHeight: height,
                OutputFrameRate: DXGI_RATIONAL {
                    Numerator: 60,
                    Denominator: 1,
                },
                OutputWidth: width,
                OutputHeight: height,
                Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
            };
            let enumerator = video_device.CreateVideoProcessorEnumerator(&content)?;
            let processor = video_device.CreateVideoProcessor(&enumerator, 0)?;
            video_context.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
            // Acquire the owned handle after all fallible COM setup succeeds.
            let latency = swapchain.GetFrameLatencyWaitableObject();
            if latency.is_invalid() {
                return Err(Error::new(
                    E_FAIL,
                    "swapchain returned no frame-latency handle",
                ));
            }
            Ok(Self {
                device,
                context,
                swapchain,
                latency,
                video_device,
                video_context,
                enumerator,
                processor,
            })
        }
    }

    pub fn device(&self) -> &ID3D11Device {
        &self.device
    }

    /// Convert the decoder's NV12 array slice directly into the swapchain buffer.
    pub fn present(&mut self, sample: &IMFSample) -> Result<()> {
        // SAFETY: The sample owns its D3D11 texture. The input array slice is
        // obtained from the same buffer, and both views stay alive through the blit.
        unsafe {
            if WaitForSingleObject(self.latency, 100) != WAIT_OBJECT_0 {
                return Err(Error::new(E_FAIL, "presentation wait timed out"));
            }
            let buffer: IMFDXGIBuffer = sample.GetBufferByIndex(0)?.cast()?;
            let mut resource = None;
            buffer.GetResource(&ID3D11Texture2D::IID, &mut resource as *mut _ as *mut _)?;
            let texture: ID3D11Texture2D = required(resource)?;
            let subresource = buffer.GetSubresourceIndex()?;
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            texture.GetDesc(&mut desc);
            if desc.Format != DXGI_FORMAT_NV12 || desc.MipLevels == 0 {
                return Err(Error::new(
                    E_FAIL,
                    "decoder did not produce an NV12 surface",
                ));
            }
            let mut input = None;
            let input_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_VPIV {
                        MipSlice: subresource % desc.MipLevels,
                        ArraySlice: subresource / desc.MipLevels,
                    },
                },
                ..Default::default()
            };
            self.video_device.CreateVideoProcessorInputView(
                &texture,
                &self.enumerator,
                &input_desc,
                Some(&mut input),
            )?;
            let backbuffer: ID3D11Texture2D = self.swapchain.GetBuffer(0)?;
            let mut output = None;
            self.video_device.CreateVideoProcessorOutputView(
                &backbuffer,
                &self.enumerator,
                &D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                    ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                    ..Default::default()
                },
                Some(&mut output),
            )?;
            let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: BOOL(1),
                pInputSurface: ManuallyDrop::new(input),
                ..Default::default()
            };
            let result = self.video_context.VideoProcessorBlt(
                &self.processor,
                &required(output)?,
                0,
                std::slice::from_ref(&stream),
            );
            ManuallyDrop::drop(&mut stream.pInputSurface);
            result?;
            self.context.Flush();
            self.swapchain.Present(1, DXGI_PRESENT(0)).ok()
        }
    }
}

impl Drop for Presenter {
    fn drop(&mut self) {
        // SAFETY: This object owns the handle returned by the swapchain.
        let _ = unsafe { CloseHandle(self.latency) };
    }
}

fn required<T>(value: Option<T>) -> Result<T> {
    value.ok_or_else(|| Error::new(E_FAIL, "D3D11 returned a null interface"))
}
