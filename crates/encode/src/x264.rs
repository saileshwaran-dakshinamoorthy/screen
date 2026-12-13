//! Checked C ABI to the matching FFmpeg/libx264 runtime, loaded only on fallback.
use remote_capture::{Desktop, Nv12Frame, Readback, VideoMode};
use std::{ffi::c_void, os::windows::ffi::OsStrExt, path::Path};
use windows::{
    core::{s, Error, Result, PCWSTR},
    Win32::{
        Foundation::{FreeLibrary, E_FAIL, E_INVALIDARG, HMODULE},
        System::LibraryLoader::{
            GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR,
            LOAD_LIBRARY_SEARCH_SYSTEM32,
        },
    },
};
#[repr(C)]
#[derive(Default)]
struct Planes {
    y: *mut u8,
    uv: *mut u8,
    y_stride: u32,
    uv_stride: u32,
    width: u32,
    height: u32,
}
type Create = unsafe extern "C" fn(u32, u32, u32, u32) -> *mut c_void;
type Input = unsafe extern "C" fn(*mut c_void, *mut Planes) -> i32;
type Encode = unsafe extern "C" fn(*mut c_void, i32, *mut u8, u32, *mut i32) -> i32;
type Bitrate = unsafe extern "C" fn(*mut c_void, u32) -> i32;
type Destroy = unsafe extern "C" fn(*mut c_void);

