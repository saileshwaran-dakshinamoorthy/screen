//! Fixed-size 48 kHz, 10 ms audio blocks and render volume controls.
pub const SAMPLE_RATE: usize = 48_000;
pub const FRAME_SAMPLES: usize = 480;
pub type MonoFrame = [f32; FRAME_SAMPLES];
#[cfg(windows)]
pub mod aec;
#[cfg(windows)]
pub mod session;
pub mod voice;
#[cfg(windows)]
pub mod wasapi;

#[derive(Clone, Copy, Debug)]
pub struct Volumes {
    voice: f32,
    system: f32,
}

impl Default for Volumes {
    fn default() -> Self {
        Self {
            voice: 1.0,
            system: 1.0,
        }
    }
}

impl Volumes {
    pub fn set_voice(&mut self, gain: f32) -> Result<(), &'static str> {
        self.voice = valid_gain(gain)?;
        Ok(())
    }

    pub fn set_system(&mut self, gain: f32) -> Result<(), &'static str> {
        self.system = valid_gain(gain)?;
        Ok(())
    }

    /// The mixed output is the reference for audio rendered by this app.
    /// AEC additionally needs other applications' speaker output, captured
    /// from the same endpoint and aligned to the actual render timing.
    pub fn mix(&self, voice: &MonoFrame, system: &MonoFrame, output: &mut MonoFrame) {
        for ((out, voice), system) in output.iter_mut().zip(voice).zip(system) {
            let sample = voice * self.voice + system * self.system;
            *out = if sample.is_finite() {
                sample.clamp(-1.0, 1.0)
            } else {
                0.0
            };
        }
    }
}

fn valid_gain(gain: f32) -> Result<f32, &'static str> {
    if gain.is_finite() && (0.0..=2.0).contains(&gain) {
        Ok(gain)
    } else {
        Err("volume must be a finite gain from 0 to 2")
    }
}

/// Normalized correlation for a known reference and a time-aligned recording.
/// This diagnostic detects similarity and does not perform echo cancellation.
pub fn echo_correlation(reference: &[f32], recorded: &[f32]) -> Option<f32> {
    if reference.len() != recorded.len() || reference.len() < FRAME_SAMPLES {
        return None;
    }
    let (mut dot, mut a, mut b) = (0.0_f64, 0.0_f64, 0.0_f64);
    for (&x, &y) in reference.iter().zip(recorded) {
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        let (x, y) = (f64::from(x), f64::from(y));
        dot += x * y;
        a += x * x;
        b += y * y;
    }
    (a > 1e-10 && b > 1e-10).then(|| (dot / (a * b).sqrt()).abs() as f32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volume_mute_and_invalid_values() {
        let mut volumes = Volumes::default();
        assert!(volumes.set_voice(f32::NAN).is_err());
        volumes.set_voice(0.0).unwrap();
        volumes.set_system(0.5).unwrap();
        let mut output = [0.0; FRAME_SAMPLES];
        volumes.mix(&[1.0; FRAME_SAMPLES], &[0.8; FRAME_SAMPLES], &mut output);
        assert!(output.iter().all(|&sample| sample == 0.4));
    }

    #[test]
    fn detects_attenuated_reference_and_ignores_silence() {
        let reference: MonoFrame = std::array::from_fn(|i| ((i as f32) * 0.13).sin());
        let echo = reference.map(|sample| sample * 0.2);
        assert!(echo_correlation(&reference, &echo).unwrap() > 0.99);
        assert_eq!(echo_correlation(&reference, &[0.0; FRAME_SAMPLES]), None);
    }
}
