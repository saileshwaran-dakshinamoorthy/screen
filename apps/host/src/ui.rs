use windows::{
    core::{w, Result, PCWSTR},
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, WPARAM},
        Graphics::Gdi::{InvalidateRect, UpdateWindow},
        System::LibraryLoader::GetModuleHandleW,
        UI::WindowsAndMessaging::*,
    },
};

// Closing, hiding, or minimizing the demo indicator ends its message loop.
// The session integration must treat that loop ending as immediate revocation.
unsafe extern "system" fn procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: Called by Windows for this registered window class. Each API uses
    // only the provided live HWND, and default processing handles other messages.
    unsafe {
        match message {
            WM_CLOSE => {
                let _ = DestroyWindow(window);
                LRESULT(0)
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            WM_SYSCOMMAND if wparam.0 & 0xfff0 == SC_MINIMIZE as usize => {
                let _ = DestroyWindow(window);
                LRESULT(0)
            }
            WM_TIMER => {
                if !IsWindowVisible(window).as_bool() || IsIconic(window).as_bool() {
                    let _ = DestroyWindow(window);
                } else {
                    let _ = SetWindowPos(
                        window,
                        Some(HWND_TOPMOST),
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                    );
                }
                LRESULT(0)
            }
            _ => DefWindowProcW(window, message, wparam, lparam),
        }
    }
}

pub fn run(approval_demo: bool) -> Result<()> {
    // SAFETY: The class name and strings are static, and the window lives until
    // the loop returns. UI operations stay on the creating thread.
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class = WNDCLASSW {
            hInstance: instance.into(),
            lpszClassName: w!("RemoteDesktopHostIndicator"),
            lpfnWndProc: Some(procedure),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 {
            return Err(windows::core::Error::from_thread());
        }
        if approval_demo {
            let choice = MessageBoxW(None,
                w!("Local approval demo. Allow a simulated connection? No remote peer is connected."),
                w!("Allow connection"), MB_YESNO | MB_DEFBUTTON2 | MB_ICONQUESTION | MB_TOPMOST);
            if choice != IDYES {
                return Ok(());
            }
        }
        let title = if approval_demo {
            w!("Guide Bot — BEING CONTROLLED — DEMO — Close to stop")
        } else {
            w!("Guide Bot Host — No active connection")
        };
        let window = CreateWindowExW(
            if approval_demo {
                WS_EX_TOPMOST
            } else {
                WINDOW_EX_STYLE(0)
            },
            class.lpszClassName,
            title,
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_VISIBLE,
            20,
            20,
            660,
            160,
            None,
            None,
            Some(instance.into()),
            None,
        )?;
        if !approval_demo {
            CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!("Open Guide Bot Host from your business portal to sign in and approve a Viewer connection. No screen, audio or input is being shared."), WS_CHILD | WS_VISIBLE, 20, 20, 600, 70, Some(window), None, Some(instance.into()), None)?;
        }
        let _ = InvalidateRect(Some(window), None, true);
        let _ = UpdateWindow(window);
        if SetTimer(Some(window), 1, 250, None) == 0 {
            let _ = DestroyWindow(window);
            return Err(windows::core::Error::from_thread());
        }
        let mut message = MSG::default();
        loop {
            let result = GetMessageW(&mut message, None, 0, 0).0;
            if result == -1 {
                return Err(windows::core::Error::from_thread());
            }
            if result == 0 {
                break;
            }
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
        Ok(())
    }
}

pub struct Indicator(HWND);

impl Indicator {
    pub fn approve(peer: &str, audio: bool) -> Option<remote_common::control::Permission> {
        Self::approve_for(peer, audio, std::time::Duration::from_secs(60))
    }
    pub fn approve_for(
        peer: &str,
        audio: bool,
        remaining: std::time::Duration,
    ) -> Option<remote_common::control::Permission> {
        let deadline =
            std::time::Instant::now() + remaining.min(std::time::Duration::from_secs(60));
        let sharing = if audio {
            "screen, microphone and other applications' audio"
        } else {
            "screen (audio is disabled)"
        };
        let message = format!("An authenticated Viewer at {peer} requests a session. Share your {sharing}? This request expires automatically.");
        if confirmation(&message, w!("Guide Bot — Allow connection"), deadline) != Some(true) {
            return None;
        }
        let control = confirmation("Also allow remote keyboard and mouse control? Choose No for view-only. Clipboard sharing remains off until you enable it.", w!("Guide Bot — Control permission"), deadline)?;
        Some(if control {
            remote_common::control::Permission::Control
        } else {
            remote_common::control::Permission::ViewOnly
        })
    }

