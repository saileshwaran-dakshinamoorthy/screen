use std::fmt;

pub const HEADER_LEN: usize = 8;
const MAGIC: [u8; 4] = *b"RDSK";
pub const VERSION: u8 = 1;
const HELLO: u8 = 1;

/// Phase 1 hello. Bytes 6 and 7 are reserved and must be zero.
pub fn encode_hello() -> [u8; HEADER_LEN] {
    let [a, b, c, d] = MAGIC;
    [a, b, c, d, VERSION, HELLO, 0, 0]
}

/// Parse one complete hello without allocation or trusting a declared length.
pub fn decode_hello(bytes: &[u8]) -> Result<(), ProtocolError> {
    let [a, b, c, d, version, kind, reserved_a, reserved_b] = bytes else {
        return Err(ProtocolError::Length);
    };
    if [*a, *b, *c, *d] != MAGIC {
        return Err(ProtocolError::Magic);
    }
    if *version != VERSION {
        return Err(ProtocolError::Version(*version));
    }
    if *kind != HELLO {
        return Err(ProtocolError::Kind(*kind));
    }
    if [*reserved_a, *reserved_b] != [0, 0] {
        return Err(ProtocolError::Reserved);
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
pub enum ProtocolError {
    Length,
    Magic,
    Version(u8),
    Kind(u8),
    Reserved,
}

impl fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Length => write!(f, "expected exactly {HEADER_LEN} bytes"),
            Self::Magic => f.write_str("invalid protocol identifier"),
            Self::Version(version) => write!(f, "unsupported protocol version {version}"),
            Self::Kind(kind) => write!(f, "unknown message kind {kind}"),
            Self::Reserved => f.write_str("reserved bytes must be zero"),
        }
    }
}

impl std::error::Error for ProtocolError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hello_has_stable_wire_bytes() {
        let bytes = *b"RDSK\x01\x01\x00\x00";
        assert_eq!(encode_hello(), bytes);
        assert_eq!(decode_hello(&bytes), Ok(()));
    }

    #[test]
    fn rejects_every_truncated_length_and_trailing_bytes() {
        let hello = encode_hello();
        for length in 0..HEADER_LEN {
            assert_eq!(decode_hello(&hello[..length]), Err(ProtocolError::Length));
        }
        let mut extended = [0; HEADER_LEN + 1];
        extended[..HEADER_LEN].copy_from_slice(&hello);
        assert_eq!(decode_hello(&extended), Err(ProtocolError::Length));
    }

    #[test]
    fn rejects_invalid_header_fields() {
        for (index, error) in [
            (0, ProtocolError::Magic),
            (4, ProtocolError::Version(255)),
            (5, ProtocolError::Kind(255)),
            (6, ProtocolError::Reserved),
            (7, ProtocolError::Reserved),
        ] {
            let mut hello = encode_hello();
            hello[index] = 255;
            assert_eq!(decode_hello(&hello), Err(error));
        }
    }
}
