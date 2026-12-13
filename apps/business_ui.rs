use std::{cell::RefCell, time::Duration};
use windows::Win32::UI::Controls::EM_SETLIMITTEXT;
use windows::{
    core::{w, Result, PCWSTR},
    Win32::{Foundation::*, System::LibraryLoader::GetModuleHandleW, UI::WindowsAndMessaging::*},
};

pub struct Credentials {
    pub email: String,
    pub password: String,
    pub viewer_id: String,
}
impl Drop for Credentials {
    fn drop(&mut self) {
        let mut bytes = std::mem::take(&mut self.password).into_bytes();
        bytes.fill(0);
    }
}
struct LoginState {
    email: HWND,
    password: HWND,
    viewer: HWND,
    result: Option<Credentials>,
}
unsafe extern "system" fn procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: State is boxed on the UI thread and outlives its window.
    unsafe {
        if message == WM_COMMAND && wparam.0 & 0xffff == 1 {
            let pointer = GetWindowLongPtrW(window, GWLP_USERDATA) as *const RefCell<LoginState>;
            if !pointer.is_null() {
                if let Ok(mut state) = (*pointer).try_borrow_mut() {
                    state.result = Some(Credentials {
                        email: read(state.email, 255),
                        password: read(state.password, 129),
                        viewer_id: read(state.viewer, 12),
                    });
                    let _ = DestroyWindow(window);
                    return LRESULT(0);
                }
            }
        }
        if message == WM_CLOSE {
            let _ = DestroyWindow(window);
            return LRESULT(0);
        }
        DefWindowProcW(window, message, wparam, lparam)
    }
}
unsafe fn read(window: HWND, max: usize) -> String {
    if window.is_invalid() {
        return String::new();
    }
    let mut text = vec![0; max];
    // SAFETY: The HWND is live and GetWindowTextW bounds writes to this slice.
    let count = unsafe { GetWindowTextW(window, &mut text) };
    String::from_utf16_lossy(&text[..count as usize])
}
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}
pub fn show_error(message: &str) {
    let message: String = message.chars().take(1000).collect();
    let message = wide(&message);
    // SAFETY: The terminated text stays live until the informational dialog closes.
    unsafe {
        MessageBoxW(
            None,
            PCWSTR(message.as_ptr()),
            w!("Guide Bot — Connection unavailable"),
            MB_OK | MB_ICONERROR | MB_TOPMOST,
        );
    }
}

pub struct Waiting {
    window: HWND,
    label: HWND,
}
impl Waiting {
    pub fn open(title: &str, text: &str) -> Result<Self> {
        // SAFETY: Static callback/class data live for the process. UI handles
        // are used and destroyed on the creating thread.
        unsafe {
            let instance = GetModuleHandleW(None)?;
            let class = WNDCLASSW {
                hInstance: instance.into(),
                lpszClassName: w!("GuideBotBusinessDialog"),
                lpfnWndProc: Some(procedure),
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                ..Default::default()
            };
            // Reusing this class after the login window closes is intentional.
            let _ = RegisterClassW(&class);
            let title = wide(title);
            let text = wide(text);
            let window = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class.lpszClassName,
                PCWSTR(title.as_ptr()),
                WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_VISIBLE,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                620,
                340,
                None,
                None,
                Some(instance.into()),
                None,
            )?;
            let label = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                PCWSTR(text.as_ptr()),
                WS_CHILD | WS_VISIBLE,
                20,
                16,
                570,
                56,
                Some(window),
                None,
                Some(instance.into()),
                None,
            )?;
            Ok(Self { window, label })
        }
    }
    pub fn active(&self) -> bool {
        // SAFETY: Message dispatch and window access stay on this UI thread.
        unsafe {
            let mut message = MSG::default();
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                if message.message == WM_QUIT {
                    return false;
                }
                if !IsDialogMessageW(self.window, &message).as_bool() {
                    let _ = TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
            }
            IsWindow(Some(self.window)).as_bool()
        }
    }
    pub fn text(&self, text: &str) {
        let text = wide(text);
        // SAFETY: The terminated buffer and owned label remain live.
        let _ = unsafe { SetWindowTextW(self.label, PCWSTR(text.as_ptr())) };
    }
}
impl Drop for Waiting {
    fn drop(&mut self) {
        // SAFETY: Clearing the state pointer prevents callbacks from borrowing
        // login state after its owner has returned.
        unsafe {
            if IsWindow(Some(self.window)).as_bool() {
                SetWindowLongPtrW(self.window, GWLP_USERDATA, 0);
                let _ = DestroyWindow(self.window);
            }
        }
    }
}
pub fn login(origin: &str, host: bool, target_id: &str) -> Result<Option<Credentials>> {
    let dialog = Waiting::open(
        "Guide Bot — Business sign in",
        &format!("Sign in to {origin}"),
    )?;
    // SAFETY: Child controls and boxed state live until the parent closes.
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let field = |label: PCWSTR, y: i32, password: bool| -> Result<HWND> {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                label,
                WS_CHILD | WS_VISIBLE,
                20,
                y,
                170,
                24,
                Some(dialog.window),
                None,
                Some(instance.into()),
                None,
            )?;
            CreateWindowExW(
                WS_EX_CLIENTEDGE,
                w!("EDIT"),
                w!(""),
                WS_CHILD
                    | WS_VISIBLE
                    | WS_TABSTOP
                    | WINDOW_STYLE(ES_AUTOHSCROLL as u32)
                    | if password {
                        WINDOW_STYLE(ES_PASSWORD as u32)
                    } else {
                        WINDOW_STYLE(0)
                    },
                200,
                y,
                360,
                28,
                Some(dialog.window),
                None,
                Some(instance.into()),
                None,
            )
        };
        let email = field(w!("Email"), 80, false)?;
        let password = field(w!("Password"), 120, true)?;
        let viewer = if host {
            field(w!("Waiting Viewer ID"), 160, false)?
        } else {
            HWND::default()
        };
        if host {
            let target = wide(target_id);
            let _ = SetWindowTextW(viewer, PCWSTR(target.as_ptr()));
        }
        SendMessageW(email, EM_SETLIMITTEXT, Some(WPARAM(254)), None);
        SendMessageW(password, EM_SETLIMITTEXT, Some(WPARAM(128)), None);
        if host {
            SendMessageW(viewer, EM_SETLIMITTEXT, Some(WPARAM(11)), None);
        }
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("BUTTON"),
            w!("Sign in"),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP,
            200,
            220,
            150,
            34,
            Some(dialog.window),
            Some(HMENU(std::ptr::without_provenance_mut(1))),
            Some(instance.into()),
            None,
        )?;
        let state = Box::new(RefCell::new(LoginState {
            email,
            password,
            viewer,
            result: None,
        }));
        SetWindowLongPtrW(
            dialog.window,
            GWLP_USERDATA,
            (&*state as *const RefCell<LoginState>) as isize,
        );
        while dialog.active() {
            std::thread::sleep(Duration::from_millis(10));
        }
        let result = state.borrow_mut().result.take();
        Ok(result)
    }
}
