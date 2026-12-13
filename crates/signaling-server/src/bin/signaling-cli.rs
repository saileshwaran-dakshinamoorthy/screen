use futures_util::{SinkExt, StreamExt};
use remote_common::signaling::{
    Candidate, CandidateKind, ClientMessage, ServerMessage, DEFAULT_ADDRESS, MAX_MESSAGE_BYTES,
    MAX_SESSION_ID, MIN_SESSION_ID, PATH,
};
use std::{error::Error, io, time::Duration};
use tokio::net::TcpStream;
use tokio_tungstenite::{
    connect_async_with_config,
    tungstenite::{protocol::WebSocketConfig, Message},
    MaybeTlsStream, WebSocketStream,
};

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;
type Result<T> = std::result::Result<T, Box<dyn Error>>;

enum Mode {
    Host,
    Join(u32),
}

#[tokio::main]
async fn main() {
    if let Err(error) = run().await {
        eprintln!("{error}");
        std::process::exit(1);
    }
}

async fn run() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let (mode, address) = match args.as_slice() {
        [mode, address] if mode == "host" => (Mode::Host, address),
        [mode, id, address] if mode == "join" => {
            let id = id.parse()?;
            if !(MIN_SESSION_ID..=MAX_SESSION_ID).contains(&id) {
                return Err("session ID must be nine digits".into());
            }
            (Mode::Join(id), address)
        }
        _ => {
            return Err("Usage: signaling-cli host <IP:port> | join <session-id> <IP:port>".into())
        }
    };
    let candidate = Candidate {
        kind: CandidateKind::Host,
        address: address.parse()?,
    };
    if !candidate.is_valid() {
        return Err("candidate must be a unicast IP and nonzero port".into());
    }

    let initial = match mode {
        Mode::Host => ClientMessage::Register,
        Mode::Join(session_id) => ClientMessage::Join {
            session_id,
            password: prompt("Enter the session password (input is visible).")?,
        },
    };
    let config = WebSocketConfig::default()
        .max_frame_size(Some(MAX_MESSAGE_BYTES))
        .max_message_size(Some(MAX_MESSAGE_BYTES));
    let (mut socket, _) = tokio::time::timeout(
        Duration::from_secs(5),
        connect_async_with_config(format!("ws://{DEFAULT_ADDRESS}{PATH}"), Some(config), true),
    )
    .await??;
    send(&mut socket, initial).await?;

    if matches!(mode, Mode::Host) {
        let ServerMessage::Registered {
            session_id,
            password,
        } = receive(&mut socket, 10).await?
        else {
            return Err("expected a session registration".into());
        };
        println!("Session ID {session_id}, password {password}");
        if !matches!(
            receive(&mut socket, 310).await?,
            ServerMessage::ConnectionRequested
        ) {
            return Err("expected a connection request".into());
        }
        let allowed = prompt("Allow connection? Type 'allow' to approve.")? == "allow";
        let response = if allowed {
            ClientMessage::Allow
        } else {
            ClientMessage::Deny
        };
        send(&mut socket, response).await?;
        if !allowed {
            println!("Connection denied.");
            return Ok(());
        }
    }
    if !matches!(receive(&mut socket, 70).await?, ServerMessage::Connected) {
        return Err("expected an approved connection".into());
    }
    send(&mut socket, ClientMessage::Candidate { candidate }).await?;
    let ServerMessage::Candidate { candidate } = receive(&mut socket, 30).await? else {
        return Err("expected a peer candidate".into());
    };
    println!("Received peer candidate {}", candidate.address);
    socket.close(None).await?;
    Ok(())
}

fn prompt(message: &str) -> io::Result<String> {
    println!("{message}");
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    Ok(line.trim().to_owned())
}

async fn send(socket: &mut Socket, message: ClientMessage) -> Result<()> {
    let text = serde_json::to_string(&message)?;
    tokio::time::timeout(
        Duration::from_secs(5),
        socket.send(Message::Text(text.into())),
    )
    .await??;
    Ok(())
}

async fn receive(socket: &mut Socket, seconds: u64) -> Result<ServerMessage> {
    tokio::time::timeout(Duration::from_secs(seconds), async {
        while let Some(message) = socket.next().await {
            match message? {
                Message::Text(text) => {
                    return match serde_json::from_str::<ServerMessage>(text.as_str())? {
                        ServerMessage::Error { code } => {
                            Err(format!("Server rejected request ({code:?})").into())
                        }
                        message => Ok(message),
                    };
                }
                Message::Close(_) => break,
                _ => {}
            }
        }
        Err("signaling connection closed".into())
    })
    .await?
}
