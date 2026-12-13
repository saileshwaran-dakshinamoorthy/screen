use crate::{
    aec::Aec3,
    voice::{VoiceCodec, MAX_OPUS_PACKET},
    wasapi::{Capture, Render},
    MonoFrame, Volumes, FRAME_SAMPLES,
};
use remote_transport::{AudioSender, Datagram};
use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicBool, AtomicU32, Ordering},
        mpsc, Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

pub struct IncomingAudio {
    pub stream: u8,
    pub sequence: u64,
    pub packet: Vec<u8>,
}

#[derive(Clone)]
pub struct VolumeControls {
    voice: Arc<AtomicU32>,
    system: Arc<AtomicU32>,
    microphone_muted: Arc<AtomicBool>,
}
impl Default for VolumeControls {
    fn default() -> Self {
        Self {
            voice: Arc::new(AtomicU32::new(100)),
            system: Arc::new(AtomicU32::new(100)),
            microphone_muted: Arc::new(AtomicBool::new(false)),
        }
    }
}
impl VolumeControls {
    pub fn set_microphone_muted(&self, muted: bool) {
        self.microphone_muted.store(muted, Ordering::Relaxed);
    }
    pub fn microphone_muted(&self) -> bool {
        self.microphone_muted.load(Ordering::Relaxed)
    }
    pub fn set_voice(&self, percent: u32) {
        self.voice.store(percent.min(200), Ordering::Relaxed);
    }
    pub fn set_system(&self, percent: u32) {
        self.system.store(percent.min(200), Ordering::Relaxed);
    }
    pub fn levels(&self) -> (u32, u32) {
        (
            self.voice.load(Ordering::Relaxed),
            self.system.load(Ordering::Relaxed),
        )
    }
}

pub struct VoiceSession {
    pub incoming: mpsc::SyncSender<IncomingAudio>,
    pub volumes: VolumeControls,
    pub system_audio: bool,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
    error: Arc<Mutex<Option<String>>>,
}

