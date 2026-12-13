//! Fixed-size video envelope inside an authenticated, reconstructed video frame.
pub const HEADER_SIZE: usize = 32;
#[derive(Clone, Copy, Debug)]
pub struct VideoMetadata {
    pub width: u16,
    pub height: u16,
    pub protected: bool,
    pub captured_us: u64,
    pub capture_us: u32,
    pub scale_us: u32,
    pub encode_us: u32,
}
impl VideoMetadata {
    pub fn append_to(self, output: &mut Vec<u8>) {
        output.extend_from_slice(b"GBV1");
        output.extend_from_slice(&self.width.to_be_bytes());
        output.extend_from_slice(&self.height.to_be_bytes());
        output.push(u8::from(self.protected));
        output.extend_from_slice(&[0; 3]);
        output.extend_from_slice(&self.captured_us.to_be_bytes());
        output.extend_from_slice(&self.capture_us.to_be_bytes());
        output.extend_from_slice(&self.scale_us.to_be_bytes());
        output.extend_from_slice(&self.encode_us.to_be_bytes());
    }

    pub fn parse(bytes: &[u8]) -> Option<(Self, &[u8])> {
        if bytes.len() <= HEADER_SIZE
            || &bytes[..4] != b"GBV1"
            || bytes[8] > 1
            || bytes[9..12] != [0; 3]
        {
            return None;
        }
        let width = u16::from_be_bytes(bytes[4..6].try_into().ok()?);
        let height = u16::from_be_bytes(bytes[6..8].try_into().ok()?);
        if !matches!((width, height), (1280, 720) | (1920, 1080)) {
            return None;
        }
        Some((
            Self {
                width,
                height,
                protected: bytes[8] != 0,
                captured_us: u64::from_be_bytes(bytes[12..20].try_into().ok()?),
                capture_us: u32::from_be_bytes(bytes[20..24].try_into().ok()?),
                scale_us: u32::from_be_bytes(bytes[24..28].try_into().ok()?),
                encode_us: u32::from_be_bytes(bytes[28..32].try_into().ok()?),
            },
            &bytes[HEADER_SIZE..],
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_truncation_unknown_dimensions_and_reserved_flags() {
        let metadata = VideoMetadata {
            width: 1280,
            height: 720,
            protected: true,
            captured_us: 4,
            capture_us: 5,
            scale_us: 6,
            encode_us: 7,
        };
        let mut bytes = Vec::new();
        metadata.append_to(&mut bytes);
        bytes.extend_from_slice(&[1, 2, 3]);
        let (decoded, payload) = VideoMetadata::parse(&bytes).unwrap();
        assert!(decoded.protected);
        assert_eq!(payload, [1, 2, 3]);
        for size in 0..=HEADER_SIZE {
            assert!(VideoMetadata::parse(&bytes[..size]).is_none());
        }
        for offset in [0, 4, 8, 9] {
            let mut invalid = bytes.clone();
            invalid[offset] = 255;
            assert!(VideoMetadata::parse(&invalid).is_none());
        }
    }
}
