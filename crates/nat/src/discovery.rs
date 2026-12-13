use super::io_other;
use async_trait::async_trait;
use remote_common::signaling::{Candidate, CandidateKind};
use std::{
    io,
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::Duration,
};
use stun::{
    message::{is_message, Getter, Message, BINDING_REQUEST, BINDING_SUCCESS},
    xoraddr::XorMappedAddress,
};
use tokio::{
    net::UdpSocket,
    time::{self, Instant},
};
use turn::client::{Client, ClientConfig};
use webrtc_util::Conn;

const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(3);

/// Discover a reflexive address without connecting or replacing the UDP socket.
/// Only call before starting to receive other protocol traffic on this socket.
pub async fn discover_stun(socket: &UdpSocket, server: SocketAddr) -> io::Result<SocketAddr> {
    let mut request = Message::new();
    request
        .build(&[Box::new(BINDING_REQUEST)])
        .map_err(io_other)?;
    request.new_transaction_id().map_err(io_other)?;
    let deadline = Instant::now() + DISCOVERY_TIMEOUT;
    let mut packet = vec![0; 65_536];
    for delay in [250, 500, 1000, 1250] {
        socket.send_to(&request.raw, server).await?;
        let retry = (Instant::now() + Duration::from_millis(delay)).min(deadline);
        while Instant::now() < retry {
            let Ok(result) = time::timeout_at(retry, socket.recv_from(&mut packet)).await else {
                break;
            };
            let (size, source) = result?;
            if source != server || !(20..=1200).contains(&size) || !is_message(&packet[..size]) {
                continue;
            }
            let mut reply = Message::new();
            reply.raw = packet[..size].to_vec();
            if reply.decode().is_err()
                || reply.length as usize + 20 != size
                || reply.typ != BINDING_SUCCESS
                || reply.transaction_id != request.transaction_id
            {
                continue;
            }
            let mut address = XorMappedAddress::default();
            if address.get_from(&reply).is_ok() {
                let address = SocketAddr::new(address.ip, address.port);
                if (Candidate {
                    kind: CandidateKind::ServerReflexive,
                    address,
                })
                .is_valid()
                {
                    return Ok(address);
                }
            }
        }
    }
    Err(io::Error::new(
        io::ErrorKind::TimedOut,
        "no matching STUN Binding success",
    ))
}

pub struct TurnConfig {
    pub server: SocketAddr,
    pub username: String,
    pub password: String,
    pub realm: String,
}

pub struct Relay {
    client: Client,
    conn: Arc<dyn Conn + Send + Sync>,
    pub address: SocketAddr,
}

impl Relay {
    pub async fn allocate(bind: IpAddr, config: TurnConfig) -> io::Result<Self> {
        if bind.is_ipv4() != config.server.is_ipv4() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "TURN server address family differs from local socket",
            ));
        }
        let socket = UdpSocket::bind(SocketAddr::new(bind, 0)).await?;
        socket.connect(config.server).await?;
        let client = Client::new(ClientConfig {
            stun_serv_addr: config.server.to_string(),
            turn_serv_addr: config.server.to_string(),
            username: config.username,
            password: config.password,
            realm: config.realm,
            software: "remote-desktop/1".to_owned(),
            rto_in_ms: 250,
            conn: Arc::new(ServerSocket {
                socket,
                server: config.server,
            }),
            vnet: None,
        })
        .await
        .map_err(io_other)?;
        client.listen().await.map_err(io_other)?;
        let conn = match time::timeout(DISCOVERY_TIMEOUT, client.allocate()).await {
            Ok(Ok(conn)) => Arc::new(conn),
            result => {
                let _ = client.close().await;
                return match result {
                    Ok(Err(error)) => Err(io_other(error)),
                    _ => Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "TURN allocation timed out",
                    )),
                };
            }
        };
        let address = conn.local_addr().map_err(io_other)?;
        Ok(Self {
            client,
            conn,
            address,
        })
    }

    pub async fn send(&self, packet: &[u8], peer: SocketAddr) -> io::Result<()> {
        // The TURN client reports bytes written including its UDP wrapper.
        if self.conn.send_to(packet, peer).await.map_err(io_other)? < packet.len() {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "partial TURN datagram",
            ));
        }
        Ok(())
    }

    pub async fn recv(&self, packet: &mut [u8]) -> io::Result<(usize, SocketAddr)> {
        self.conn.recv_from(packet).await.map_err(io_other)
    }
}

// Connected UDP filters unrelated traffic before it reaches the TURN parser.
// Route the TURN client's send_to calls through the connected socket.
struct ServerSocket {
    socket: UdpSocket,
    server: SocketAddr,
}

impl ServerSocket {
    fn check_address(&self, address: SocketAddr) -> webrtc_util::Result<()> {
        if address != self.server {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "unexpected TURN server address",
            )
            .into());
        }
        Ok(())
    }
}

#[async_trait]
impl Conn for ServerSocket {
    async fn connect(&self, address: SocketAddr) -> webrtc_util::Result<()> {
        self.check_address(address)
    }

    async fn recv(&self, packet: &mut [u8]) -> webrtc_util::Result<usize> {
        Ok(self.socket.recv(packet).await?)
    }

    async fn recv_from(&self, packet: &mut [u8]) -> webrtc_util::Result<(usize, SocketAddr)> {
        Ok((self.recv(packet).await?, self.server))
    }

    async fn send(&self, packet: &[u8]) -> webrtc_util::Result<usize> {
        Ok(self.socket.send(packet).await?)
    }

    async fn send_to(&self, packet: &[u8], address: SocketAddr) -> webrtc_util::Result<usize> {
        self.check_address(address)?;
        self.send(packet).await
    }

    fn local_addr(&self) -> webrtc_util::Result<SocketAddr> {
        Ok(self.socket.local_addr()?)
    }

    fn remote_addr(&self) -> Option<SocketAddr> {
        Some(self.server)
    }

    async fn close(&self) -> webrtc_util::Result<()> {
        Ok(())
    }

    fn as_any(&self) -> &(dyn std::any::Any + Send + Sync) {
        self
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        let client = self.client.clone();
        let conn = self.conn.clone();
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                let _ = time::timeout(DISCOVERY_TIMEOUT, conn.close()).await;
                let _ = client.close().await;
            });
        }
    }
}
