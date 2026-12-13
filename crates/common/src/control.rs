use serde::{Deserialize, Serialize};

pub const MAX_TEXT_BYTES: usize = 16 * 1024;
pub const FILE_CHUNK_BYTES: usize = 8 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Permission {
    ViewOnly,
    Control,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Button {
    Left,
    Right,
    Middle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum InputEvent {
    Move {
        x: u16,
        y: u16,
    },
    Button {
        button: Button,
        down: bool,
    },
    Wheel {
        delta: i16,
    },
    Key {
        scan_code: u16,
        extended: bool,
        down: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum ControlMessage {
    Heartbeat {
        sequence: u64,
    },
    SessionReady {
        permission: Permission,
        audio: bool,
        expires_unix_ms: u64,
    },
    SessionEnd,
    ReleaseAll,
    Input(InputEvent),
    Chat(String),
    Clipboard {
        revision: u64,
        text: String,
    },
    FileOffer {
        id: u64,
        name: String,
        size: u64,
        sha256: [u8; 32],
    },
    FileResume {
        id: u64,
        offset: u64,
    },
    FileChunk {
        id: u64,
        offset: u64,
        data: Vec<u8>,
    },
    FileComplete {
        id: u64,
        acknowledgement: bool,
    },
    FileRejected {
        id: u64,
        reason: String,
    },
}

impl ControlMessage {
    pub fn validate(&self) -> bool {
        match self {
            Self::Input(InputEvent::Key { scan_code, .. }) => (1..=127).contains(scan_code),
            Self::Input(_) => true,
            Self::Chat(text) | Self::Clipboard { text, .. } => {
                text.len() <= MAX_TEXT_BYTES && !text.contains('\0')
            }
            Self::FileOffer { name, .. } => {
                !name.is_empty()
                    && name.len() <= 240
                    && name != "."
                    && name != ".."
                    && !name.ends_with(['.', ' '])
                    && !name
                        .chars()
                        .any(|c| c.is_control() || "<>:\"/\\|?*".contains(c))
                    && !is_device_name(name)
            }
            Self::FileChunk { offset, data, .. } => {
                !data.is_empty()
                    && data.len() <= FILE_CHUNK_BYTES
                    && offset.checked_add(data.len() as u64).is_some()
            }
            Self::FileRejected { reason, .. } => reason.len() <= 1024,
            _ => true,
        }
    }
}

fn is_device_name(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ["COM", "LPT"].iter().any(|prefix| {
            stem.strip_prefix(prefix).is_some_and(|suffix| {
                matches!(
                    suffix,
                    "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                )
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_path_traversal_and_windows_device_names() {
        for name in ["../secret", "C:\\file", "NUL.txt", "COM1", "hello.", "a:b"] {
            assert!(!ControlMessage::FileOffer {
                id: 1,
                name: name.into(),
                size: 0,
                sha256: [0; 32]
            }
            .validate());
        }
    }
}
