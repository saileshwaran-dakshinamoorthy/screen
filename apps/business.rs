//! Business-authorized pairing, candidate traversal and lease revocation.
use crate::{
    business_http::{self as http, Client},
    business_ui,
};
use remote_common::{control::Permission, signaling::Candidate};
use remote_nat::{Gathered, Path, TurnConfig};
use remote_transport::{handshake, Datagram, Role, Session, SessionKey};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    fs, io,
    net::{IpAddr, SocketAddr},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use tokio::{net::UdpSocket, runtime::Runtime};

pub enum MediaPath {
    Direct(UdpSocket),
    Traversed(Path),
}
pub fn enabled(args: &[String]) -> bool {
    args.iter()
        .any(|arg| arg == "--business" || arg == "--open")
}
impl Datagram for MediaPath {
    async fn send_datagram(&self, packet: &[u8]) -> io::Result<()> {
        match self {
            Self::Direct(socket) => socket.send_datagram(packet).await,
            Self::Traversed(path) => path.send_datagram(packet).await,
        }
    }
    async fn recv_datagram(&self, packet: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Direct(socket) => socket.recv_datagram(packet).await,
            Self::Traversed(path) => path.recv_datagram(packet).await,
        }
    }
}
pub struct Connection {
    pub session: Session<MediaPath>,
    pub permission: Permission,
    pub guard: LeaseGuard,
    pub remaining: Duration,
}
pub struct LeaseGuard {
    alive: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
    deadline: Instant,
    started: Instant,
    verified_ms: Arc<AtomicU64>,
}
impl LeaseGuard {
    pub fn active(&self) -> bool {
        self.alive.load(Ordering::Relaxed)
            && Instant::now() < self.deadline
            && (self.started.elapsed().as_millis() as u64)
                .saturating_sub(self.verified_ms.load(Ordering::Relaxed))
                <= 5000
    }
    fn start(client: Client, id: String, permission: Permission, remaining: Duration) -> Self {
        let alive = Arc::new(AtomicBool::new(true));
        let stop = Arc::new(AtomicBool::new(false));
        let worker_alive = alive.clone();
        let worker_stop = stop.clone();
        let deadline = Instant::now() + remaining;
        let started = Instant::now();
        let verified_ms = Arc::new(AtomicU64::new(0));
        let worker_verified = verified_ms.clone();
        let worker = thread::spawn(move || {
            while !worker_stop.load(Ordering::Relaxed) && Instant::now() < deadline {
                let result = client.request("GET", &format!("/api/desktop/sessions/{id}"), None);
                let valid = result
                    .ok()
                    .and_then(|value| serde_json::from_value::<State>(value).ok())
                    .is_some_and(|state| {
                        state.status == "approved"
                            && state.permission == Some(permission)
                            && state.remaining_ms > 0
                    });
                if !valid {
                    break;
                }
                worker_verified.store(started.elapsed().as_millis() as u64, Ordering::Relaxed);
                for _ in 0..20 {
                    if worker_stop.load(Ordering::Relaxed) {
                        break;
                    }
                    thread::sleep(Duration::from_millis(100));
                }
            }
            worker_alive.store(false, Ordering::Relaxed);
            // Client drop revokes the reservation and signs this app out.
        });
        Self {
            alive,
            stop,
            worker: Some(worker),
            deadline,
            started,
            verified_ms,
        }
    }
}
impl Drop for LeaseGuard {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct State {
    status: String,
    #[serde(default)]
    remaining_ms: u64,
    #[serde(default)]
    permission: Option<Permission>,
    #[serde(default)]
    session_key: Option<String>,
    #[serde(default)]
    candidates: Vec<Candidate>,
}

fn argument(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|arg| arg == name)
        .and_then(|index| args.get(index + 1))
        .filter(|value| !value.starts_with("--"))
        .cloned()
}
fn device_id() -> http::Result<String> {
    let root = PathBuf::from(
        std::env::var_os("LOCALAPPDATA")
            .ok_or_else(|| http::invalid("LOCALAPPDATA is unavailable"))?,
    )
    .join("Guide Bot");
    fs::create_dir_all(&root)?;
    let path = root.join("device-id");
    if !path.exists() {
        let value = format!("{:?}", windows::core::GUID::new()?);
        use std::io::Write;
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut file) => {
                file.write_all(value.as_bytes())?;
                file.sync_data()?;
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
    }
    if fs::metadata(&path)?.len() > 128 {
        return Err(http::invalid("invalid persisted device identifier"));
    }
    let value = fs::read_to_string(path)?;
    let value = value.trim().trim_matches(['{', '}']).to_owned();
    if value.len() != 36
        || !value.bytes().enumerate().all(|(index, byte)| {
            if [8, 13, 18, 23].contains(&index) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
    {
        return Err(http::invalid("invalid persisted device identifier"));
    }
    Ok(value)
}

pub fn connect(
    runtime: &Runtime,
    role: Role,
    approve: impl FnOnce(&str, Duration) -> Option<Permission>,
) -> http::Result<Connection> {
    let args: Vec<_> = std::env::args().collect();
    let activation = if args.iter().any(|arg| arg == "--open") {
        if args.len() != 3 || args[1] != "--open" {
            return Err(http::invalid(
                "activation URLs cannot be combined with other arguments",
            ));
        }
        let link = remote_common::deep_link::parse(&args[2]).map_err(http::invalid)?;
        let expected = if role == Role::Responder {
            remote_common::deep_link::Side::Host
        } else {
            remote_common::deep_link::Side::Viewer
        };
        if link.side != expected {
            return Err(http::invalid(
                "activation URL targets the other Guide Bot application",
            ));
        }
        Some(link)
    } else {
        None
    };
    let origin = activation
        .as_ref()
        .map(|link| link.origin.clone())
        .or_else(|| argument(&args, "--business"))
        .ok_or_else(|| http::invalid("--business requires the portal HTTPS origin"))?;
    let target_id = activation
        .as_ref()
        .and_then(|link| link.viewer_id.clone())
        .or_else(|| argument(&args, "--viewer-id"))
        .unwrap_or_default();
    let host = role == Role::Responder;
    let testing = args.iter().any(|arg| arg == "--test-credentials");
    if testing && (!cfg!(feature = "development-pairing") || activation.is_some()) {
        return Err(http::invalid(
            "test credentials require a development build and cannot be used with activation URLs",
        ));
    }
    let credentials = if testing {
        if let (Ok(email), Ok(password)) = (
            std::env::var("GUIDE_BOT_EMAIL"),
            std::env::var("GUIDE_BOT_PASSWORD"),
        ) {
            business_ui::Credentials {
                email,
                password,
                viewer_id: target_id.clone(),
            }
        } else {
            return Err(http::invalid("test credentials were not provided"));
        }
    } else {
        business_ui::login(&origin, host, &target_id)?
            .ok_or_else(|| http::invalid("sign-in canceled"))?
    };
    let mut client = Client::open(&origin)?;
    let account = client.login(&credentials.email, &credentials.password)?;
    let target = credentials.viewer_id.trim().to_uppercase();
    drop(credentials);
    if !host && account["role"] != "viewer" {
        return Err(http::invalid("sign in with a Viewer account"));
    }
    let viewer_id = if host {
        target
    } else {
        account["viewerId"]
            .as_str()
            .ok_or_else(|| http::invalid("account has no Viewer ID"))?
            .to_owned()
    };
    let waiting = business_ui::Waiting::open(
        "Guide Bot — Business connection",
        &format!("Viewer ID: {viewer_id}\nDiscovering network candidates. Close to cancel."),
    )?;
    let local: IpAddr = if let Some(value) = argument(&args, "--local") {
        value.parse()?
    } else {
        let route = std::net::UdpSocket::bind("0.0.0.0:0")?;
        route.connect((client.host.as_str(), client.port))?;
        route.local_addr()?.ip()
    };
    if local.is_unspecified() || local.is_multicast() {
        return Err(http::invalid("--local must name a local unicast address"));
    }
    let ice = client.request("GET", "/api/desktop/ice", None)?;
    let stun: Option<SocketAddr> = std::env::var("GUIDE_BOT_STUN_SERVER")
        .ok()
        .or_else(|| ice["stunServer"].as_str().map(str::to_owned))
        .map(|value| value.parse())
        .transpose()?;
    let turn = match std::env::var("GUIDE_BOT_TURN_SERVER") {
        Ok(server) => Some(TurnConfig {
            server: server.parse()?,
            username: std::env::var("GUIDE_BOT_TURN_USERNAME")?,
            password: std::env::var("GUIDE_BOT_TURN_PASSWORD")?,
            realm: std::env::var("GUIDE_BOT_TURN_REALM").unwrap_or_default(),
        }),
        Err(_) => {
            if let Some(server) = ice["turn"]["server"].as_str() {
                Some(TurnConfig {
                    server: server.parse()?,
                    username: ice["turn"]["username"]
                        .as_str()
                        .ok_or_else(|| http::invalid("TURN username missing"))?
                        .to_owned(),
                    password: ice["turn"]["password"]
                        .as_str()
                        .ok_or_else(|| http::invalid("TURN password missing"))?
                        .to_owned(),
                    realm: ice["turn"]["realm"].as_str().unwrap_or_default().to_owned(),
                })
            } else {
                None
            }
        }
    };
    let gathered = runtime.block_on(Gathered::bind(SocketAddr::new(local, 0), stun, turn))?;
    if !gathered.discovery_errors.is_empty() {
        tracing::warn!(
            failed = gathered.discovery_errors.len(),
            "Some candidate discovery methods failed"
        );
    }
    let mut body = json!({"deviceId":device_id()?,"deviceName": std::env::var("COMPUTERNAME").unwrap_or_else(|_| "Windows PC".into()),"candidates":gathered.candidates()});
    if host {
        body["viewerId"] = json!(viewer_id);
    }
    let reservation = client.request(
        "POST",
        if host {
            "/api/desktop/prepare"
        } else {
            "/api/desktop/wait"
        },
        Some(&body),
    )?;
    let id = reservation["id"]
        .as_str()
        .filter(|value| value.len() == 24 && value.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .ok_or_else(|| http::invalid("invalid server session identifier"))?
        .to_owned();
    client.lease = Some(id.clone());
    let host_permission = if host {
        let permission = approve(
            &format!("business Viewer {viewer_id}"),
            Duration::from_millis(reservation["remainingMs"].as_u64().unwrap_or(0)),
        )
        .ok_or_else(|| http::invalid("connection denied locally"))?;
        client.request("POST", &format!("/api/desktop/sessions/{id}/approve"), Some(&json!({"permission": if permission == Permission::Control { "control" } else { "view_only" }})))?;
        Some(permission)
    } else {
        None
    };
    waiting.text(&format!(
        "Your Viewer ID: {viewer_id}\nWaiting for the host's approval. Close to cancel."
    ));
    let deadline = Instant::now() + Duration::from_secs(185);
    let mut next_poll = Instant::now();
    let mut next_keepalive = Instant::now() + Duration::from_secs(10);
    let approved = loop {
        if !waiting.active() || Instant::now() >= deadline {
            return Err(http::invalid("approval wait canceled or expired"));
        }
        if Instant::now() >= next_keepalive {
            if let Some(stun) = stun {
                runtime.block_on(gathered.keep_alive(stun))?;
            }
            next_keepalive = Instant::now() + Duration::from_secs(10);
        }
        if Instant::now() >= next_poll {
            let state: State = serde_json::from_value(client.request(
                "GET",
                &format!("/api/desktop/sessions/{id}"),
                None,
            )?)?;
            if state.status == "approved" {
                break state;
            }
            next_poll = Instant::now() + Duration::from_secs(2);
        }
        thread::sleep(Duration::from_millis(20));
    };
    let permission = approved
        .permission
        .ok_or_else(|| http::invalid("approved session has no permission"))?;
    if host_permission.is_some_and(|local| local != permission) {
        return Err(http::invalid(
            "server permission differs from local consent",
        ));
    }
    let key = approved
        .session_key
        .ok_or_else(|| http::invalid("approved session has no media key"))?;
    if key.len() != 64 || !key.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(http::invalid("invalid media key"));
    }
    let mut bytes = [0; 32];
    for (index, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&key[index * 2..index * 2 + 2], 16)?;
    }
    let remaining = Duration::from_millis(approved.remaining_ms.min(30 * 60_000));
    if remaining.is_zero() {
        return Err(http::invalid("session expired"));
    }
    let guard = LeaseGuard::start(client, id, permission, remaining);
    waiting.text("Approved. Establishing an authenticated direct or TURN connection…");
    let check_secret: [u8; 32] = Sha256::new()
        .chain_update(b"guide-bot/candidate-check/v1")
        .chain_update(bytes)
        .finalize()
        .into();
    let path = runtime.block_on(gathered.establish_with_timeout(
        &approved.candidates,
        role,
        &check_secret,
        Duration::from_secs(5),
    ))?;
    if !guard.active() {
        return Err(http::invalid("session was revoked during connection setup"));
    }
    tracing::info!(candidate = ?path.kind(), "Established business media path");
    let session = runtime.block_on(handshake(
        MediaPath::Traversed(path),
        role,
        &SessionKey::from_bytes(bytes),
    ))?;
    Ok(Connection {
        session,
        permission,
        guard,
        remaining,
    })
}
