use remote_common::signaling::{Candidate, CandidateKind};
use remote_nat::{Gathered, TurnConfig};
use remote_transport::{handshake, Event, Role, SessionKey};
use std::{net::SocketAddr, sync::Arc, time::Duration};
use tokio::{net::UdpSocket, time};
use turn::{
    auth::StaticAuthHandler,
    relay::relay_static::RelayAddressGeneratorStatic,
    server::{
        config::{ConnConfig, ServerConfig},
        Server,
    },
};
use webrtc_util::vnet::net::Net;

const SECRET: [u8; 32] = [9; 32];
const NOISE: [u8; 32] = [10; 32];

fn loopback() -> SocketAddr {
    ([127, 0, 0, 1], 0).into()
}

fn credentials(server: SocketAddr) -> TurnConfig {
    TurnConfig {
        server,
        username: "loopback-user".into(),
        password: "loopback-password".into(),
        realm: "test.remote-desktop".into(),
    }
}

async fn server() -> (Server, SocketAddr) {
    let socket = UdpSocket::bind(loopback()).await.unwrap();
    let address = socket.local_addr().unwrap();
    let config = credentials(address);
    let server = Server::new(ServerConfig {
        conn_configs: vec![ConnConfig {
            conn: Arc::new(socket),
            relay_addr_generator: Box::new(RelayAddressGeneratorStatic {
                relay_address: address.ip(),
                address: address.ip().to_string(),
                net: Arc::new(Net::new(None)),
            }),
        }],
        realm: config.realm,
        auth_handler: Arc::new(
            StaticAuthHandler::new([(config.username, config.password)].into()).unwrap(),
        ),
        channel_bind_timeout: Duration::from_secs(600),
        alloc_close_notify: None,
    })
    .await
    .unwrap();
    (server, address)
}

#[tokio::test]
async fn stun_use_same_socket_for_discovery_and_direct_punch() {
    let (server, address) = server().await;
    time::timeout(Duration::from_secs(5), async {
        let (a, b) = tokio::join!(
            Gathered::bind(loopback(), Some(address), None),
            Gathered::bind(loopback(), Some(address), None),
        );
        let (a, b) = (a.unwrap(), b.unwrap());
        let (a_list, b_list) = (a.candidates().to_vec(), b.candidates().to_vec());
        for candidates in [&a_list, &b_list] {
            assert_eq!(candidates.len(), 2);
            assert_eq!(candidates[0].address, candidates[1].address);
            assert_eq!(candidates[1].kind, CandidateKind::ServerReflexive);
        }
        let (a, b) = tokio::join!(
            a.establish(&b_list, Role::Initiator, &SECRET),
            b.establish(&a_list, Role::Responder, &SECRET),
        );
        assert_eq!(a.unwrap().kind(), CandidateKind::ServerReflexive);
        assert_eq!(b.unwrap().kind(), CandidateKind::ServerReflexive);
    })
    .await
    .expect("STUN and connectivity checks completed");
    server.close().await.unwrap();
}

#[tokio::test]
async fn failed_direct_pair_falls_back_to_turn_and_carries_noise_video() {
    let (server, address) = server().await;
    time::timeout(Duration::from_secs(10), async {
        let (a, b) = tokio::join!(
            Gathered::bind(loopback(), None, Some(credentials(address))),
            Gathered::bind(loopback(), None, Some(credentials(address))),
        );
        let (a, b) = (a.unwrap(), b.unwrap());
        assert!(a.discovery_errors.is_empty(), "{:?}", a.discovery_errors);
        assert!(b.discovery_errors.is_empty(), "{:?}", b.discovery_errors);

        let sink = UdpSocket::bind(loopback()).await.unwrap();
        let dead_host = Candidate { kind: CandidateKind::Host, address: sink.local_addr().unwrap() };
        let peer_list = |gathered: &Gathered| {
            let relay = *gathered.candidates().iter().find(|candidate| candidate.kind == CandidateKind::Relay).unwrap();
            [dead_host, relay]
        };
        let (a_list, b_list) = (peer_list(&a), peer_list(&b));
        let (a, b) = tokio::join!(
            a.establish(&b_list, Role::Initiator, &SECRET),
            b.establish(&a_list, Role::Responder, &SECRET),
        );
        let (a, b) = (a.unwrap(), b.unwrap());
        assert_eq!(a.kind(), CandidateKind::Relay);
        assert_eq!(b.kind(), CandidateKind::Relay);
        let key = SessionKey::from_bytes(NOISE);
        let (a, b) = tokio::join!(handshake(a, Role::Initiator, &key), handshake(b, Role::Responder, &key));
        let (mut sender, _) = a.unwrap().split();
        let (_, mut receiver) = b.unwrap().split();
        let (sent, received) = tokio::join!(sender.send_frame(b"encoded keyframe", true), receiver.next_event());
        sent.unwrap();
        assert!(matches!(received.unwrap(), Event::Video(frame) if frame.keyframe && frame.data == b"encoded keyframe"));
    }).await.expect("TURN fallback and video completed");
    server.close().await.unwrap();
}
