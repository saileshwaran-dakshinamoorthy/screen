use crate::{MonoFrame, FRAME_SAMPLES, SAMPLE_RATE};
use opus::{Application, Bitrate, Channels, Decoder, Encoder};

pub const MAX_OPUS_PACKET: usize = 1275;

/// One instance per endpoint. Encoder and decoder histories are independent.
pub struct VoiceCodec {
    encoder: Encoder,
    decoder: Decoder,
}

impl VoiceCodec {
    pub fn new() -> Result<Self, opus::Error> {
        let mut encoder = Encoder::new(SAMPLE_RATE as u32, Channels::Mono, Application::Voip)?;
        encoder.set_bitrate(Bitrate::Bits(32_000))?;
        encoder.set_inband_fec(true)?;
        encoder.set_packet_loss_perc(10)?;
        Ok(Self {
            encoder,
            decoder: Decoder::new(SAMPLE_RATE as u32, Channels::Mono)?,
        })
    }

    pub fn encode(
        &mut self,
        frame: &MonoFrame,
        packet: &mut [u8; MAX_OPUS_PACKET],
    ) -> Result<usize, opus::Error> {
        self.encoder.encode_float(frame, packet)
    }

    /// An empty packet invokes Opus packet-loss concealment for one 10 ms block.
    pub fn decode(&mut self, packet: &[u8], frame: &mut MonoFrame) -> Result<(), opus::Error> {
        let samples = self.decoder.decode_float(packet, frame, false)?;
        if samples != FRAME_SAMPLES {
            frame.fill(0.0);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bidirectional_codecs_accept_ten_millisecond_packets_and_conceal_loss() {
        let mut host = VoiceCodec::new().unwrap();
        let mut viewer = VoiceCodec::new().unwrap();
        let mut packet = [0; MAX_OPUS_PACKET];
        let frame = std::array::from_fn(|i| (i as f32 * 0.1).sin() * 0.2);
        let mut decoded = [0.0; FRAME_SAMPLES];
        for _ in 0..10 {
            let length = host.encode(&frame, &mut packet).unwrap();
            viewer.decode(&packet[..length], &mut decoded).unwrap();
            let length = viewer.encode(&frame, &mut packet).unwrap();
            host.decode(&packet[..length], &mut decoded).unwrap();
        }
        host.decode(&[], &mut decoded).unwrap();
        assert!(decoded.iter().all(|sample| sample.is_finite()));
    }
}
