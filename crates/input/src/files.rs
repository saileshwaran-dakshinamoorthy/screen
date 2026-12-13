//! Resume verified transfers in a caller-selected private receive directory.
use remote_common::control::{ControlMessage, FILE_CHUNK_BYTES};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

pub struct ReceiveFile {
    file: File,
    partial: PathBuf,
    destination: PathBuf,
    size: u64,
    offset: u64,
    digest: [u8; 32],
}

impl ReceiveFile {
    /// The directory must be owned by the local user and selected locally.
    /// A digest-derived partial name keeps reconnects tied to the offered content.
    pub fn open(directory: &Path, offer: &ControlMessage, max_bytes: u64) -> io::Result<Self> {
        let ControlMessage::FileOffer {
            name, size, sha256, ..
        } = offer
        else {
            return Err(invalid("expected file offer"));
        };
        if !offer.validate() || *size > max_bytes {
            return Err(invalid("invalid file name or transfer size"));
        }
        let directory = directory.canonicalize()?;
        if !directory.is_dir() {
            return Err(invalid("receive directory is not a directory"));
        }
        let destination = directory.join(name);
        if destination.exists() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "destination exists",
            ));
        }
        let hash = sha256
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        let partial = directory.join(format!(".{hash}.remote-part"));
        if fs::symlink_metadata(&partial).is_ok_and(|meta| meta.file_type().is_symlink()) {
            return Err(invalid("partial file is a symbolic link"));
        }
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&partial)?;
        file.try_lock().map_err(|error| {
            io::Error::other(format!("partial file is already in use: {error}"))
        })?;
        let offset = file.metadata()?.len();
        if offset > *size {
            return Err(invalid("partial file exceeds offered size"));
        }
        Ok(Self {
            file,
            partial,
            destination,
            size: *size,
            offset,
            digest: *sha256,
        })
    }

    pub fn progress(&self) -> (u64, u64) {
        (self.offset, self.size)
    }

    /// Acknowledgement offsets are returned only after the chunk is persisted.
    /// Retransmitted chunks must exactly match bytes already written.
    pub fn write_chunk(&mut self, offset: u64, data: &[u8]) -> io::Result<u64> {
        let end = offset
            .checked_add(data.len() as u64)
            .ok_or_else(|| invalid("chunk offset overflow"))?;
        if data.is_empty()
            || data.len() > FILE_CHUNK_BYTES
            || end > self.size
            || offset > self.offset
        {
            return Err(invalid("invalid or out-of-order file chunk"));
        }
        if offset < self.offset {
            if end > self.offset {
                return Err(invalid("overlapping file chunk"));
            }
            let mut previous = vec![0; data.len()];
            self.file.seek(SeekFrom::Start(offset))?;
            self.file.read_exact(&mut previous)?;
            if previous != data {
                return Err(invalid("retransmission differs from persisted bytes"));
            }
            return Ok(self.offset);
        }
        self.file.seek(SeekFrom::Start(offset))?;
        if let Err(error) = self
            .file
            .write_all(data)
            .and_then(|()| self.file.sync_data())
        {
            // Preserve the acknowledged prefix after a partial write.
            self.file.set_len(self.offset)?;
            return Err(error);
        }
        self.offset = end;
        Ok(self.offset)
    }

    pub fn finish(mut self) -> io::Result<PathBuf> {
        if self.offset != self.size {
            return Err(invalid("file is incomplete"));
        }
        self.file.seek(SeekFrom::Start(0))?;
        let mut digest = Sha256::new();
        let mut block = [0; FILE_CHUNK_BYTES];
        loop {
            let size = self.file.read(&mut block)?;
            if size == 0 {
                break;
            }
            digest.update(&block[..size]);
        }
        if <[u8; 32]>::from(digest.finalize()) != self.digest {
            self.file.set_len(0)?;
            self.file.sync_data()?;
            return Err(invalid("file digest mismatch"));
        }
        self.file.sync_all()?;
        drop(self.file);
        // Hard-link publication fails if the destination already exists.
        fs::hard_link(&self.partial, &self.destination)?;
        fs::remove_file(&self.partial)?;
        Ok(self.destination)
    }
}

struct SendFile {
    file: File,
    size: u64,
    acknowledged: u64,
    sent: u64,
    completing: bool,
}

