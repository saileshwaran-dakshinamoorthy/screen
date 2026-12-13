use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        State,
    },
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Router,
};
use remote_common::{
    session::Consent,
    signaling::{
        Candidate, ClientMessage, ErrorCode, ServerMessage, MAX_MESSAGE_BYTES, MAX_SESSION_ID,
        MIN_SESSION_ID, PATH,
    },
};
use std::{
    collections::{hash_map::Entry, HashMap},
    sync::{Arc, Mutex},
    time::Duration,
};
use subtle::ConstantTimeEq;
use tokio::{
    sync::{mpsc, oneshot, Semaphore},
    time::timeout,
};

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const REGISTRATION_TIMEOUT: Duration = Duration::from_secs(300);
const CONSENT_TIMEOUT: Duration = Duration::from_secs(60);
const EXCHANGE_TIMEOUT: Duration = Duration::from_secs(120);
const SEND_TIMEOUT: Duration = Duration::from_secs(5);
const CANDIDATE_LIMIT: usize = 64;
const MAX_CONNECTIONS: usize = 128;

#[cfg(test)]
mod expiry_tests {
    use super::*;

    #[tokio::test]
    async fn expired_password_cannot_join_even_before_registration_task_cleanup() {
        let registry = Registry {
            sessions: Mutex::new(HashMap::new()),
            connections: Arc::new(Semaphore::new(1)),
        };
        let (id, password, _receiver) = register(&registry).unwrap();
        registry
            .sessions
            .lock()
            .unwrap()
            .get_mut(&id)
            .unwrap()
            .expires = tokio::time::Instant::now();
        assert!(matches!(
            join(&registry, id, &password),
            Err(Failure::Rejected(ErrorCode::InvalidCredentials))
        ));
    }
}

struct Registry {
    sessions: Mutex<HashMap<u32, Registration>>,
    connections: Arc<Semaphore>,
}

struct Registration {
    password: String,
    expires: tokio::time::Instant,
    join: Option<oneshot::Sender<IncomingViewer>>,
}

struct IncomingViewer {
    decision: oneshot::Sender<bool>,
    link: Link,
}

struct Link {
    send: mpsc::Sender<Candidate>,
    receive: mpsc::Receiver<Candidate>,
}

impl Link {
    fn pair() -> (Self, Self) {
        let (host_send, viewer_receive) = mpsc::channel(CANDIDATE_LIMIT);
        let (viewer_send, host_receive) = mpsc::channel(CANDIDATE_LIMIT);
        (
            Self {
                send: host_send,
                receive: host_receive,
            },
            Self {
                send: viewer_send,
                receive: viewer_receive,
            },
        )
    }
}

#[derive(Debug)]
enum Failure {
    Disconnected,
    Rejected(ErrorCode),
}

impl From<ErrorCode> for Failure {
    fn from(code: ErrorCode) -> Self {
        Self::Rejected(code)
    }
}

pub fn router() -> Router {
    Router::new()
        .route(PATH, get(upgrade))
        .with_state(Arc::new(Registry {
            sessions: Mutex::new(HashMap::new()),
            connections: Arc::new(Semaphore::new(MAX_CONNECTIONS)),
        }))
}

async fn upgrade(
    State(registry): State<Arc<Registry>>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    if headers.contains_key(axum::http::header::ORIGIN) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Ok(permit) = registry.connections.clone().try_acquire_owned() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    ws.max_frame_size(MAX_MESSAGE_BYTES)
        .max_message_size(MAX_MESSAGE_BYTES)
        .on_upgrade(move |mut socket| async move {
            let _permit = permit;
            let result = handle(&mut socket, &registry).await;
            if let Err(Failure::Rejected(code)) = result {
                let _ = send(&mut socket, ServerMessage::Error { code }).await;
            }
            let _ = timeout(SEND_TIMEOUT, socket.send(Message::Close(None))).await;
        })
}

async fn handle(socket: &mut WebSocket, registry: &Registry) -> Result<(), Failure> {
    match timeout(HANDSHAKE_TIMEOUT, read(socket))
        .await
        .map_err(|_| ErrorCode::Timeout)??
    {
        ClientMessage::Register => {
            let (session_id, password, join) = register(registry)?;
            let result = host(socket, session_id, password, join).await;
            registry.sessions.lock().unwrap().remove(&session_id);
            result
        }
        ClientMessage::Join {
            session_id,
            password,
        } => {
            let (decision, link) = join(registry, session_id, &password)?;
            viewer(socket, decision, link).await
        }
        _ => Err(ErrorCode::InvalidMessage.into()),
    }
}

fn register(
    registry: &Registry,
) -> Result<(u32, String, oneshot::Receiver<IncomingViewer>), Failure> {
    let mut sessions = registry.sessions.lock().unwrap();
    for _ in 0..16 {
        let id = rand::random_range(MIN_SESSION_ID..=MAX_SESSION_ID);
        if let Entry::Vacant(entry) = sessions.entry(id) {
            let password = format!("{:032x}", rand::random::<u128>());
            let (join, receiver) = oneshot::channel();
            entry.insert(Registration {
                password: password.clone(),
                expires: tokio::time::Instant::now() + REGISTRATION_TIMEOUT,
                join: Some(join),
            });
            return Ok((id, password, receiver));
        }
    }
    Err(ErrorCode::ServerBusy.into())
}

