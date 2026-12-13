use remote_audio::session::VolumeControls;
use remote_common::control::ControlMessage;
use std::{
    cell::RefCell, collections::VecDeque, ffi::OsString, os::windows::ffi::OsStringExt,
    path::PathBuf,
};
use windows::{
    core::{w, Error, Result, PCWSTR},
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, WPARAM},
        System::{DataExchange::GetClipboardSequenceNumber, LibraryLoader::GetModuleHandleW},
        UI::{Controls::Dialogs::*, WindowsAndMessaging::*},
    },
};

pub enum Action {
    Send(ControlMessage),
    PickFile,
}

struct State {
    input: HWND,
    history: HWND,
    progress: HWND,
    clipboard: HWND,
    voice: HWND,
    system: HWND,
    microphone: HWND,
    events: VecDeque<Action>,
    messages: VecDeque<String>,
    enabled: bool,
    clipboard_allowed: bool,
    clipboard_enabled: bool,
    volumes: VolumeControls,
    audio_available: bool,
    system_available: bool,
}

unsafe extern "system" fn procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: The boxed State remains at this address until Panel destroys its
    // window. Windows dispatches these messages only on the creating thread.
    unsafe {
        let pointer = GetWindowLongPtrW(window, GWLP_USERDATA) as *const RefCell<State>;
        if message == WM_COMMAND && !pointer.is_null() {
            let Ok(mut state) = (*pointer).try_borrow_mut() else {
                return LRESULT(0);
            };
            let id = (wparam.0 & 0xffff) as u16;
            if !state.enabled {
                return LRESULT(0);
            }
            match id {
                2 => {
                    let mut text = [0; 16_385];
                    let count = GetWindowTextW(state.input, &mut text);
                    let text = String::from_utf16_lossy(&text[..count as usize]);
                    let outgoing = ControlMessage::Chat(text.clone());
                    if !text.is_empty() && outgoing.validate() && state.events.len() < 64 {
                        state.events.push_back(Action::Send(outgoing));
                        append(&mut state, &format!("You: {text}"));
                        let _ = SetWindowTextW(state.input, w!(""));
                    }
                }
                3 if state.events.len() < 64 => state.events.push_back(Action::PickFile),
                4 if state.clipboard_allowed => {
                    state.clipboard_enabled = !state.clipboard_enabled;
                    let _ = SetWindowTextW(
                        state.clipboard,
                        if state.clipboard_enabled {
                            w!("Clipboard: on")
                        } else {
                            w!("Clipboard: off")
                        },
                    );
                }
                5 | 6 if state.audio_available => {
                    let (voice, _) = state.volumes.levels();
                    state.volumes.set_voice(if id == 5 {
                        voice.saturating_sub(10)
                    } else {
                        voice + 10
                    });
                    let (voice, _) = state.volumes.levels();
                    set_text(state.voice, &format!("Voice {voice}%"));
                }
                7 | 8 if state.system_available => {
                    let (_, system) = state.volumes.levels();
                    state.volumes.set_system(if id == 7 {
                        system.saturating_sub(10)
                    } else {
                        system + 10
                    });
                    let (_, system) = state.volumes.levels();
                    set_text(state.system, &format!("System {system}%"));
                }
                13 if state.audio_available => {
                    let muted = !state.volumes.microphone_muted();
                    state.volumes.set_microphone_muted(muted);
                    set_text(
                        state.microphone,
                        if muted {
                            "Microphone: muted"
                        } else {
                            "Microphone: on"
                        },
                    );
                }
                _ => {}
            }
            return LRESULT(0);
        }
        DefWindowProcW(window, message, wparam, lparam)
    }
}

fn set_text(window: HWND, text: &str) {
    let text: Vec<_> = text.encode_utf16().chain(Some(0)).collect();
    // SAFETY: The string stays live for this synchronous call.
    let _ = unsafe { SetWindowTextW(window, PCWSTR(text.as_ptr())) };
}

fn append(state: &mut State, message: &str) {
    if state.messages.len() == 8 {
        state.messages.pop_front();
    }
    state.messages.push_back(message.to_owned());
    set_text(
        state.history,
        &state
            .messages
            .iter()
            .cloned()
            .collect::<Vec<_>>()
            .join("\r\n"),
    );
}

