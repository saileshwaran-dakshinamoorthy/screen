use remote_common::control::MAX_TEXT_BYTES;
use windows::{
    core::{Error, Result},
    Win32::{
        Foundation::{GlobalFree, E_INVALIDARG, HANDLE, HGLOBAL, HWND},
        System::{DataExchange::*, Memory::*},
    },
};

const UNICODE_TEXT: u32 = 13;

struct Clipboard;
impl Drop for Clipboard {
    fn drop(&mut self) {
        // SAFETY: This guard owns a successful OpenClipboard.
        let _ = unsafe { CloseClipboard() };
    }
}

pub fn read_text(owner: HWND) -> Result<Option<String>> {
    // SAFETY: Clipboard access is scoped by the guard. GlobalSize bounds the
    // UTF-16 scan and GlobalUnlock occurs before releasing the clipboard.
    unsafe {
        OpenClipboard(Some(owner))?;
        let _guard = Clipboard;
        if !IsClipboardFormatAvailable(UNICODE_TEXT).is_ok() {
            return Ok(None);
        }
        let handle = HGLOBAL(GetClipboardData(UNICODE_TEXT)?.0);
        let bytes = GlobalSize(handle);
        if !(2..=(MAX_TEXT_BYTES + 1) * 2).contains(&bytes) || !bytes.is_multiple_of(2) {
            return Err(Error::new(
                E_INVALIDARG,
                "clipboard text exceeds limit or has invalid size",
            ));
        }
        let pointer = GlobalLock(handle).cast::<u16>();
        if pointer.is_null() {
            return Err(Error::from_thread());
        }
        let units = std::slice::from_raw_parts(pointer, bytes / 2);
        let text = units
            .iter()
            .position(|&unit| unit == 0)
            .and_then(|end| String::from_utf16(&units[..end]).ok());
        let _ = GlobalUnlock(handle);
        let text =
            text.ok_or_else(|| Error::new(E_INVALIDARG, "clipboard has invalid Unicode text"))?;
        if text.len() > MAX_TEXT_BYTES {
            return Err(Error::new(E_INVALIDARG, "clipboard text exceeds limit"));
        }
        Ok(Some(text))
    }
}

pub fn write_text(owner: HWND, text: &str) -> Result<()> {
    if owner.is_invalid() || text.len() > MAX_TEXT_BYTES || text.contains('\0') {
        return Err(Error::new(E_INVALIDARG, "invalid clipboard owner or text"));
    }
    let units: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
    // SAFETY: The moveable allocation owns enough UTF-16 storage. Ownership
    // transfers to Windows only after SetClipboardData succeeds.
    unsafe {
        OpenClipboard(Some(owner))?;
        let _guard = Clipboard;
        let allocation = GlobalAlloc(GMEM_MOVEABLE, units.len() * 2)?;
        let pointer = GlobalLock(allocation).cast::<u16>();
        if pointer.is_null() {
            let _ = GlobalFree(Some(allocation));
            return Err(Error::from_thread());
        }
        std::ptr::copy_nonoverlapping(units.as_ptr(), pointer, units.len());
        let _ = GlobalUnlock(allocation);
        let result = EmptyClipboard()
            .and_then(|()| SetClipboardData(UNICODE_TEXT, Some(HANDLE(allocation.0))));
        if let Err(error) = result {
            let _ = GlobalFree(Some(allocation));
            return Err(error);
        }
        Ok(())
    }
}
