//! Small, explicitly loaded C ABI boundary to WebRTC's desktop AEC3.
use crate::MonoFrame;
use std::{ffi::c_void, os::windows::ffi::OsStrExt, path::Path};
use windows::{
    core::{s, Error, Result, PCWSTR},
    Win32::{
        Foundation::{FreeLibrary, E_FAIL, HMODULE},
        System::LibraryLoader::{
            GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR,
            LOAD_LIBRARY_SEARCH_SYSTEM32,
        },
    },
};
type Create = unsafe extern "C" fn() -> *mut c_void;
type Destroy = unsafe extern "C" fn(*mut c_void);
type Render = unsafe extern "C" fn(*mut c_void, *mut f32) -> i32;
type Capture = unsafe extern "C" fn(*mut c_void, *mut f32, i32) -> i32;

pub struct Aec3 {
    module: HMODULE,
    state: *mut c_void,
    destroy: Destroy,
    render: Render,
    capture: Capture,
}

impl Aec3 {
    pub fn open(path: &Path) -> Result<Self> {
        let path = path
            .canonicalize()
            .map_err(|error| Error::new(E_FAIL, error.to_string()))?;
        let wide: Vec<_> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        // SAFETY: Only this application's absolute native library is loaded.
        // All function signatures match the tracked native/aec.cpp C ABI.
        unsafe {
            let module = LoadLibraryExW(
                PCWSTR(wide.as_ptr()),
                None,
                LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
            )?;
            let loaded = (|| {
                let create: Create = std::mem::transmute(
                    GetProcAddress(module, s!("guide_aec_create"))
                        .ok_or_else(Error::from_thread)?,
                );
                let destroy: Destroy = std::mem::transmute(
                    GetProcAddress(module, s!("guide_aec_destroy"))
                        .ok_or_else(Error::from_thread)?,
                );
                let render: Render = std::mem::transmute(
                    GetProcAddress(module, s!("guide_aec_render"))
                        .ok_or_else(Error::from_thread)?,
                );
                let capture: Capture = std::mem::transmute(
                    GetProcAddress(module, s!("guide_aec_capture"))
                        .ok_or_else(Error::from_thread)?,
                );
                let state = create();
                if state.is_null() {
                    return Err(Error::new(E_FAIL, "AEC3 initialization failed"));
                }
                Ok(Self {
                    module,
                    state,
                    destroy,
                    render,
                    capture,
                })
            })();
            if loaded.is_err() {
                let _ = FreeLibrary(module);
            }
            loaded
        }
    }

    /// Supply the complete speaker-endpoint mix from WASAPI loopback, including
    /// other applications and Guide Bot playback, before processing microphone data.
    pub fn analyze_speakers(&mut self, reference: &mut MonoFrame) -> Result<()> {
        // SAFETY: state is owned by this object and reference holds 480 floats.
        check(unsafe { (self.render)(self.state, reference.as_mut_ptr()) })
    }

    pub fn process_microphone(&mut self, frame: &mut MonoFrame, delay_ms: u32) -> Result<()> {
        if delay_ms > 500 {
            return Err(Error::new(E_FAIL, "AEC delay exceeds 500 ms"));
        }
        // SAFETY: The state and fixed-size frame are live through the call.
        check(unsafe { (self.capture)(self.state, frame.as_mut_ptr(), delay_ms as i32) })
    }
}

impl Drop for Aec3 {
    fn drop(&mut self) {
        // SAFETY: The native processor is destroyed before unloading its code.
        unsafe {
            (self.destroy)(self.state);
            let _ = FreeLibrary(self.module);
        }
    }
}
fn check(code: i32) -> Result<()> {
    if code == 0 {
        Ok(())
    } else {
        Err(Error::new(E_FAIL, format!("WebRTC AEC3 returned {code}")))
    }
}
