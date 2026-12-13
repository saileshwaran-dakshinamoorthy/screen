use super::InputGate;
use remote_common::control::{Button, InputEvent};
use std::time::Instant;
use windows::Win32::UI::Input::KeyboardAndMouse::*;

pub fn map_output(event: InputEvent, rect: windows::Win32::Foundation::RECT) -> Option<InputEvent> {
    use windows::Win32::UI::WindowsAndMessaging::*;
    let InputEvent::Move { x, y } = event else {
        return Some(event);
    };
    // SAFETY: These read-only metrics use no pointer parameters.
    let (left, top, width, height) = unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    };
    if width < 2 || height < 2 || rect.right <= rect.left || rect.bottom <= rect.top {
        return None;
    }
    let px = i64::from(rect.left)
        + i64::from(x) * (i64::from(rect.right) - i64::from(rect.left) - 1) / 65535;
    let py = i64::from(rect.top)
        + i64::from(y) * (i64::from(rect.bottom) - i64::from(rect.top) - 1) / 65535;
    let x = (px - i64::from(left)) * 65535 / i64::from(width - 1);
    let y = (py - i64::from(top)) * 65535 / i64::from(height - 1);
    if !(0..=65535).contains(&x) || !(0..=65535).contains(&y) {
        return None;
    }
    Some(InputEvent::Move {
        x: x as u16,
        y: y as u16,
    })
}

/// Coordinates refer to the entire host virtual desktop. The caller must map
/// the streamed monitor rectangle into that desktop before constructing Move.
pub fn inject(gate: &mut InputGate, event: InputEvent) -> std::io::Result<()> {
    if !gate.authorize(event, Instant::now()) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "input permission or rate limit rejected event",
        ));
    }
    send_native(event)
}

fn send_native(event: InputEvent) -> std::io::Result<()> {
    let input = match event {
        InputEvent::Key {
            scan_code,
            extended,
            down,
        } => {
            let mut flags = KEYEVENTF_SCANCODE;
            if extended {
                flags |= KEYEVENTF_EXTENDEDKEY;
            }
            if !down {
                flags |= KEYEVENTF_KEYUP;
            }
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wScan: scan_code,
                        dwFlags: flags,
                        ..Default::default()
                    },
                },
            }
        }
        event => {
            let mut mouse = MOUSEINPUT::default();
            match event {
                InputEvent::Move { x, y } => {
                    mouse.dx = i32::from(x);
                    mouse.dy = i32::from(y);
                    mouse.dwFlags =
                        MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK;
                }
                InputEvent::Wheel { delta } => {
                    mouse.dwFlags = MOUSEEVENTF_WHEEL;
                    mouse.mouseData = i32::from(delta) as u32;
                }
                InputEvent::Button { button, down } => {
                    mouse.dwFlags = match (button, down) {
                        (Button::Left, true) => MOUSEEVENTF_LEFTDOWN,
                        (Button::Left, false) => MOUSEEVENTF_LEFTUP,
                        (Button::Right, true) => MOUSEEVENTF_RIGHTDOWN,
                        (Button::Right, false) => MOUSEEVENTF_RIGHTUP,
                        (Button::Middle, true) => MOUSEEVENTF_MIDDLEDOWN,
                        (Button::Middle, false) => MOUSEEVENTF_MIDDLEUP,
                    };
                }
                InputEvent::Key { .. } => unreachable!(),
            }
            INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 { mi: mouse },
            }
        }
    };
    // SAFETY: The INPUT discriminant matches the initialized union field, and
    // the slice and element size describe exactly one live INPUT value.
    let sent = unsafe { SendInput(&[input], std::mem::size_of::<INPUT>() as i32) };
    if sent != 1 {
        return Err(std::io::Error::other(
            "SendInput rejected the event (including possible UIPI restrictions)",
        ));
    }
    Ok(())
}

/// Tracks exactly the keys and buttons injected by this session so teardown
/// cannot leave them held on the host.
pub struct HostInput {
    gate: InputGate,
    held: Vec<InputEvent>,
}
impl HostInput {
    pub fn approved(permission: remote_common::control::Permission) -> Self {
        let mut gate = InputGate::new(Instant::now());
        gate.approve(permission);
        Self {
            gate,
            held: Vec::new(),
        }
    }
    pub fn apply(&mut self, event: InputEvent) -> std::io::Result<()> {
        let pressed = match event {
            InputEvent::Key {
                scan_code,
                extended,
                ..
            } => Some(InputEvent::Key {
                scan_code,
                extended,
                down: true,
            }),
            InputEvent::Button { button, .. } => Some(InputEvent::Button { button, down: true }),
            _ => None,
        };
        let release = matches!(
            event,
            InputEvent::Key { down: false, .. } | InputEvent::Button { down: false, .. }
        );
        if release && pressed.is_some_and(|pressed| self.held.contains(&pressed)) {
            send_native(event)?;
        } else {
            inject(&mut self.gate, event)?;
        }
        if let Some(pressed) = pressed {
            if release {
                self.held.retain(|&held| held != pressed);
            } else if !self.held.contains(&pressed) {
                self.held.push(pressed);
            }
        }
        Ok(())
    }
    pub fn release_all(&mut self) {
        for pressed in self.held.drain(..) {
            let release = match pressed {
                InputEvent::Key {
                    scan_code,
                    extended,
                    ..
                } => InputEvent::Key {
                    scan_code,
                    extended,
                    down: false,
                },
                InputEvent::Button { button, .. } => InputEvent::Button {
                    button,
                    down: false,
                },
                _ => continue,
            };
            let _ = send_native(release);
        }
    }
}
impl Drop for HostInput {
    fn drop(&mut self) {
        self.gate.revoke();
        self.release_all();
    }
}