pub struct X264 {
    module: HMODULE,
    state: *mut c_void,
    input: Input,
    encode: Encode,
    bitrate: Bitrate,
    destroy: Destroy,
}
impl X264 {
    pub fn open(path: &Path, bitrate: u32) -> Result<Self> {
        if !(300_000..=20_000_000).contains(&bitrate) {
            return Err(Error::new(
                E_INVALIDARG,
                "software bitrate is outside bounds",
            ));
        }
        let path = path
            .canonicalize()
            .map_err(|error| Error::new(E_FAIL, error.to_string()))?;
        let wide: Vec<_> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        // SAFETY: The absolute app-local shim and its matching dependencies are
        // loaded without searching the current directory or PATH. Signatures
        // match native/x264.cpp; the ABI and FFmpeg major versions are checked.
        unsafe {
            let module = LoadLibraryExW(
                PCWSTR(wide.as_ptr()),
                None,
                LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
            )?;
            let loaded = (|| {
                let abi: unsafe extern "C" fn() -> u32 = std::mem::transmute(
                    GetProcAddress(module, s!("guide_x264_abi")).ok_or_else(Error::from_thread)?,
                );
                if abi() != 1 {
                    return Err(Error::new(E_FAIL, "unsupported software encoder ABI"));
                }
                let create: Create = std::mem::transmute(
                    GetProcAddress(module, s!("guide_x264_create"))
                        .ok_or_else(Error::from_thread)?,
                );
                let input: Input = std::mem::transmute(
                    GetProcAddress(module, s!("guide_x264_input"))
                        .ok_or_else(Error::from_thread)?,
                );
                let encode: Encode = std::mem::transmute(
                    GetProcAddress(module, s!("guide_x264_encode"))
                        .ok_or_else(Error::from_thread)?,
                );
                let bitrate_fn: Bitrate = std::mem::transmute(
                    GetProcAddress(module, s!("guide_x264_bitrate"))
                        .ok_or_else(Error::from_thread)?,
                );
                let destroy: Destroy = std::mem::transmute(
                    GetProcAddress(module, s!("guide_x264_destroy"))
                        .ok_or_else(Error::from_thread)?,
                );
                let state = create(1280, 720, 30, bitrate);
                if state.is_null() {
                    return Err(Error::new(E_FAIL, "libx264 initialization failed"));
                }
                Ok(Self {
                    module,
                    state,
                    input,
                    encode,
                    bitrate: bitrate_fn,
                    destroy,
                })
            })();
            if loaded.is_err() {
                let _ = FreeLibrary(module);
            }
            loaded
        }
    }
    fn write_input(
        &mut self,
        write: impl FnOnce(&mut [u8], usize, &mut [u8], usize) -> Result<()>,
    ) -> Result<()> {
        let mut planes = Planes::default();
        // SAFETY: The context returns exclusively writable AVFrame planes.
        // They remain borrowed only until write completes, before encoding.
        unsafe {
            if (self.input)(self.state, &mut planes) != 0
                || planes.y.is_null()
                || planes.uv.is_null()
                || (planes.width, planes.height) != (1280, 720)
                || !(1280..=16384).contains(&planes.y_stride)
                || !(1280..=16384).contains(&planes.uv_stride)
            {
                return Err(Error::new(E_FAIL, "invalid writable x264 planes"));
            }
            let y_len = planes.y_stride as usize * 720;
            let uv_len = planes.uv_stride as usize * 360;
            let (y, uv) = (planes.y as usize, planes.uv as usize);
            let y_end = y
                .checked_add(y_len)
                .ok_or_else(|| Error::new(E_FAIL, "Y plane address overflow"))?;
            let uv_end = uv
                .checked_add(uv_len)
                .ok_or_else(|| Error::new(E_FAIL, "UV plane address overflow"))?;
            if y_end > uv && uv_end > y {
                return Err(Error::new(E_FAIL, "overlapping x264 planes"));
            }
            write(
                std::slice::from_raw_parts_mut(planes.y, y_len),
                planes.y_stride as usize,
                std::slice::from_raw_parts_mut(planes.uv, uv_len),
                planes.uv_stride as usize,
            )
        }
    }
    fn packet(&mut self, keyframe: bool, output: &mut Vec<u8>, maximum: usize) -> Result<bool> {
        if maximum > 512 * 1024 || output.len() >= maximum || output.capacity() < maximum {
            return Err(Error::new(
                E_INVALIDARG,
                "reserve the bounded packet buffer before encoding",
            ));
        }
        let mut key = 0;
        // SAFETY: The shim writes at most the spare reserved capacity and
        // reports initialized bytes. No other pointer aliases this storage.
        unsafe {
            let size = (self.encode)(
                self.state,
                i32::from(keyframe),
                output.as_mut_ptr().add(output.len()),
                (maximum - output.len()) as u32,
                &mut key,
            );
            if size <= 0 || size as usize > maximum - output.len() {
                return Err(Error::new(
                    E_FAIL,
                    "libx264 produced no bounded low-latency packet",
                ));
            }
            output.set_len(output.len() + size as usize);
        }
        Ok(key != 0)
    }
    pub fn set_bitrate(&mut self, bitrate: u32) -> Result<()> {
        if !(300_000..=20_000_000).contains(&bitrate) {
            return Err(Error::new(
                E_INVALIDARG,
                "software bitrate is outside bounds",
            ));
        }
        // SAFETY: This context is exclusively owned and the bitrate is bounded.
        if unsafe { (self.bitrate)(self.state, bitrate) } != 0 {
            return Err(Error::new(E_FAIL, "libx264 bitrate change failed"));
        }
        Ok(())
    }
    /// Diagnostic path independent of a GPU or desktop: generated NV12 pattern.
    pub fn synthetic(
        &mut self,
        index: usize,
        force_keyframe: bool,
        output: &mut Vec<u8>,
    ) -> Result<bool> {
        self.write_input(|y, stride, uv, _| {
            y.fill(16);
            uv.fill(128);
            let left = index * 7 % 1180;
            for row in 100..200 {
                y[row * stride + left..row * stride + left + 100].fill(200);
            }
            Ok(())
        })?;
        self.packet(force_keyframe, output, 512 * 1024)
    }
}
impl Drop for X264 {
    fn drop(&mut self) {
        // SAFETY: Destroy the context before unloading the functions it uses.
        unsafe {
            (self.destroy)(self.state);
            let _ = FreeLibrary(self.module);
        }
    }
}
pub struct SoftwareEncoder<'a> {
    codec: X264,
    readback: Readback<'a>,
    force: bool,
}
impl<'a> SoftwareEncoder<'a> {
    pub fn open(desktop: &'a Desktop, bitrate: u32) -> Result<Self> {
        let path = std::env::current_exe()
            .map_err(|error| Error::new(E_FAIL, error.to_string()))?
            .with_file_name("guide_x264.dll");
        Ok(Self {
            codec: X264::open(&path, bitrate)?,
            readback: Readback::open(desktop, VideoMode::Hd30)?,
            force: true,
        })
    }
    pub fn encode_into(
        &mut self,
        frame: &Nv12Frame,
        output: &mut Vec<u8>,
        maximum: usize,
    ) -> Result<bool> {
        if frame.mode != VideoMode::Hd30 {
            return Err(Error::new(
                E_INVALIDARG,
                "software fallback requires 720p30",
            ));
        }
        let readback = &mut self.readback;
        self.codec.write_input(|y, y_stride, uv, uv_stride| {
            readback.read_planes(frame, y, y_stride, uv, uv_stride)
        })?;
        let keyframe = self.codec.packet(self.force, output, maximum)?;
        self.force = false;
        Ok(keyframe)
    }
    pub fn request_keyframe(&mut self) {
        self.force = true;
    }
    pub fn set_bitrate(&mut self, bitrate: u32) -> Result<()> {
        self.codec.set_bitrate(bitrate)
    }
}
