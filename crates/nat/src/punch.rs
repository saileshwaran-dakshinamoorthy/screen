use super::discovery::Relay;
use hmac::{Hmac, Mac};
use remote_common::signaling::CandidateKind;
use remote_transport::Role;
use sha2::Sha256;
use std::{io, net::SocketAddr, time::Duration};
use tokio::{
    net::UdpSocket,
    time::{self, Instant},
};

const MAGIC: &[u8; 4] = b"RDP1";
const PROBE: u8 = 1;
const ACK: u8 = 2;
const READY: u8 = 3;
const BODY: usize = 23;
const MESSAGE: usize = BODY + 32;
const INTERVAL: Duration = Duration::from_millis(50);
const GRACE: Duration = Duration::from_millis(150);
const RELAY_TIMEOUT: Duration = Duration::from_secs(3);

pub enum Channel<'a> {
    Direct(&'a UdpSocket),
    Relay(&'a Relay),
}

impl Channel<'_> {
    async fn send(&self, buffer: &[u8], address: SocketAddr) -> io::Result<()> {
        match self {
            Self::Direct(socket) => {
                socket.send_to(buffer, address).await?;
                Ok(())
            }
            Self::Relay(conn) => conn.send(buffer, address).await,
        }
    }

    async fn recv(&self, buffer: &mut [u8]) -> io::Result<(usize, SocketAddr)> {
        match self {
            Self::Direct(socket) => socket.recv_from(buffer).await,
            Self::Relay(conn) => conn.recv(buffer).await,
        }
    }
}

pub async fn check(
    channel: Channel<'_>,
    peer: SocketAddr,
    kind: CandidateKind,
    role: Role,
    secret: &[u8; 32],
    direct_timeout: Duration,
) -> io::Result<()> {
    let local_role = u8::from(role == Role::Responder);
    let path = match kind {
        CandidateKind::Host => 1,
        CandidateKind::ServerReflexive => 2,
        CandidateKind::Relay => 3,
    };
    let current: [u8; 16] = rand::random();
    let limit = match channel {
        Channel::Direct(_) => direct_timeout,
        Channel::Relay(_) => RELAY_TIMEOUT,
    };
    let deadline = Instant::now() + limit;
    let mut success = None;
    let mut acknowledged = false;
    let mut ready = false;
    let mut remote_challenge = None;
    let mut buffer = vec![0; 65_536];
    let mut tick = time::interval(INTERVAL);
    tick.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
    loop {
        let finish = success.unwrap_or(deadline);
        if Instant::now() >= finish {
            return if success.is_some() {
                Ok(())
            } else {
                Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("{kind:?} candidate check timed out"),
                ))
            };
        }
        tokio::select! {
            _ = time::sleep_until(finish) => {}
            _ = tick.tick() => {
                let probe = packet(path, local_role, PROBE, current, secret);
                time::timeout_at(finish, channel.send(&probe, peer)).await
                    .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "candidate send timed out"))??;
                if let Some(challenge) = remote_challenge.filter(|_| acknowledged) {
                    let reply = packet(path, local_role, READY, challenge, secret);
                    time::timeout_at(finish, channel.send(&reply, peer)).await
                        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "candidate send timed out"))??;
                }
            }
            incoming = channel.recv(&mut buffer) => {
                let (size, source) = incoming?;
                if source != peer { continue; }
                let Some((kind, nonce)) = verify(&buffer[..size], path, local_role ^ 1, secret) else {
                    continue;
                };
                match kind {
                    PROBE => {
                        remote_challenge = Some(nonce);
                        let reply = packet(path, local_role, ACK, nonce, secret);
                        time::timeout_at(finish, channel.send(&reply, peer)).await
                            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "candidate send timed out"))??;
                    }
                    ACK if nonce == current => acknowledged = true,
                    READY if nonce == current => ready = true,
                    _ => {}
                }
                if acknowledged && ready && remote_challenge.is_some() && success.is_none() {
                    success = Some(Instant::now() + GRACE);
                }
            }
        }
    }
}

fn packet(path: u8, role: u8, kind: u8, challenge: [u8; 16], secret: &[u8; 32]) -> [u8; MESSAGE] {
    let mut packet = [0; MESSAGE];
    packet[..4].copy_from_slice(MAGIC);
    packet[4..7].copy_from_slice(&[path, role, kind]);
    packet[7..BODY].copy_from_slice(&challenge);
    let mut mac = Hmac::<Sha256>::new_from_slice(secret).expect("valid HMAC key");
    mac.update(&packet[..BODY]);
    packet[BODY..].copy_from_slice(&mac.finalize().into_bytes());
    packet
}

fn verify(packet: &[u8], path: u8, role: u8, secret: &[u8; 32]) -> Option<(u8, [u8; 16])> {
    if packet.len() != MESSAGE
        || &packet[..4] != MAGIC
        || packet[4..6] != [path, role]
        || !matches!(packet[6], PROBE | ACK | READY)
    {
        return None;
    }
    let mut mac = Hmac::<Sha256>::new_from_slice(secret).expect("valid HMAC key");
    mac.update(&packet[..BODY]);
    mac.verify_slice(&packet[BODY..]).ok()?;
    Some((packet[6], packet[7..BODY].try_into().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_bind_roles_paths_and_authentication() {
        let secret = [6; 32];
        let challenge = [3; 16];
        let mut challenge_packet = packet(1, 0, ACK, challenge, &secret);
        assert_eq!(
            verify(&challenge_packet, 1, 0, &secret),
            Some((ACK, challenge))
        );
        assert_eq!(verify(&challenge_packet, 2, 0, &secret), None);
        assert_eq!(verify(&challenge_packet, 1, 1, &secret), None);
        challenge_packet[8] ^= 1;
        assert_eq!(verify(&challenge_packet, 1, 0, &secret), None);
    }
}
