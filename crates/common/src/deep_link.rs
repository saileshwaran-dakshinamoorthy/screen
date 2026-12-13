//! Narrow activation grammar; URLs never carry credentials or command flags.
#[derive(Debug, PartialEq, Eq)]
pub enum Side {
    Host,
    Viewer,
}
#[derive(Debug, PartialEq, Eq)]
pub struct Link {
    pub side: Side,
    pub origin: String,
    pub viewer_id: Option<String>,
}

pub fn parse(value: &str) -> Result<Link, &'static str> {
    if value.len() > 4096 || value.contains(['"', '\\', '\0', '\r', '\n', ' ', '#']) {
        return Err("invalid activation URL");
    }
    let (side, query) = if let Some(query) = value.strip_prefix("guidebot-viewer://connect?") {
        (Side::Viewer, query)
    } else if let Some(query) = value.strip_prefix("guidebot-host://connect?") {
        (Side::Host, query)
    } else {
        return Err("unsupported activation URL");
    };
    let mut origin = None;
    let mut viewer_id = None;
    for field in query.split('&') {
        let (name, value) = field
            .split_once('=')
            .ok_or("invalid activation parameter")?;
        let value = decode(value)?;
        match name {
            "origin" if origin.is_none() => origin = Some(value),
            "viewerId" if side == Side::Host && viewer_id.is_none() => {
                if value.len() != 11
                    || !value.starts_with("VW-")
                    || !value[3..]
                        .bytes()
                        .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_lowercase())
                {
                    return Err("invalid Viewer ID");
                }
                viewer_id = Some(value);
            }
            _ => return Err("unknown or duplicated activation parameter"),
        }
    }
    let origin = origin.ok_or("activation requires an origin")?;
    if origin.len() > 2048 || origin.contains(['"', '\\', '\0', '\r', '\n', ' ', '?', '#', '@']) {
        return Err("invalid portal origin");
    }
    let (scheme, authority) = origin.split_once("://").ok_or("invalid portal origin")?;
    let local_http = scheme == "http"
        && (authority == "127.0.0.1"
            || authority.starts_with("127.0.0.1:")
            || authority == "[::1]"
            || authority.starts_with("[::1]:"));
    if authority.is_empty() || authority.contains('/') || (scheme != "https" && !local_http) {
        return Err("portal origin requires HTTPS; HTTP is limited to loopback development");
    }
    Ok(Link {
        side,
        origin,
        viewer_id,
    })
}
fn decode(value: &str) -> Result<String, &'static str> {
    let mut bytes = Vec::with_capacity(value.len());
    let mut input = value.bytes();
    while let Some(byte) = input.next() {
        if byte == b'%' {
            let a = input
                .next()
                .and_then(|byte| (byte as char).to_digit(16))
                .ok_or("invalid percent encoding")?;
            let b = input
                .next()
                .and_then(|byte| (byte as char).to_digit(16))
                .ok_or("invalid percent encoding")?;
            bytes.push((a * 16 + b) as u8);
        } else {
            bytes.push(byte);
        }
    }
    String::from_utf8(bytes).map_err(|_| "activation parameter is not UTF-8")
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn accepts_exact_origins_and_viewer_ids() {
        assert_eq!(parse("guidebot-host://connect?origin=https%3A%2F%2Fguide.example.com&viewerId=VW-AB12CD34").unwrap(), Link { side: Side::Host, origin: "https://guide.example.com".into(), viewer_id: Some("VW-AB12CD34".into()) });
        assert!(parse("guidebot-viewer://connect?origin=http%3A%2F%2F127.0.0.1%3A5173").is_ok());
    }
    #[test]
    fn rejects_injection_credentials_duplicates_and_insecure_remote_origins() {
        for value in [
            "guidebot-viewer://connect?origin=https%3A%2F%2Fexample.com%22%20--serve",
            "guidebot-viewer://connect?origin=https%3A%2F%2Fu%3Ap%40example.com",
            "guidebot-viewer://connect?origin=https%3A%2F%2Fexample.com%2Fpath",
            "guidebot-viewer://connect?origin=http%3A%2F%2Fexample.com",
            "guidebot-viewer://connect?origin=https%3A%2F%2Fa.com&origin=https%3A%2F%2Fb.com",
            "guidebot-viewer://connect?origin=%ZZ",
            "guidebot-viewer://connect?origin=https%3A%2F%2Fa.com&password=secret",
            "guidebot-host://connect?origin=https%3A%2F%2Fa.com&viewerId=VW-INVALID!",
        ] {
            assert!(parse(value).is_err(), "{value}");
        }
    }
}
