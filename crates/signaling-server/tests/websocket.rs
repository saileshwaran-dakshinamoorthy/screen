use futures_util::{SinkExt, StreamExt};
use remote_common::signaling::{
    Candidate, CandidateKind, ClientMessage, ErrorCode, ServerMessage, MAX_MESSAGE_BYTES,
    MAX_SESSION_ID, MIN_SESSION_ID, PATH,
};
use std::time::Duration;
use tokio::{net::TcpStream, time::timeout};
use tokio_tungstenite::{connect_async, tungstenite::Message, MaybeTlsStream, WebSocketStream};

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

async fn server() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, signaling_server::router())
            .await
            .unwrap()
    });
    format!("ws://{address}{PATH}")
}

async fn connect(url: &str) -> Socket {
    timeout(Duration::from_secs(5), connect_async(url))
        .await
        .unwrap()
        .unwrap()
        .0
}

async fn send(socket: &mut Socket, message: ClientMessage) {
    let text = serde_json::to_string(&message).unwrap();
    timeout(
        Duration::from_secs(5),
        socket.send(Message::Text(text.into())),
    )
    .await
    .unwrap()
    .unwrap();
}

async fn receive(socket: &mut Socket) -> ServerMessage {
    let message = timeout(Duration::from_secs(5), socket.next())
        .await
        .expect("timed out waiting for server")
        .expect("connection closed")
        .unwrap();
    let Message::Text(text) = message else {
        panic!("expected signaling message, received {message:?}");
    };
    serde_json::from_str(text.as_str()).unwrap()
}

async fn register(url: &str) -> (Socket, u32, String) {
    let mut host = connect(url).await;
    send(&mut host, ClientMessage::Register).await;
    let ServerMessage::Registered {
        session_id,
        password,
    } = receive(&mut host).await
    else {
        panic!("expected registration");
    };
    assert!((MIN_SESSION_ID..=MAX_SESSION_ID).contains(&session_id));
    assert_eq!(password.len(), 32);
    (host, session_id, password)
}

async fn join(url: &str, session_id: u32, password: String) -> Socket {
    let mut viewer = connect(url).await;
    send(
        &mut viewer,
        ClientMessage::Join {
            session_id,
            password,
        },
    )
    .await;
    viewer
}

fn candidate(port: u16) -> Candidate {
    Candidate {
        kind: CandidateKind::Host,
        address: ([127, 0, 0, 1], port).into(),
    }
}

#[tokio::test]
async fn consent_enables_bidirectional_relay_and_disconnect_ends_session() {
    let url = server().await;
    let (mut host, id, password) = register(&url).await;
    let mut viewer = join(&url, id, password.clone()).await;
    assert!(matches!(
        receive(&mut host).await,
        ServerMessage::ConnectionRequested
    ));

    let mut second = join(&url, id, password.clone()).await;
    assert!(matches!(
        receive(&mut second).await,
        ServerMessage::Error {
            code: ErrorCode::SessionBusy
        }
    ));
    send(&mut host, ClientMessage::Allow).await;
    assert!(matches!(receive(&mut host).await, ServerMessage::Connected));
    assert!(matches!(
        receive(&mut viewer).await,
        ServerMessage::Connected
    ));

    let host_candidate = candidate(4001);
    let viewer_candidate = candidate(4002);
    send(
        &mut host,
        ClientMessage::Candidate {
            candidate: host_candidate,
        },
    )
    .await;
    send(
        &mut viewer,
        ClientMessage::Candidate {
            candidate: viewer_candidate,
        },
    )
    .await;
    assert!(
        matches!(receive(&mut viewer).await, ServerMessage::Candidate { candidate } if candidate == host_candidate)
    );
    assert!(
        matches!(receive(&mut host).await, ServerMessage::Candidate { candidate } if candidate == viewer_candidate)
    );

    viewer.close(None).await.unwrap();
    assert!(matches!(
        receive(&mut host).await,
        ServerMessage::PeerDisconnected
    ));
    assert!(matches!(
        host.next().await.unwrap().unwrap(),
        Message::Close(_)
    ));
    let mut stale = join(&url, id, password).await;
    assert!(matches!(
        receive(&mut stale).await,
        ServerMessage::Error {
            code: ErrorCode::InvalidCredentials
        }
    ));
}

#[tokio::test]
async fn wrong_password_leaves_registration_available_for_host_to_deny() {
    let url = server().await;
    let (mut host, id, password) = register(&url).await;
    let mut wrong = join(&url, id, "invalid".into()).await;
    assert!(matches!(
        receive(&mut wrong).await,
        ServerMessage::Error {
            code: ErrorCode::InvalidCredentials
        }
    ));

    let mut viewer = join(&url, id, password).await;
    assert!(matches!(
        receive(&mut host).await,
        ServerMessage::ConnectionRequested
    ));
    send(&mut host, ClientMessage::Deny).await;
    for socket in [&mut host, &mut viewer] {
        assert!(matches!(
            receive(socket).await,
            ServerMessage::Error {
                code: ErrorCode::Denied
            }
        ));
    }
}

#[tokio::test]
async fn unauthenticated_and_pending_viewers_cannot_send_candidates() {
    let url = server().await;
    let message = || ClientMessage::Candidate {
        candidate: candidate(4002),
    };
    let mut unauthenticated = connect(&url).await;
    send(&mut unauthenticated, message()).await;
    assert!(matches!(
        receive(&mut unauthenticated).await,
        ServerMessage::Error {
            code: ErrorCode::InvalidMessage
        }
    ));

    let (mut host, id, password) = register(&url).await;
    let mut viewer = join(&url, id, password).await;
    assert!(matches!(
        receive(&mut host).await,
        ServerMessage::ConnectionRequested
    ));
    send(&mut viewer, message()).await;
    assert!(matches!(
        receive(&mut viewer).await,
        ServerMessage::Error {
            code: ErrorCode::InvalidMessage
        }
    ));
    send(&mut host, ClientMessage::Allow).await;
    assert!(matches!(
        host.next().await.unwrap().unwrap(),
        Message::Close(_)
    ));
}

#[tokio::test]
async fn oversized_websocket_frame_is_closed() {
    let url = server().await;
    let mut socket = connect(&url).await;
    socket
        .send(Message::Text("x".repeat(MAX_MESSAGE_BYTES + 1).into()))
        .await
        .unwrap();
    let result = timeout(Duration::from_secs(5), socket.next())
        .await
        .unwrap();
    assert!(matches!(
        result,
        Some(Ok(Message::Close(_))) | Some(Err(_)) | None
    ));
}
