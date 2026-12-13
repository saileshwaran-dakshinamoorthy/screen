use super::{Session, INITIAL_BITRATE, MAX_DATAGRAM, UDP_RECEIVE};
use snow::{Builder, StatelessTransportState};
use std::{
    future::Future,
    io,
    sync::{
        atomic::{AtomicU32, AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tokio::time::{self, Instant};

const INIT: u8 = 1;
const REPLY: u8 = 2;
const SEALED: u8 = 3;
const PROOF: u8 = 4;
const HELLO: usize = 49;
const HEADER: usize = 9;
const TAG: usize = 16;
pub const OVERHEAD: usize = HEADER + TAG;
const WINDOW: usize = 1024;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(3);
const RETRY: Duration = Duration::from_millis(80);
const SEND_TIMEOUT: Duration = Duration::from_millis(250);

/// A peer-filtered datagram path. Receive must be cancellation safe.
pub trait Datagram: Send + Sync {
    fn send_datagram(&self, packet: &[u8]) -> impl Future<Output = io::Result<()>> + Send;
    fn recv_datagram(&self, packet: &mut [u8]) -> impl Future<Output = io::Result<usize>> + Send;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Initiator,
    Responder,
}

/// Use a fresh uniformly random secret per approved pairing. Provision this
/// through an authenticated, confidential channel.
pub struct SessionKey(pub(crate) [u8; 32]);

impl SessionKey {
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }
}

pub async fn handshake<D: Datagram>(io: D, role: Role, key: &SessionKey) -> io::Result<Session<D>> {
    let params: snow::params::NoiseParams = "Noise_NNpsk0_25519_ChaChaPoly_SHA256"
        .parse()
        .map_err(io::Error::other)?;
    let builder = || {
        Builder::new(params.clone())
            .prologue(b"guide-bot/udp/v2")
            .and_then(|builder| builder.psk(0, &key.0))
            .map_err(io::Error::other)
    };
    let deadline = Instant::now() + HANDSHAKE_TIMEOUT;
    let mut wire = vec![0; UDP_RECEIVE];
    let mut hello = [0; HELLO];
    let mut response = [0; HELLO];
    let mut empty = [0; HELLO];
    let state = match role {
        Role::Initiator => {
            let mut state = builder()?.build_initiator().map_err(io::Error::other)?;
            hello[0] = INIT;
            write_hello(&mut state, &mut hello)?;
            'retry: loop {
                time::timeout_at(deadline, io.send_datagram(&hello))
                    .await
                    .map_err(|_| timeout())??;
                let retry_at = (Instant::now() + RETRY).min(deadline);
                while let Ok(result) = time::timeout_at(retry_at, io.recv_datagram(&mut wire)).await
                {
                    let size = result?;
                    if size == HELLO && wire[0] == REPLY {
                        // Snow rolls back the handshake transcript on failed authentication.
                        if state.read_message(&wire[1..HELLO], &mut empty) == Ok(0) {
                            break 'retry state;
                        }
                    }
                    if Instant::now() >= retry_at {
                        break;
                    }
                }
                if Instant::now() >= deadline {
                    return Err(timeout());
                }
            }
        }
        Role::Responder => loop {
            let size = time::timeout_at(deadline, io.recv_datagram(&mut wire))
                .await
                .map_err(|_| timeout())??;
            if size == HELLO && wire[0] == INIT {
                let mut state = builder()?.build_responder().map_err(io::Error::other)?;
                if state.read_message(&wire[1..HELLO], &mut empty) == Ok(0) {
                    response[0] = REPLY;
                    write_hello(&mut state, &mut response)?;
                    break state;
                }
            }
            if Instant::now() >= deadline {
                return Err(timeout());
            }
        },
    };
    let crypto = state
        .into_stateless_transport_mode()
        .map_err(io::Error::other)?;
    let link = Link {
        io,
        crypto,
        nonce: AtomicU64::new(0),
        replay: Mutex::new(Replay::new()),
        bitrate: AtomicU32::new(INITIAL_BITRATE),
        reliable: crate::reliable::TxState::new(),
    };
    let first = match role {
        Role::Initiator => {
            // Redundant proofs avoid an additional handshake round trip. A
            // valid early media datagram can also prove the initiator's key.
            for _ in 0..3 {
                time::timeout_at(deadline, link.seal_and_send(PROOF, &[0]))
                    .await
                    .map_err(|_| timeout())??;
            }
            None
        }
        Role::Responder => link.await_proof(&response, &mut wire, deadline).await?,
    };
    Ok(Session {
        link: Arc::new(link),
        first,
    })
}

fn write_hello(state: &mut snow::HandshakeState, packet: &mut [u8; HELLO]) -> io::Result<()> {
    if state
        .write_message(&[], &mut packet[1..])
        .map_err(io::Error::other)?
        != HELLO - 1
    {
        return Err(io::Error::other("unexpected Noise handshake size"));
    }
    Ok(())
}

fn timeout() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, "Noise handshake timed out")
}

