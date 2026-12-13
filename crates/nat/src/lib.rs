//! STUN candidate discovery, authenticated UDP checks, and TURN relay fallback.

mod discovery;
mod punch;

use discovery::Relay;
pub use discovery::{discover_stun, TurnConfig};
use remote_common::signaling::{Candidate, CandidateKind};
use remote_transport::{Datagram, Role};
use std::{io, net::SocketAddr};
use tokio::net::UdpSocket;

pub struct Gathered {
    direct: UdpSocket,
    relay: Option<Relay>,
    candidates: Vec<Candidate>,
    pub discovery_errors: Vec<String>,
}

impl Gathered {
    /// Bind an explicit local address to advertise a host candidate. STUN uses
    /// this same socket so its public mapping matches the punching source port.
    pub async fn bind(
        bind: SocketAddr,
        stun_server: Option<SocketAddr>,
        turn: Option<TurnConfig>,
    ) -> io::Result<Self> {
        let direct = UdpSocket::bind(bind).await?;
        let host = Candidate {
            kind: CandidateKind::Host,
            address: direct.local_addr()?,
        };
        let mut candidates = Vec::with_capacity(3);
        if host.is_valid() {
            candidates.push(host);
        }
        let mut discovery_errors = Vec::new();
        if let Some(server) = stun_server {
            match discover_stun(&direct, server).await {
                Ok(address) => candidates.push(Candidate {
                    kind: CandidateKind::ServerReflexive,
                    address,
                }),
                Err(error) => discovery_errors.push(format!("STUN: {error}")),
            }
        }
        let relay = if let Some(config) = turn {
            match Relay::allocate(bind.ip(), config).await {
                Ok(relay) => {
                    candidates.push(Candidate {
                        kind: CandidateKind::Relay,
                        address: relay.address,
                    });
                    Some(relay)
                }
                Err(error) => {
                    discovery_errors.push(format!("TURN: {error}"));
                    None
                }
            }
        } else {
            None
        };
        Ok(Self {
            direct,
            relay,
            candidates,
            discovery_errors,
        })
    }

    /// Exchange these addresses through the authenticated signaling session.
    pub fn candidates(&self) -> &[Candidate] {
        &self.candidates
    }

    /// Refresh the same STUN mapping while awaiting human approval.
    pub async fn keep_alive(&self, server: SocketAddr) -> io::Result<()> {
        let address = discover_stun(&self.direct, server).await?;
        if self.candidates.iter().any(|candidate| {
            candidate.kind == CandidateKind::ServerReflexive && candidate.address != address
        }) {
            return Err(io::Error::other(
                "STUN mapping changed; create a new connection request",
            ));
        }
        Ok(())
    }

    /// Drive both peers after candidate exchange, using opposite roles and a
    /// fresh shared check secret. Attempts compatible reflexive, host, then
    /// relayed pairs. Run Noise on the returned path before processing media.
    pub async fn establish(
        self,
        remote: &[Candidate],
        role: Role,
        check_secret: &[u8; 32],
    ) -> io::Result<Path> {
        self.establish_with_timeout(
            remote,
            role,
            check_secret,
            std::time::Duration::from_millis(700),
        )
        .await
    }

    /// A longer check window tolerates peers discovering approval by polling.
    pub async fn establish_with_timeout(
        self,
        remote: &[Candidate],
        role: Role,
        check_secret: &[u8; 32],
        direct_timeout: std::time::Duration,
    ) -> io::Result<Path> {
        if !(std::time::Duration::from_millis(500)..=std::time::Duration::from_secs(10))
            .contains(&direct_timeout)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "candidate timeout must be 500 ms to 10 seconds",
            ));
        }
        validate_candidates(remote)?;
        let mut last_error = None;
        for kind in [
            CandidateKind::ServerReflexive,
            CandidateKind::Host,
            CandidateKind::Relay,
        ] {
            let local = self
                .candidates
                .iter()
                .find(|candidate| candidate.kind == kind);
            let peer = remote.iter().find(|candidate| candidate.kind == kind);
            let (Some(local), Some(peer)) = (local, peer) else {
                continue;
            };
            if local.address.is_ipv4() != peer.address.is_ipv4() {
                continue;
            }
            let channel = match kind {
                CandidateKind::Relay => {
                    punch::Channel::Relay(self.relay.as_ref().expect("advertised allocation"))
                }
                _ => punch::Channel::Direct(&self.direct),
            };
            match punch::check(
                channel,
                peer.address,
                kind,
                role,
                check_secret,
                direct_timeout,
            )
            .await
            {
                Ok(()) if kind == CandidateKind::Relay => {
                    let relay = self.relay.expect("advertised allocation");
                    return Ok(Path {
                        inner: PathInner::Relay(relay, peer.address),
                        kind,
                    });
                }
                Ok(()) => {
                    self.direct.connect(peer.address).await?;
                    return Ok(Path {
                        inner: PathInner::Direct(self.direct),
                        kind,
                    });
                }
                Err(error) => last_error = Some(error),
            }
        }
        Err(last_error.unwrap_or_else(|| {
            io::Error::new(io::ErrorKind::NotConnected, "no compatible candidate pair")
        }))
    }
}

fn validate_candidates(candidates: &[Candidate]) -> io::Result<()> {
    if candidates.len() > 3
        || candidates.iter().enumerate().any(|(index, candidate)| {
            !candidate.is_valid()
                || candidates[..index]
                    .iter()
                    .any(|earlier| earlier.kind == candidate.kind)
        })
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid candidate set",
        ));
    }
    Ok(())
}

pub struct Path {
    inner: PathInner,
    kind: CandidateKind,
}

enum PathInner {
    Direct(UdpSocket),
    Relay(Relay, SocketAddr),
}

impl Path {
    pub fn kind(&self) -> CandidateKind {
        self.kind
    }
}

impl Datagram for Path {
    async fn send_datagram(&self, packet: &[u8]) -> io::Result<()> {
        match &self.inner {
            PathInner::Direct(socket) => socket.send_datagram(packet).await,
            PathInner::Relay(relay, peer) => relay.send(packet, *peer).await,
        }
    }

    async fn recv_datagram(&self, packet: &mut [u8]) -> io::Result<usize> {
        match &self.inner {
            PathInner::Direct(socket) => socket.recv_datagram(packet).await,
            PathInner::Relay(relay, peer) => loop {
                let (size, source) = relay.recv(packet).await?;
                if source == *peer {
                    return Ok(size);
                }
            },
        }
    }
}

fn io_other(error: impl std::fmt::Display) -> io::Error {
    io::Error::other(error.to_string())
}