pub struct Panel {
    handle: HWND,
    state: Box<RefCell<State>>,
    clipboard_sequence: u32,
    local_revision: u64,
    remote_revision: u64,
    last_progress: (u64, u64),
}

impl Panel {
    pub fn open(parent: HWND, y: i32, width: i32) -> Result<Self> {
        // SAFETY: All controls are children of the live Panel window. State is
        // attached only after initialization and remains boxed at a stable address.
        unsafe {
            let instance = GetModuleHandleW(None)?;
            let class = WNDCLASSW {
                hInstance: instance.into(),
                lpszClassName: w!("GuideBotSessionPanel"),
                lpfnWndProc: Some(procedure),
                ..Default::default()
            };
            if RegisterClassW(&class) == 0 {
                return Err(Error::from_thread());
            }
            let handle = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class.lpszClassName,
                w!(""),
                WS_CHILD | WS_VISIBLE,
                0,
                y,
                width,
                200,
                Some(parent),
                None,
                Some(instance.into()),
                None,
            )?;
            let child = |class, text, id, x, y, width, height, extra| {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    class,
                    text,
                    WS_CHILD | WS_VISIBLE | extra,
                    x,
                    y,
                    width,
                    height,
                    Some(handle),
                    Some(HMENU(id as *mut core::ffi::c_void)),
                    Some(instance.into()),
                    None,
                )
            };
            let input = child(
                w!("EDIT"),
                w!(""),
                1,
                10,
                10,
                width - 310,
                28,
                WS_BORDER | WS_TABSTOP | WINDOW_STYLE(0x80),
            )?;
            let _ = SendMessageW(input, 0x00c5, Some(WPARAM(16_384)), Some(LPARAM(0)));
            child(
                w!("BUTTON"),
                w!("Send chat"),
                2,
                width - 290,
                10,
                90,
                28,
                WS_TABSTOP,
            )?;
            child(
                w!("BUTTON"),
                w!("Send file"),
                3,
                width - 190,
                10,
                80,
                28,
                WS_TABSTOP,
            )?;
            let clipboard = child(
                w!("BUTTON"),
                w!("Clipboard: off"),
                4,
                width - 100,
                10,
                95,
                28,
                WS_TABSTOP,
            )?;
            let history = child(
                w!("EDIT"),
                w!(""),
                9,
                10,
                45,
                width - 20,
                80,
                WS_BORDER | WS_VSCROLL | WINDOW_STYLE(0x4 | 0x800),
            )?;
            let progress = child(
                w!("STATIC"),
                w!(""),
                10,
                10,
                133,
                width - 20,
                24,
                WINDOW_STYLE(0),
            )?;
            let voice = child(
                w!("STATIC"),
                w!("Voice 100%"),
                11,
                10,
                165,
                105,
                24,
                WINDOW_STYLE(0),
            )?;
            child(w!("BUTTON"), w!("-"), 5, 120, 160, 35, 28, WS_TABSTOP)?;
            child(w!("BUTTON"), w!("+"), 6, 160, 160, 35, 28, WS_TABSTOP)?;
            let system = child(
                w!("STATIC"),
                w!("System 100%"),
                12,
                215,
                165,
                115,
                24,
                WINDOW_STYLE(0),
            )?;
            child(w!("BUTTON"), w!("-"), 7, 335, 160, 35, 28, WS_TABSTOP)?;
            child(w!("BUTTON"), w!("+"), 8, 375, 160, 35, 28, WS_TABSTOP)?;
            let microphone = child(
                w!("BUTTON"),
                w!("Microphone: off"),
                13,
                435,
                160,
                210,
                28,
                WS_TABSTOP,
            )?;
            let state = Box::new(RefCell::new(State {
                input,
                history,
                progress,
                clipboard,
                voice,
                system,
                microphone,
                events: VecDeque::new(),
                messages: VecDeque::new(),
                enabled: false,
                clipboard_allowed: false,
                clipboard_enabled: false,
                volumes: VolumeControls::default(),
                audio_available: false,
                system_available: false,
            }));
            SetWindowLongPtrW(
                handle,
                GWLP_USERDATA,
                (&*state as *const RefCell<State>) as isize,
            );
            Ok(Self {
                handle,
                state,
                clipboard_sequence: GetClipboardSequenceNumber(),
                local_revision: 0,
                remote_revision: 0,
                last_progress: (0, 0),
            })
        }
    }
    pub fn enable(&mut self, clipboard: bool) {
        let mut state = self.state.borrow_mut();
        state.enabled = true;
        state.clipboard_allowed = clipboard;
        state.clipboard_enabled = false;
    }
    pub fn audio_available(&mut self, available: bool, system: bool) {
        let mut state = self.state.borrow_mut();
        state.audio_available = available;
        state.system_available = available && system;
        set_text(
            state.microphone,
            if available {
                if state.volumes.microphone_muted() {
                    "Microphone: muted"
                } else {
                    "Microphone: on"
                }
            } else {
                "Microphone: off"
            },
        );
        if !state.system_available {
            set_text(state.system, "System: off");
        }
    }
    pub fn volumes(&self) -> VolumeControls {
        self.state.borrow().volumes.clone()
    }
    pub fn next_action(&mut self) -> Option<Action> {
        self.state.borrow_mut().events.pop_front()
    }
    pub fn log(&mut self, message: &str) {
        append(&mut self.state.borrow_mut(), message);
    }
    pub fn progress(&mut self, done: u64, total: u64) {
        if self.last_progress == (done, total) {
            return;
        }
        self.last_progress = (done, total);
        let window = self.state.borrow().progress;
        if total == 0 {
            set_text(window, "");
        } else {
            set_text(window, &format!("File transfer: {done} / {total} bytes"));
        }
    }
    pub fn read_clipboard(&mut self) -> Option<ControlMessage> {
        if !self.state.borrow().clipboard_enabled {
            return None;
        }
        // SAFETY: This reads a local monotonically changing clipboard sequence.
        let sequence = unsafe { GetClipboardSequenceNumber() };
        if sequence == self.clipboard_sequence {
            return None;
        }
        let text = remote_input::clipboard::read_text(self.handle).ok()??;
        self.clipboard_sequence = sequence;
        self.local_revision = self.local_revision.checked_add(1)?;
        Some(ControlMessage::Clipboard {
            revision: self.local_revision,
            text,
        })
    }
    pub fn apply_clipboard(&mut self, revision: u64, text: &str) -> Result<()> {
        if !self.state.borrow().clipboard_enabled || revision <= self.remote_revision {
            return Ok(());
        }
        remote_input::clipboard::write_text(self.handle, text)?;
        self.remote_revision = revision;
        // SAFETY: Snapshot after writing suppresses clipboard echo.
        self.clipboard_sequence = unsafe { GetClipboardSequenceNumber() };
        Ok(())
    }
    pub fn pick_file(&self) -> Option<PathBuf> {
        let mut file = [0u16; 32768];
        let mut info = OPENFILENAMEW {
            lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
            hwndOwner: self.handle,
            lpstrFile: windows::core::PWSTR(file.as_mut_ptr()),
            nMaxFile: file.len() as u32,
            Flags: OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR,
            ..Default::default()
        };
        // SAFETY: The file buffer remains live through the modal picker.
        if !unsafe { GetOpenFileNameW(&mut info) }.as_bool() {
            return None;
        }
        let length = file.iter().position(|&unit| unit == 0)?;
        Some(PathBuf::from(OsString::from_wide(&file[..length])))
    }
    pub fn approve_file(&self, name: &str, size: u64) -> bool {
        let message: Vec<_> =
            format!("Receive {name} ({size} bytes) into Guide Bot's Received folder?")
                .encode_utf16()
                .chain(Some(0))
                .collect();
        // SAFETY: The terminated UTF-16 prompt remains live during the modal call.
        unsafe {
            MessageBoxW(
                Some(self.handle),
                PCWSTR(message.as_ptr()),
                w!("Guide Bot file transfer"),
                MB_YESNO | MB_DEFBUTTON2 | MB_ICONQUESTION,
            ) == IDYES
        }
    }
}
impl Drop for Panel {
    fn drop(&mut self) {
        // SAFETY: Clear the callback pointer and destroy child controls before
        // releasing the boxed State. Parent teardown may already have destroyed it.
        unsafe {
            if IsWindow(Some(self.handle)).as_bool() {
                SetWindowLongPtrW(self.handle, GWLP_USERDATA, 0);
                let _ = DestroyWindow(self.handle);
            }
        }
    }
}