    pub fn open(permission: remote_common::control::Permission) -> Result<Self> {
        // SAFETY: Static class data and the returned HWND live on this UI thread.
        unsafe {
            let instance = GetModuleHandleW(None)?;
            let class = WNDCLASSW {
                hInstance: instance.into(),
                lpszClassName: w!("GuideBotLiveIndicator"),
                lpfnWndProc: Some(procedure),
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                ..Default::default()
            };
            if RegisterClassW(&class) == 0 {
                return Err(windows::core::Error::from_thread());
            }
            let title = if permission == remote_common::control::Permission::Control {
                w!("Guide Bot — BEING CONTROLLED — Close to disconnect")
            } else {
                w!("Guide Bot — SCREEN IS BEING SHARED — VIEW ONLY — Close to disconnect")
            };
            let window = CreateWindowExW(
                WS_EX_TOPMOST,
                class.lpszClassName,
                title,
                WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_VISIBLE,
                20,
                20,
                740,
                310,
                None,
                None,
                Some(instance.into()),
                None,
            )?;
            let _ = UpdateWindow(window);
            Ok(Self(window))
        }
    }

    pub fn active(&self) -> bool {
        // SAFETY: This method pumps only the creating UI thread's messages.
        unsafe {
            let mut message = MSG::default();
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                if message.message == WM_QUIT {
                    return false;
                }
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
            if !IsWindow(Some(self.0)).as_bool()
                || !IsWindowVisible(self.0).as_bool()
                || IsIconic(self.0).as_bool()
            {
                return false;
            }
            SetWindowPos(
                self.0,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            )
            .is_ok()
        }
    }
    pub fn window(&self) -> HWND {
        self.0
    }
}

impl Drop for Indicator {
    fn drop(&mut self) {
        // SAFETY: A destroyed HWND is checked before a second destruction.
        unsafe {
            if IsWindow(Some(self.0)).as_bool() {
                let _ = DestroyWindow(self.0);
            }
        }
    }
}

unsafe extern "system" fn consent_procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: State is a boxed Cell owned by the modal UI loop below.
    unsafe {
        if message == WM_COMMAND && matches!(wparam.0 & 0xffff, 100 | 101) {
            let state =
                GetWindowLongPtrW(window, GWLP_USERDATA) as *const std::cell::Cell<Option<bool>>;
            if !state.is_null() {
                (*state).set(Some(wparam.0 & 0xffff == 100));
            }
            let _ = DestroyWindow(window);
            return LRESULT(0);
        }
        DefWindowProcW(window, message, wparam, lparam)
    }
}
fn confirmation(message: &str, title: PCWSTR, deadline: std::time::Instant) -> Option<bool> {
    // SAFETY: All handles, state and text remain on this UI thread. The state
    // pointer is removed before its allocation is freed, including on timeout.
    unsafe {
        let instance = GetModuleHandleW(None).ok()?;
        let class = WNDCLASSW {
            hInstance: instance.into(),
            lpszClassName: w!("GuideBotConsentDialog"),
            lpfnWndProc: Some(consent_procedure),
            hCursor: LoadCursorW(None, IDC_ARROW).ok()?,
            hbrBackground: windows::Win32::Graphics::Gdi::GetSysColorBrush(
                windows::Win32::Graphics::Gdi::COLOR_WINDOW,
            ),
            ..Default::default()
        };
        let _ = RegisterClassW(&class);
        let window = CreateWindowExW(
            WS_EX_TOPMOST,
            class.lpszClassName,
            title,
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_VISIBLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            680,
            250,
            None,
            None,
            Some(instance.into()),
            None,
        )
        .ok()?;
        let state = Box::new(std::cell::Cell::new(None));
        SetWindowLongPtrW(
            window,
            GWLP_USERDATA,
            (&*state as *const std::cell::Cell<Option<bool>>) as isize,
        );
        let text: Vec<_> = message.encode_utf16().chain(Some(0)).collect();
        let created = (|| -> Result<()> {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                PCWSTR(text.as_ptr()),
                WS_CHILD | WS_VISIBLE,
                20,
                20,
                630,
                100,
                Some(window),
                None,
                Some(instance.into()),
                None,
            )?;
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("BUTTON"),
                w!("Yes"),
                WS_CHILD | WS_VISIBLE | WS_TABSTOP,
                380,
                150,
                110,
                34,
                Some(window),
                Some(HMENU(std::ptr::without_provenance_mut(100))),
                Some(instance.into()),
                None,
            )?;
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("BUTTON"),
                w!("No"),
                WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32),
                510,
                150,
                110,
                34,
                Some(window),
                Some(HMENU(std::ptr::without_provenance_mut(101))),
                Some(instance.into()),
                None,
            )?;
            Ok(())
        })();
        while created.is_ok()
            && std::time::Instant::now() < deadline
            && IsWindow(Some(window)).as_bool()
        {
            let mut event = MSG::default();
            while PeekMessageW(&mut event, None, 0, 0, PM_REMOVE).as_bool() {
                if event.message == WM_QUIT {
                    break;
                }
                if !IsDialogMessageW(window, &event).as_bool() {
                    let _ = TranslateMessage(&event);
                    DispatchMessageW(&event);
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        if IsWindow(Some(window)).as_bool() {
            SetWindowLongPtrW(window, GWLP_USERDATA, 0);
            let _ = DestroyWindow(window);
        }
        state.get()
    }
}
