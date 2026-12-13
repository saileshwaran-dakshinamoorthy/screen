use serde::{Deserialize, Serialize};
use std::net::SocketAddr;

pub const PATH: &str = "/v1/signaling";
pub const DEFAULT_ADDRESS: &str = "127.0.0.1:8765";
pub const MAX_MESSAGE_BYTES: usize = 1024;
pub const MIN_SESSION_ID: u32 = 100_000_000;
pub const MAX_SESSION_ID: u32 = 999_999_999;

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ClientMessage {
    Register,
    Join { session_id: u32, password: String },
    Allow,
    Deny,
    Candidate { candidate: Candidate },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ServerMessage {
    Registered { session_id: u32, password: String },
    ConnectionRequested,
    Connected,
    Candidate { candidate: Candidate },
    PeerDisconnected,
    Error { code: ErrorCode },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    InvalidMessage,
    InvalidCredentials,
    SessionBusy,
    Denied,
    Timeout,
    ServerBusy,
    CandidateLimit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Candidate {
    pub kind: CandidateKind,
    pub address: SocketAddr,
}

impl Candidate {
    pub fn is_valid(self) -> bool {
        let ip = self.address.ip();
        self.address.port() != 0
            && !ip.is_unspecified()
            && !ip.is_multicast()
            && ip != std::net::Ipv4Addr::BROADCAST
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CandidateKind {
    Host,
    ServerReflexive,
    Relay,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidate_round_trips_and_validates_address() {
        let wire = r#"{"type":"candidate","candidate":{"kind":"host","address":"[::1]:4000"}}"#;
        let decoded: ClientMessage = serde_json::from_str(wire).unwrap();
        let ClientMessage::Candidate { candidate } = &decoded else {
            panic!("expected candidate");
        };
        assert!(candidate.is_valid());
        assert_eq!(serde_json::to_string(&decoded).unwrap(), wire);
        for address in [
            "127.0.0.1:0",
            "0.0.0.0:9",
            "224.0.0.1:9",
            "255.255.255.255:9",
        ] {
            assert!(!Candidate {
                address: address.parse().unwrap(),
                ..*candidate
            }
            .is_valid());
        }
    }

    #[test]
    fn rejects_unknown_messages_and_fields() {
        for wire in [
            r#"{"type":"input"}"#,
            r#"{"type":"join","session_id":123456789,"password":"test","extra":1}"#,
            r#"{"type":"candidate","candidate":{"kind":"host","address":"example.org:4000"}}"#,
        ] {
            assert!(serde_json::from_str::<ClientMessage>(wire).is_err());
        }
    }
}
