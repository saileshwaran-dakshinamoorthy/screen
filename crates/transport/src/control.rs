//! Bounded control queues over reliable encrypted UDP or a legacy TCP path.
use crate::{Role, SessionKey};
use remote_common::control::ControlMessage;
use snow::{Builder, StatelessTransportState};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use std::{io, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{
        tcp::{OwnedReadHalf, OwnedWriteHalf},
        TcpStream,
    },
    time::timeout,
};

const MAX_RECORD: usize = 65_535;
const IO_TIMEOUT: Duration = Duration::from_secs(10);

/// A cancelled or failed read/write poisons the channel. Reconnect before
/// sending further records, since the stream may contain a partial record.
pub struct ControlChannel {
    writer: ControlWriter,
    reader: ControlReader,
}

pub struct ControlWriter {
    stream: OwnedWriteHalf,
    noise: Arc<StatelessTransportState>,
    nonce: u64,
    usable: bool,
    wire: Vec<u8>,
}

pub struct ControlReader {
    stream: OwnedReadHalf,
    noise: Arc<StatelessTransportState>,
    nonce: u64,
    usable: bool,
    wire: Vec<u8>,
    plain: Vec<u8>,
}

impl ControlChannel {
    pub async fn connect(mut stream: TcpStream, role: Role, key: &SessionKey) -> io::Result<Self> {
        stream.set_nodelay(true)?;
        let builder = Builder::new(
            "Noise_NNpsk0_25519_ChaChaPoly_SHA256"
                .parse()
                .map_err(io::Error::other)?,
        )
        .prologue(b"guide-bot/control/v2")
        .map_err(io::Error::other)?
        .psk(0, &key.0)
        .map_err(io::Error::other)?;
        let mut handshake = match role {
            Role::Initiator => builder.build_initiator(),
            Role::Responder => builder.build_responder(),
        }
        .map_err(io::Error::other)?;
        timeout(IO_TIMEOUT, async {
            let mut packet = [0; 48];
            let mut plain = [0; 48];
            for _ in 0..2 {
                if handshake.is_my_turn() {
                    let length = handshake
                        .write_message(&[], &mut packet)
                        .map_err(io::Error::other)?;
                    stream.write_all(&packet[..length]).await?;
                } else {
                    stream.read_exact(&mut packet).await?;
                    handshake
                        .read_message(&packet, &mut plain)
                        .map_err(io::Error::other)?;
                }
            }
            Ok::<_, io::Error>(())
        })
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "control handshake timed out"))??;
        let noise = Arc::new(
            handshake
                .into_stateless_transport_mode()
                .map_err(io::Error::other)?,
        );
        let (read, write) = stream.into_split();
        Ok(Self {
            writer: ControlWriter {
                stream: write,
                noise: noise.clone(),
                nonce: 0,
                usable: true,
                wire: vec![0; MAX_RECORD],
            },
            reader: ControlReader {
                stream: read,
                noise,
                nonce: 0,
                usable: true,
                wire: vec![0; MAX_RECORD],
                plain: vec![0; MAX_RECORD],
            },
        })
    }

    pub fn split(self) -> (ControlWriter, ControlReader) {
        (self.writer, self.reader)
    }

    pub async fn send(&mut self, message: &ControlMessage) -> io::Result<()> {
        self.writer.send(message).await
    }
    pub async fn receive(&mut self) -> io::Result<ControlMessage> {
        self.reader.receive().await
    }
}

impl ControlWriter {
    pub async fn send(&mut self, message: &ControlMessage) -> io::Result<()> {
        if !self.usable {
            return Err(io::Error::other("control channel requires reconnect"));
        }
        if !message.validate() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid control message",
            ));
        }
        let plaintext = postcard::to_allocvec(message).map_err(io::Error::other)?;
        if plaintext.len() > MAX_RECORD - 16 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "control record exceeds limit",
            ));
        }
        self.usable = false;
        let size = self
            .noise
            .write_message(self.nonce, &plaintext, &mut self.wire)
            .map_err(io::Error::other)?;
        self.nonce = self
            .nonce
            .checked_add(1)
            .ok_or_else(|| io::Error::other("control nonce exhausted"))?;
        timeout(IO_TIMEOUT, async {
            self.stream.write_u16(size as u16).await?;
            self.stream.write_all(&self.wire[..size]).await
        })
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "control send timed out"))??;
        self.usable = true;
        Ok(())
    }
}

impl ControlReader {
    pub async fn receive(&mut self) -> io::Result<ControlMessage> {
        if !self.usable {
            return Err(io::Error::other("control channel requires reconnect"));
        }
        self.usable = false;
        let size = usize::from(self.stream.read_u16().await?);
        let length = timeout(IO_TIMEOUT, async {
            if size < 16 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid control record length",
                ));
            }
            self.stream.read_exact(&mut self.wire[..size]).await?;
            Ok::<_, io::Error>(size)
        })
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "control receive timed out"))??;
        let size = self
            .noise
            .read_message(self.nonce, &self.wire[..length], &mut self.plain)
            .map_err(io::Error::other)?;
        self.nonce = self
            .nonce
            .checked_add(1)
            .ok_or_else(|| io::Error::other("control nonce exhausted"))?;
        let message: ControlMessage =
            postcard::from_bytes(&self.plain[..size]).map_err(io::Error::other)?;
        if !message.validate() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid control message",
            ));
        }
        self.usable = true;
        Ok(message)
    }
}