pub struct Link<D> {
    pub io: D,
    crypto: StatelessTransportState,
    nonce: AtomicU64,
    replay: Mutex<Replay>,
    pub bitrate: AtomicU32,
    pub reliable: crate::reliable::TxState,
}

impl<D: Datagram> Link<D> {
    pub async fn send(&self, data: &[u8]) -> io::Result<()> {
        self.seal_and_send(SEALED, data).await
    }

    async fn seal_and_send(&self, kind: u8, data: &[u8]) -> io::Result<()> {
        let nonce = self
            .nonce
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .map_err(|_| io::Error::other("Noise session nonce exhausted"))?;
        let mut wire = [0; MAX_DATAGRAM];
        wire[0] = kind;
        wire[1..HEADER].copy_from_slice(&nonce.to_be_bytes());
        let (header, body) = wire.split_at_mut(HEADER);
        let len = self
            .crypto
            .write_message_with_additional_data(nonce, header, data, body)
            .map_err(io::Error::other)?;
        time::timeout(SEND_TIMEOUT, self.io.send_datagram(&wire[..HEADER + len]))
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "datagram send timed out"))?
    }

    async fn await_proof(
        &self,
        reply: &[u8],
        wire: &mut [u8],
        deadline: Instant,
    ) -> io::Result<Option<Vec<u8>>> {
        let mut plain = [0; MAX_DATAGRAM];
        while Instant::now() < deadline {
            time::timeout_at(deadline, self.io.send_datagram(reply))
                .await
                .map_err(|_| timeout())??;
            let retry_at = (Instant::now() + RETRY).min(deadline);
            while Instant::now() < retry_at {
                let Ok(result) = time::timeout_at(retry_at, self.io.recv_datagram(wire)).await
                else {
                    break;
                };
                let size = result?;
                if !(OVERHEAD + 1..=MAX_DATAGRAM).contains(&size) {
                    continue;
                }
                let packet = &wire[..size];
                match packet[0] {
                    PROOF
                        if size == OVERHEAD + 1
                            && self.decrypt(packet, &mut plain) == Some(1)
                            && plain[0] == 0 =>
                    {
                        return Ok(None)
                    }
                    SEALED if self.decrypt(packet, &mut plain).is_some() => {
                        return Ok(Some(packet.to_vec()))
                    }
                    _ => {}
                }
            }
        }
        Err(timeout())
    }

    pub fn open(&self, wire: &[u8], plain: &mut [u8]) -> Option<usize> {
        if wire.len() <= OVERHEAD || wire[0] != SEALED {
            return None;
        }
        let nonce = nonce(wire);
        let mut replay = self.replay.lock().unwrap();
        if !replay.can_accept(nonce) {
            return None;
        }
        let len = self.decrypt(wire, plain)?;
        replay.record(nonce);
        Some(len)
    }

    fn decrypt(&self, wire: &[u8], plain: &mut [u8]) -> Option<usize> {
        self.crypto
            .read_message_with_additional_data(nonce(wire), &wire[..HEADER], &wire[HEADER..], plain)
            .ok()
    }
}

fn nonce(wire: &[u8]) -> u64 {
    u64::from_be_bytes(wire[1..HEADER].try_into().expect("validated header"))
}

struct Replay {
    highest: u64,
    slots: [u64; WINDOW],
}

impl Replay {
    fn new() -> Self {
        Self {
            highest: 0,
            slots: [u64::MAX; WINDOW],
        }
    }

    fn can_accept(&self, nonce: u64) -> bool {
        nonce != u64::MAX
            && self.highest.saturating_sub(nonce) < WINDOW as u64
            && self.slots[nonce as usize % WINDOW] != nonce
    }

    fn record(&mut self, nonce: u64) {
        self.highest = self.highest.max(nonce);
        self.slots[nonce as usize % WINDOW] = nonce;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replay_window_accepts_reordering_but_rejects_duplicates_and_old_packets() {
        let mut replay = Replay::new();
        assert!(replay.can_accept(0));
        replay.record(1);
        assert!(replay.can_accept(0));
        replay.record(0);
        assert!(!replay.can_accept(0));
        assert!(!replay.can_accept(1));
        replay.record(WINDOW as u64);
        assert!(!replay.can_accept(0));
        assert!(replay.can_accept(2));
    }
}