fn join(
    registry: &Registry,
    id: u32,
    password: &str,
) -> Result<(oneshot::Receiver<bool>, Link), Failure> {
    let mut sessions = registry.sessions.lock().unwrap();
    let registration = sessions.get_mut(&id).ok_or(ErrorCode::InvalidCredentials)?;
    if tokio::time::Instant::now() >= registration.expires {
        return Err(ErrorCode::InvalidCredentials.into());
    }
    if !bool::from(registration.password.as_bytes().ct_eq(password.as_bytes())) {
        return Err(ErrorCode::InvalidCredentials.into());
    }
    let join = registration.join.take().ok_or(ErrorCode::SessionBusy)?;
    let (decision, receiver) = oneshot::channel();
    let (host, viewer) = Link::pair();
    join.send(IncomingViewer {
        decision,
        link: host,
    })
    .map_err(|_| Failure::Rejected(ErrorCode::InvalidCredentials))?;
    Ok((receiver, viewer))
}

async fn host(
    socket: &mut WebSocket,
    session_id: u32,
    password: String,
    join: oneshot::Receiver<IncomingViewer>,
) -> Result<(), Failure> {
    send(
        socket,
        ServerMessage::Registered {
            session_id,
            password,
        },
    )
    .await?;
    let IncomingViewer { decision, link } = tokio::select! {
        result = timeout(REGISTRATION_TIMEOUT, join) => {
            result.map_err(|_| ErrorCode::Timeout)?.map_err(|_| Failure::Disconnected)?
        }
        result = read(socket) => return unexpected(result),
    };

    send(socket, ServerMessage::ConnectionRequested).await?;
    let mut consent = Consent::pending();
    let allowed = match timeout(CONSENT_TIMEOUT, read(socket))
        .await
        .map_err(|_| ErrorCode::Timeout)??
    {
        ClientMessage::Allow => consent.allow(),
        ClientMessage::Deny => false,
        _ => return Err(ErrorCode::InvalidMessage.into()),
    };
    decision.send(allowed).map_err(|_| Failure::Disconnected)?;
    if !consent.control_allowed() {
        return Err(ErrorCode::Denied.into());
    }
    exchange(socket, link).await
}

async fn viewer(
    socket: &mut WebSocket,
    decision: oneshot::Receiver<bool>,
    link: Link,
) -> Result<(), Failure> {
    let allowed = tokio::select! {
        result = decision => result.map_err(|_| Failure::Disconnected)?,
        result = read(socket) => return unexpected(result),
    };
    if !allowed {
        return Err(ErrorCode::Denied.into());
    }
    exchange(socket, link).await
}

fn unexpected(result: Result<ClientMessage, Failure>) -> Result<(), Failure> {
    result?;
    Err(ErrorCode::InvalidMessage.into())
}

async fn exchange(socket: &mut WebSocket, link: Link) -> Result<(), Failure> {
    send(socket, ServerMessage::Connected).await?;
    timeout(EXCHANGE_TIMEOUT, relay(socket, link))
        .await
        .map_err(|_| ErrorCode::Timeout)?
}

async fn relay(socket: &mut WebSocket, mut link: Link) -> Result<(), Failure> {
    let mut remaining = CANDIDATE_LIMIT;
    loop {
        tokio::select! {
            result = read(socket) => {
                let ClientMessage::Candidate { candidate } = result? else {
                    return Err(ErrorCode::InvalidMessage.into());
                };
                if !candidate.is_valid() {
                    return Err(ErrorCode::InvalidMessage.into());
                }
                if remaining == 0 {
                    return Err(ErrorCode::CandidateLimit.into());
                }
                remaining -= 1;
                if link.send.try_send(candidate).is_err() {
                    return send(socket, ServerMessage::PeerDisconnected).await;
                }
            }
            candidate = link.receive.recv() => match candidate {
                Some(candidate) => send(socket, ServerMessage::Candidate { candidate }).await?,
                None => return send(socket, ServerMessage::PeerDisconnected).await,
            },
        }
    }
}

async fn read(socket: &mut WebSocket) -> Result<ClientMessage, Failure> {
    loop {
        match socket.recv().await {
            Some(Ok(Message::Text(text))) => {
                return serde_json::from_str(text.as_str())
                    .map_err(|_| ErrorCode::InvalidMessage.into());
            }
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
            Some(Ok(Message::Binary(_))) => return Err(ErrorCode::InvalidMessage.into()),
            _ => return Err(Failure::Disconnected),
        }
    }
}

async fn send(socket: &mut WebSocket, message: ServerMessage) -> Result<(), Failure> {
    let text = serde_json::to_string(&message).expect("signaling messages serialize to JSON");
    timeout(SEND_TIMEOUT, socket.send(Message::Text(text.into())))
        .await
        .map_err(|_| Failure::Disconnected)?
        .map_err(|_| Failure::Disconnected)
}