impl VoiceSession {
    /// Start only after the host has approved this session.
    pub fn start<D: Datagram + 'static>(
        outgoing: AudioSender<D>,
        runtime: tokio::runtime::Handle,
        volumes: VolumeControls,
    ) -> Result<Self, String> {
        let (incoming, receive) = mpsc::sync_channel(6);
        let shared_volumes = volumes.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = stop.clone();
        let (ready, started) = mpsc::sync_channel(1);
        let error = Arc::new(Mutex::new(None));
        let worker_error = error.clone();
        let worker = thread::spawn(move || {
            // SAFETY: This worker owns its COM apartment and all audio interfaces.
            let initialized = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok() };
            if let Err(error) = initialized {
                let _ = ready.send(Err(error.to_string()));
                return;
            }
            let result = audio_loop(
                outgoing,
                runtime,
                receive,
                shared_volumes,
                worker_stop,
                &ready,
            );
            if let Err(error) = result {
                *worker_error.lock().unwrap() = Some(error.to_string());
                let _ = ready.try_send(Err(error.to_string()));
                eprintln!("Audio stopped: {error}");
            }
            // SAFETY: All worker-local COM objects were dropped by audio_loop.
            unsafe { CoUninitialize() };
        });
        match started.recv_timeout(Duration::from_secs(8)) {
            Ok(Ok(system_audio)) => Ok(Self {
                incoming,
                volumes,
                stop,
                worker: Some(worker),
                system_audio,
                error,
            }),
            outcome => {
                stop.store(true, Ordering::Relaxed);
                let _ = worker.join();
                Err(match outcome {
                    Ok(Err(error)) => error,
                    _ => "audio initialization timed out".into(),
                })
            }
        }
    }
    pub fn failure(&self) -> Option<String> {
        self.error.lock().ok().and_then(|error| error.clone())
    }
}
impl Drop for VoiceSession {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn audio_loop<D: Datagram>(
    outgoing: AudioSender<D>,
    runtime: tokio::runtime::Handle,
    receive: mpsc::Receiver<IncomingAudio>,
    levels: VolumeControls,
    stop: Arc<AtomicBool>,
    ready: &mpsc::SyncSender<Result<bool, String>>,
) -> Result<(), Box<dyn std::error::Error>> {
    let dll = std::env::current_exe()?.with_file_name("guide_aec.dll");
    let mut aec = Aec3::open(&dll)?;
    let mut reference = Capture::speaker_reference()?;
    let mut microphone = Capture::microphone()?;
    let mut system = match Capture::system_excluding_self() {
        Ok(system) => Some(system),
        Err(error) => {
            eprintln!("System audio disabled: process exclusion unavailable: {error}");
            None
        }
    };
    let mut render = Render::open()?;
    let mut voice_encoder = VoiceCodec::new()?;
    let mut system_encoder = VoiceCodec::new()?;
    let mut remote_voice = Playout::new()?;
    let mut remote_system = Playout::new()?;
    let mut packet = [0; MAX_OPUS_PACKET];
    let mut voice_sequence = 0;
    let mut system_sequence = 0;
    let mut next_playout = Instant::now();
    let mut volumes = Volumes::default();
    let _ = ready.send(Ok(system.is_some()));
    while !stop.load(Ordering::Relaxed) {
        while let Some(mut frame) = reference.read_frame()? {
            aec.analyze_speakers(&mut frame)?;
        }
        while let Ok(incoming) = receive.try_recv() {
            match incoming.stream {
                1 => remote_voice.insert(incoming)?,
                2 => remote_system.insert(incoming)?,
                _ => {}
            }
        }
        if let Some(mut frame) = microphone.read_frame()? {
            // The reference is captured after speaker rendering, so it is
            // already at the acoustic boundary. AEC3 estimates residual delay.
            aec.process_microphone(&mut frame, 0)?;
            if levels.microphone_muted() {
                frame.fill(0.0);
            }
            let length = voice_encoder.encode(&frame, &mut packet)?;
            runtime.block_on(outgoing.send(1, voice_sequence, &packet[..length]))?;
            voice_sequence += 1;
        }
        if let Some(system) = system.as_mut() {
            if let Some(frame) = system.read_frame()? {
                let length = system_encoder.encode(&frame, &mut packet)?;
                runtime.block_on(outgoing.send(2, system_sequence, &packet[..length]))?;
                system_sequence += 1;
            }
        }
        if Instant::now() >= next_playout {
            let (voice_level, system_level) = levels.levels();
            volumes.set_voice(voice_level as f32 / 100.0)?;
            volumes.set_system(system_level as f32 / 100.0)?;
            let voice = remote_voice.next()?;
            let system = remote_system.next()?;
            let mut mixed = [0.0; FRAME_SAMPLES];
            volumes.mix(&voice, &system, &mut mixed);
            let _ = render.write_frame(&mixed)?;
            next_playout = (next_playout + Duration::from_millis(10)).max(Instant::now());
        }
        thread::sleep(Duration::from_millis(1));
    }
    Ok(())
}

struct Playout {
    codec: VoiceCodec,
    packets: VecDeque<IncomingAudio>,
    expected: Option<u64>,
}
impl Playout {
    fn new() -> Result<Self, opus::Error> {
        Ok(Self {
            codec: VoiceCodec::new()?,
            packets: VecDeque::with_capacity(3),
            expected: None,
        })
    }
    fn insert(&mut self, incoming: IncomingAudio) -> Result<(), opus::Error> {
        if self
            .expected
            .is_some_and(|expected| incoming.sequence < expected)
            || self
                .packets
                .iter()
                .any(|packet| packet.sequence == incoming.sequence)
        {
            return Ok(());
        }
        if self.packets.len() == 3 {
            self.packets.pop_front();
        }
        let at = self
            .packets
            .iter()
            .position(|packet| packet.sequence > incoming.sequence)
            .unwrap_or(self.packets.len());
        self.packets.insert(at, incoming);
        Ok(())
    }
    fn next(&mut self) -> Result<MonoFrame, opus::Error> {
        let mut output = [0.0; FRAME_SAMPLES];
        if self.expected.is_none() {
            self.expected = self.packets.front().map(|packet| packet.sequence);
        }
        let Some(expected) = self.expected else {
            return Ok(output);
        };
        if self
            .packets
            .front()
            .is_some_and(|packet| packet.sequence > expected + 3)
        {
            self.codec = VoiceCodec::new()?;
            self.expected = self.packets.front().map(|packet| packet.sequence);
        }
        let expected = self.expected.expect("active playout");
        let packet = if self
            .packets
            .front()
            .is_some_and(|packet| packet.sequence == expected)
        {
            self.packets.pop_front()
        } else {
            None
        };
        self.codec.decode(
            packet
                .as_ref()
                .map_or(&[], |packet| packet.packet.as_slice()),
            &mut output,
        )?;
        self.expected = Some(expected.saturating_add(1));
        Ok(output)
    }
}
