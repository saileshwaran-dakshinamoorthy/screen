use crate::panel::{Action, Panel};
use remote_common::control::ControlMessage;
use remote_input::files::FileTransfers;
use remote_transport::control::ControlConnection;
use std::{error::Error, path::PathBuf};

pub fn files() -> Result<FileTransfers, Box<dyn Error>> {
    let directory = std::env::var_os("LOCALAPPDATA").ok_or("LOCALAPPDATA is unavailable")?;
    Ok(FileTransfers::open(
        PathBuf::from(directory).join("Guide Bot").join("Received"),
    )?)
}

pub fn tick(
    panel: &mut Panel,
    controls: &ControlConnection,
    files: &mut FileTransfers,
) -> Result<(), Box<dyn Error>> {
    while let Some(action) = panel.next_action() {
        match action {
            Action::Send(message) => controls.queue(message)?,
            Action::PickFile => {
                if let Some(path) = panel.pick_file() {
                    match files.offer(&path) {
                        Ok(offer) => {
                            controls.queue(offer)?;
                            panel.log("File offered. Waiting for the other operator to accept.");
                        }
                        Err(error) => panel.log(&format!("File offer failed: {error}")),
                    }
                }
            }
        }
    }
    if let Some(message) = panel.read_clipboard() {
        controls.queue(message)?;
    }
    let (done, total) = files.progress();
    panel.progress(done, total);
    Ok(())
}

pub fn receive(
    panel: &mut Panel,
    controls: &ControlConnection,
    files: &mut FileTransfers,
    message: ControlMessage,
) -> Result<(), Box<dyn Error>> {
    match message {
        ControlMessage::Chat(text) => panel.log(&format!("Peer: {text}")),
        ControlMessage::Clipboard { revision, text } => {
            panel.apply_clipboard(revision, &text)?;
        }
        message => {
            let accept = if let ControlMessage::FileOffer { name, size, .. } = &message {
                panel.approve_file(name, *size)
            } else {
                false
            };
            if let ControlMessage::FileRejected { reason, .. } = &message {
                panel.log(&format!("File declined: {reason}"));
            }
            let acknowledgement = matches!(
                message,
                ControlMessage::FileComplete {
                    acknowledgement: true,
                    ..
                }
            );
            if let Some(reply) = files.receive(message, accept)? {
                if matches!(
                    reply,
                    ControlMessage::FileComplete {
                        acknowledgement: true,
                        ..
                    }
                ) {
                    panel.log("Received file completed and verified.");
                }
                controls.queue(reply)?;
            }
            if acknowledgement {
                panel.log("Peer acknowledged the completed file transfer.");
            }
        }
    }
    Ok(())
}