/// Application-level offsets survive reconnects because ReceiveFile's persisted
/// prefix is keyed by the content digest. Re-offer the same selected file to resume.
pub struct FileTransfers {
    root: PathBuf,
    next_id: u64,
    sending: std::collections::HashMap<u64, SendFile>,
    receiving: std::collections::HashMap<u64, ReceiveFile>,
}

impl FileTransfers {
    pub fn open(root: PathBuf) -> io::Result<Self> {
        fs::create_dir_all(&root)?;
        Ok(Self {
            root: root.canonicalize()?,
            next_id: 1,
            sending: Default::default(),
            receiving: Default::default(),
        })
    }

    pub fn offer(&mut self, path: &Path) -> io::Result<ControlMessage> {
        if self.sending.len() >= 2 {
            return Err(invalid("two transfers are already active"));
        }
        let mut file = File::open(path)?;
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.len() > 1024 * 1024 * 1024 {
            return Err(invalid("file must be regular and at most 1 GiB"));
        }
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| invalid("file name must be valid Unicode"))?
            .to_owned();
        let mut digest = Sha256::new();
        let mut buffer = [0; FILE_CHUNK_BYTES];
        loop {
            let count = file.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            digest.update(&buffer[..count]);
        }
        file.seek(SeekFrom::Start(0))?;
        let id = self.next_id;
        self.next_id = id
            .checked_add(1)
            .ok_or_else(|| invalid("transfer identifiers exhausted"))?;
        let offer = ControlMessage::FileOffer {
            id,
            name,
            size: metadata.len(),
            sha256: digest.finalize().into(),
        };
        if !offer.validate() {
            return Err(invalid("file name is not supported"));
        }
        self.sending.insert(
            id,
            SendFile {
                file,
                size: metadata.len(),
                acknowledged: 0,
                sent: 0,
                completing: false,
            },
        );
        Ok(offer)
    }

    /// The caller obtains local user approval before passing accept_offer=true.
    pub fn receive(
        &mut self,
        message: ControlMessage,
        accept_offer: bool,
    ) -> io::Result<Option<ControlMessage>> {
        match message {
            offer @ ControlMessage::FileOffer { .. } => {
                let ControlMessage::FileOffer { id, .. } = &offer else {
                    unreachable!()
                };
                let id = *id;
                if !accept_offer || self.receiving.len() >= 2 || self.receiving.contains_key(&id) {
                    return Ok(Some(ControlMessage::FileRejected {
                        id,
                        reason: "File transfer was declined or the receiver is busy".into(),
                    }));
                }
                match ReceiveFile::open(&self.root, &offer, 1024 * 1024 * 1024) {
                    Ok(file) => {
                        let offset = file.progress().0;
                        self.receiving.insert(id, file);
                        Ok(Some(ControlMessage::FileResume { id, offset }))
                    }
                    Err(error) => Ok(Some(ControlMessage::FileRejected {
                        id,
                        reason: error.to_string().chars().take(500).collect(),
                    })),
                }
            }
            ControlMessage::FileResume { id, offset } => {
                let Some(file) = self.sending.get_mut(&id) else {
                    return Ok(None);
                };
                if offset > file.size || (file.sent != 0 && offset != file.sent) {
                    return Err(invalid("invalid receiver resume offset"));
                }
                file.acknowledged = offset;
                file.sent = offset;
                if offset == file.size {
                    file.completing = true;
                    return Ok(Some(ControlMessage::FileComplete {
                        id,
                        acknowledgement: false,
                    }));
                }
                file.file.seek(SeekFrom::Start(offset))?;
                let count = (file.size - offset).min(FILE_CHUNK_BYTES as u64) as usize;
                let mut data = vec![0; count];
                file.file.read_exact(&mut data)?;
                file.sent += count as u64;
                Ok(Some(ControlMessage::FileChunk { id, offset, data }))
            }
            ControlMessage::FileChunk { id, offset, data } => {
                let Some(file) = self.receiving.get_mut(&id) else {
                    return Err(invalid("file chunk has no accepted offer"));
                };
                let offset = file.write_chunk(offset, &data)?;
                Ok(Some(ControlMessage::FileResume { id, offset }))
            }
            ControlMessage::FileComplete {
                id,
                acknowledgement: false,
            } => {
                if let Some(file) = self.receiving.remove(&id) {
                    file.finish()?;
                    Ok(Some(ControlMessage::FileComplete {
                        id,
                        acknowledgement: true,
                    }))
                } else {
                    Ok(None)
                }
            }
            ControlMessage::FileComplete {
                id,
                acknowledgement: true,
            } => {
                if self.sending.get(&id).is_some_and(|file| file.completing) {
                    self.sending.remove(&id);
                }
                Ok(None)
            }
            ControlMessage::FileRejected { id, .. } => {
                self.sending.remove(&id);
                Ok(None)
            }
            _ => Ok(None),
        }
    }

    pub fn progress(&self) -> (u64, u64) {
        self.sending
            .values()
            .map(|file| (file.acknowledged, file.size))
            .chain(self.receiving.values().map(ReceiveFile::progress))
            .fold((0, 0), |(done, total), (part, size)| {
                (done + part, total + size)
            })
    }
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transfer_protocol_resumes_after_reconnect() {
        let root = std::env::temp_dir().join(format!(
            "guide-protocol-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let source_root = root.join("source");
        let receive_root = root.join("received");
        fs::create_dir_all(&source_root).unwrap();
        let path = source_root.join("example.bin");
        let contents = vec![77; FILE_CHUNK_BYTES * 3 + 17];
        fs::write(&path, &contents).unwrap();
        {
            let mut sender = FileTransfers::open(source_root.clone()).unwrap();
            let mut receiver = FileTransfers::open(receive_root.clone()).unwrap();
            let offer = sender.offer(&path).unwrap();
            let resume = receiver.receive(offer, true).unwrap().unwrap();
            let chunk = sender.receive(resume, false).unwrap().unwrap();
            let acknowledgement = receiver.receive(chunk, false).unwrap().unwrap();
            assert!(
                matches!(acknowledgement, ControlMessage::FileResume { offset, .. } if offset == FILE_CHUNK_BYTES as u64)
            );
        }
        let mut sender = FileTransfers::open(source_root.clone()).unwrap();
        let mut receiver = FileTransfers::open(receive_root.clone()).unwrap();
        let resume = receiver
            .receive(sender.offer(&path).unwrap(), true)
            .unwrap()
            .unwrap();
        assert!(
            matches!(resume, ControlMessage::FileResume { offset, .. } if offset == FILE_CHUNK_BYTES as u64)
        );
        let mut message = resume;
        let mut to_sender = true;
        loop {
            let reply = if to_sender {
                sender.receive(message, false)
            } else {
                receiver.receive(message, false)
            }
            .unwrap();
            let Some(reply) = reply else {
                break;
            };
            message = reply;
            to_sender = !to_sender;
        }
        assert_eq!(sender.progress(), (0, 0));
        assert_eq!(receiver.progress(), (0, 0));
        assert_eq!(
            fs::read(receive_root.join("example.bin")).unwrap(),
            contents
        );
        drop(sender);
        drop(receiver);
        fs::remove_file(path).unwrap();
        fs::remove_file(receive_root.join("example.bin")).unwrap();
        fs::remove_dir(source_root).unwrap();
        fs::remove_dir(receive_root).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn interrupted_transfer_resumes_checks_retries_and_publishes_verified_content() {
        let directory = std::env::temp_dir().join(format!(
            "remote-transfer-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&directory).unwrap();
        let data = b"resumable transfer";
        let offer = ControlMessage::FileOffer {
            id: 1,
            name: "result.bin".into(),
            size: data.len() as u64,
            sha256: Sha256::digest(data).into(),
        };
        {
            let mut transfer = ReceiveFile::open(&directory, &offer, 100).unwrap();
            assert_eq!(transfer.write_chunk(0, &data[..5]).unwrap(), 5);
        }
        let mut transfer = ReceiveFile::open(&directory, &offer, 100).unwrap();
        assert_eq!(transfer.progress(), (5, data.len() as u64));
        assert_eq!(transfer.write_chunk(0, &data[..5]).unwrap(), 5);
        assert!(transfer.write_chunk(0, b"WRONG").is_err());
        assert!(transfer.write_chunk(6, &data[6..]).is_err());
        transfer.write_chunk(5, &data[5..]).unwrap();
        let path = transfer.finish().unwrap();
        assert_eq!(fs::read(&path).unwrap(), data);
        assert!(ReceiveFile::open(&directory, &offer, 100).is_err());
        fs::remove_file(path).unwrap();
        fs::remove_dir(directory).unwrap();
    }
}