pub struct ControlConnection {
    outgoing: tokio::sync::mpsc::Sender<Queued>,
    pub incoming: mpsc::Receiver<ControlMessage>,
    alive: Arc<AtomicBool>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

enum Queued {
    Message(ControlMessage),
    Finish(tokio::sync::oneshot::Sender<()>),
}

#[derive(Clone)]
pub struct ControlInbox {
    send: mpsc::SyncSender<ControlMessage>,
    alive: Arc<AtomicBool>,
}
impl ControlInbox {
    pub fn deliver(&self, message: ControlMessage) -> bool {
        if matches!(message, ControlMessage::Heartbeat { .. }) {
            return true;
        }
        if self.send.try_send(message).is_err() {
            self.closed();
            return false;
        }
        true
    }
    pub fn closed(&self) {
        self.alive.store(false, Ordering::Relaxed);
    }
}

impl ControlConnection {
    pub fn start_datagram<D: crate::Datagram + 'static>(
        sender: crate::ReliableSender<D>,
        runtime: &tokio::runtime::Handle,
    ) -> (Self, ControlInbox) {
        let (outgoing, mut send_queue) = tokio::sync::mpsc::channel(128);
        let (send, incoming) = mpsc::sync_channel(256);
        let alive = Arc::new(AtomicBool::new(true));
        let writer_alive = alive.clone();
        let task = runtime.spawn(async move {
            let mut pending = tokio::task::JoinSet::new();
            let mut heartbeat = tokio::time::interval(Duration::from_secs(1));
            heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            heartbeat.tick().await;
            let mut beat = 0;
            loop {
                let message = tokio::select! {
                    completed = pending.join_next(), if !pending.is_empty() => {
                        if !matches!(completed, Some(Ok(Ok(())))) { break; }
                        continue;
                    }
                    message = send_queue.recv(), if pending.len() < 16 => {
                        let Some(message) = message else { break; };
                        message
                    }
                    _ = heartbeat.tick(), if pending.len() < 16 => {
                        beat += 1;
                        Queued::Message(ControlMessage::Heartbeat { sequence: beat })
                    }
                };
                let message = match message {
                    Queued::Message(message) => message,
                    Queued::Finish(completed) => {
                        let mut succeeded = true;
                        while let Some(result) = pending.join_next().await {
                            succeeded &= matches!(result, Ok(Ok(())));
                        }
                        if succeeded && sender.send(&ControlMessage::SessionEnd).await.is_ok() {
                            let _ = completed.send(());
                        }
                        break;
                    }
                };
                let prepared = match sender.prepare(&message) {
                    Ok(prepared) => prepared,
                    Err(_) => break,
                };
                pending.spawn(prepared.send());
            }
            pending.abort_all();
            writer_alive.store(false, Ordering::Relaxed);
        });
        let inbox = ControlInbox {
            send,
            alive: alive.clone(),
        };
        (
            Self {
                outgoing,
                incoming,
                alive,
                tasks: vec![task],
            },
            inbox,
        )
    }

    pub fn start(channel: ControlChannel, runtime: &tokio::runtime::Handle) -> Self {
        let (mut writer, mut reader) = channel.split();
        let (outgoing, mut send_queue) = tokio::sync::mpsc::channel(128);
        let (receive_queue, incoming) = mpsc::sync_channel(256);
        let alive = Arc::new(AtomicBool::new(true));
        let writer_alive = alive.clone();
        let reader_alive = alive.clone();
        let tasks = vec![
            runtime.spawn(async move {
                while let Some(queued) = send_queue.recv().await {
                    match queued {
                        Queued::Message(message) => {
                            if writer.send(&message).await.is_err() {
                                break;
                            }
                        }
                        Queued::Finish(completed) => {
                            if writer.send(&ControlMessage::SessionEnd).await.is_ok() {
                                let _ = completed.send(());
                            }
                            break;
                        }
                    }
                }
                writer_alive.store(false, Ordering::Relaxed);
            }),
            runtime.spawn(async move {
                while let Ok(message) = reader.receive().await {
                    if receive_queue.try_send(message).is_err() {
                        break;
                    }
                }
                reader_alive.store(false, Ordering::Relaxed);
            }),
        ];
        Self {
            outgoing,
            incoming,
            alive,
            tasks,
        }
    }

    pub fn active(&self) -> bool {
        self.alive.load(Ordering::Relaxed)
    }

    pub fn queue(&self, message: ControlMessage) -> io::Result<()> {
        self.outgoing
            .try_send(Queued::Message(message))
            .map_err(|_| {
                self.alive.store(false, Ordering::Relaxed);
                io::Error::other("control queue full or disconnected")
            })
    }

    /// Drain prior records and acknowledge SessionEnd before stopping the pump.
    /// Call while the network receiver is still running. Failure is bounded so
    /// local revocation never waits indefinitely for a disconnected peer.
    pub async fn finish(&self) -> io::Result<()> {
        let (completed, received) = tokio::sync::oneshot::channel();
        timeout(Duration::from_millis(750), async {
            self.outgoing
                .send(Queued::Finish(completed))
                .await
                .map_err(|_| io::Error::other("control channel closed"))?;
            received
                .await
                .map_err(|_| io::Error::other("session end was not acknowledged"))
        })
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "session end deadline elapsed"))?
    }
}
impl Drop for ControlConnection {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Relaxed);
        for task in &self.tasks {
            task.abort();
        }
    }
}
