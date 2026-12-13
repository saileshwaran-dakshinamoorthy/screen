use crate::{panel::Panel, session_logic, ui::Indicator};
use remote_audio::session::{IncomingAudio, VoiceSession};
use remote_capture::{Desktop, Scaler, VideoMode};
use remote_common::control::{ControlMessage, Permission};
use remote_common::{media::VideoMetadata, session::SessionLease};
use remote_encode::{EncoderBackend, FrameEncoder, H264Config, MediaFoundation};
use remote_transport::control::ControlConnection;
use remote_transport::{handshake, Event, Role, SessionKey};
use std::{
    error::Error,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::net::UdpSocket;

pub fn run() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = std::env::args().collect();
    let audio_enabled = !args.iter().any(|arg| arg == "--no-audio");
    let address = args
        .iter()
        .position(|arg| arg == "--serve")
        .and_then(|index| args.get(index + 1))
        .filter(|value| !value.starts_with("--"))
        .map(String::as_str)
        .unwrap_or("127.0.0.1:9800");
    let seconds = args
        .iter()
        .position(|arg| arg == "--seconds")
        .and_then(|index| args.get(index + 1))
        .map(|value| value.parse::<u64>())
        .transpose()?
        .unwrap_or(1800)
        .clamp(1, 1800);
    let mode = if args.iter().any(|arg| arg == "--1080p") {
        VideoMode::FullHd60
    } else {
        VideoMode::Hd60
    };
    let runtime = tokio::runtime::Runtime::new()?;
    let (session, preapproved, business_guard, session_duration, peer_label) =
        if crate::business::enabled(&args) {
            let connection =
                crate::business::connect(&runtime, Role::Responder, |peer, remaining| {
                    Indicator::approve_for(peer, audio_enabled, remaining)
                })?;
            (
                connection.session,
                Some(connection.permission),
                Some(connection.guard),
                connection.remaining.min(Duration::from_secs(seconds)),
                "business peer".to_owned(),
            )
        } else {
            if !cfg!(feature = "development-pairing") {
                return Err("Direct pairing is available only in development builds. Open Host from the business portal or use --business HTTPS_ORIGIN.".into());
            }
            let key_bytes: [u8; 32] = rand::random();
            let key_text = key_bytes
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>();
            let socket = runtime.block_on(UdpSocket::bind(address))?;
            println!("Guide Bot host listening on {}.", socket.local_addr()?);
            println!("One-time session key (share privately): {key_text}");
            let peer = runtime.block_on(async {
                let mut first = [0; 128];
                let (_, peer) =
                    tokio::time::timeout(Duration::from_secs(120), socket.peek_from(&mut first))
                        .await??;
                socket.connect(peer).await?;
                Ok::<_, Box<dyn Error>>(peer)
            })?;
            let session = runtime.block_on(handshake(
                crate::business::MediaPath::Direct(socket),
                Role::Responder,
                &SessionKey::from_bytes(key_bytes),
            ))?;
            (
                session,
                None,
                None,
                Duration::from_secs(seconds),
                peer.to_string(),
            )
        };
    session.set_initial_bitrate(H264Config::for_mode(mode).bitrate)?;
    let (mut sender, mut feedback) = session.split();
    let (controls, inbox) =
        ControlConnection::start_datagram(sender.control_sender(), runtime.handle());
    let audio_input = std::sync::Arc::new(std::sync::Mutex::new(
        None::<std::sync::mpsc::SyncSender<IncomingAudio>>,
    ));
    let receiver_audio = audio_input.clone();
    let (events, mut incoming) = tokio::sync::mpsc::channel(8);
    let feedback_task = runtime.spawn(async move {
        loop {
            match feedback.next_event().await {
                Ok(Event::Control(message)) => {
                    if !inbox.deliver(message) {
                        break;
                    }
                }
                Ok(Event::Audio {
                    stream,
                    sequence,
                    packet,
                }) => {
                    if let Some(input) = receiver_audio.lock().unwrap().as_ref() {
                        let _ = input.try_send(IncomingAudio {
                            stream,
                            sequence,
                            packet,
                        });
                    }
                }
                Ok(event) => {
                    let _ = events.try_send(event);
                }
                Err(_) => break,
            }
        }
        inbox.closed();
    });
    let permission = match preapproved {
        Some(permission) => permission,
        None => match Indicator::approve(&peer_label, audio_enabled) {
            Some(permission) => permission,
            None => return Ok(()),
        },
    };
    let indicator = Indicator::open(permission)?;
    let mut panel = Panel::open(indicator.window(), 48, 720)?;
    panel.enable(permission == Permission::Control);
    let mut lease = SessionLease::pending(Instant::now(), session_duration)
        .ok_or("invalid session lifetime")?;
    if !lease.approve(Instant::now(), indicator.active()) {
        return Err("indicator could not be shown".into());
    }
    while controls.incoming.try_recv().is_ok() {}
    let voice = if audio_enabled {
        match VoiceSession::start(
            sender.audio_sender(),
            runtime.handle().clone(),
            panel.volumes(),
        ) {
            Ok(voice) => Some(voice),
            Err(error) => {
                panel.log(&format!("Audio unavailable: {error}"));
                None
            }
        }
    } else {
        None
    };
    panel.audio_available(
        voice.is_some(),
        voice.as_ref().is_some_and(|voice| voice.system_audio),
    );
    if let Some(voice) = &voice {
        panel.log(if voice.system_audio {
            "Voice and process-excluded system audio are active."
        } else {
            "Voice is active. System audio is unavailable on this Windows build or endpoint."
        });
    }
    controls.queue(ControlMessage::SessionReady {
        permission,
        audio: voice.is_some(),
        expires_unix_ms: (SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as u64)
            + session_duration.as_millis() as u64,
    })?;
    *audio_input.lock().unwrap() = voice.as_ref().map(|voice| voice.incoming.clone());
    let desktop = Desktop::open(0)?;
    let mut input = remote_input::HostInput::approved(permission);
    let mut pointer_valid = false;
    let mut files = session_logic::files()?;
    let mf = MediaFoundation::start()?;
    let devices = mf.hardware_encoders(&desktop).unwrap_or_else(|error| {
        tracing::warn!(%error, "Hardware enumeration failed; trying software");
        Vec::new()
    });
    let bitrate = H264Config::for_mode(mode).bitrate;
    let mut encoder = if args.iter().any(|arg| arg == "--software") {
        EncoderBackend::software(&desktop, bitrate)?
    } else {
        EncoderBackend::open(&devices, &desktop, mode, bitrate)?
    };
    let mut mode = encoder.mode();
    panel.log(&format!("Encoder: {} ({mode:?})", encoder.name()));
    let mut scaler = Scaler::open(&desktop, mode)?;
    let mut cached = None;
    let mut wire = Vec::with_capacity(remote_transport::MAX_FRAME);
    let mut interval = Duration::from_nanos(1_000_000_000 / u64::from(mode.fps()));
    let mut measured = 0u32;
    let mut overruns = 0u32;
    let mut next = Instant::now();
    let mut last_keyframe = Instant::now();
    let mut sent = 0u64;
    let mut audio_failure_reported = false;
    'session: while lease.active(Instant::now())
        && indicator.active()
        && controls.active()
        && business_guard
            .as_ref()
            .is_none_or(crate::business::LeaseGuard::active)
    {
        if !audio_failure_reported {
            if let Some(error) = voice.as_ref().and_then(VoiceSession::failure) {
                panel.log(&format!("Audio stopped: {error}"));
                panel.audio_available(false, false);
                *audio_input.lock().unwrap() = None;
                audio_failure_reported = true;
            }
        }
        if let Some(wait) = next.checked_duration_since(Instant::now()) {
            std::thread::sleep(wait);
        }
        next = (next + interval).max(Instant::now());
        while let Ok(message) = controls.incoming.try_recv() {
            match message {
                ControlMessage::Input(event) => {
                    if let Some(event) =
                        remote_input::map_letterboxed(event, desktop.source_size, mode.dimensions())
                    {
                        if matches!(event, remote_common::control::InputEvent::Move { .. }) {
                            pointer_valid = true;
                        }
                        let button_down = matches!(
                            event,
                            remote_common::control::InputEvent::Button { down: true, .. }
                        );
                        if !button_down || pointer_valid {
                            if let Some(event) =
                                remote_input::map_output(event, desktop.source_rect)
                            {
                                let _ = input.apply(event);
                            }
                        }
                    } else {
                        pointer_valid = false;
                    }
                }
                ControlMessage::ReleaseAll => input.release_all(),
                ControlMessage::SessionEnd => break 'session,
                message => session_logic::receive(&mut panel, &controls, &mut files, message)?,
            }
        }
        session_logic::tick(&mut panel, &controls, &mut files)?;
        while let Ok(event) = incoming.try_recv() {
            match event {
                Event::KeyframeRequested => {
                    let _ = encoder.request_keyframe();
                }
                Event::BitrateChanged(rate) => {
                    let _ = encoder.set_bitrate(rate);
                }
                _ => {}
            }
        }
        if last_keyframe.elapsed() >= Duration::from_secs(1) {
            encoder.request_keyframe()?;
            last_keyframe = Instant::now();
        }
        let captured_us = SystemTime::now().duration_since(UNIX_EPOCH)?.as_micros() as u64;
        let start = Instant::now();
        let acquired = desktop.acquire(if cached.is_none() { 100 } else { 0 })?;
        let capture_us = start.elapsed().as_micros() as u32;
        let scale_start = Instant::now();
        let fresh = acquired.is_some();
        if let Some(frame) = acquired {
            cached = Some(scaler.scale(&frame)?);
        }
        let scale_us = if fresh {
            scale_start.elapsed().as_micros() as u32
        } else {
            0
        };
        let Some(frame) = &cached else {
            continue;
        };
        wire.clear();
        let (width, height) = mode.dimensions();
        VideoMetadata {
            width: width as u16,
            height: height as u16,
            protected: frame.protected,
            captured_us,
            capture_us,
            scale_us,
            encode_us: 0,
        }
        .append_to(&mut wire);
        let encode_start = Instant::now();
        let encoded = encoder.encode_into(frame, &mut wire, remote_transport::MAX_FRAME);
        let encode_us = encode_start.elapsed().as_micros() as u32;
        let keyframe = match encoded {
            Ok(keyframe) => keyframe,
            Err(error) => {
                panel.log(&format!("Encoder failed: {error}; trying next fallback."));
                encoder = encoder.downgrade(&devices, &desktop, sender.target_bitrate())?;
                mode = encoder.mode();
                cached = None;
                scaler = Scaler::open(&desktop, mode)?;
                interval = Duration::from_nanos(1_000_000_000 / u64::from(mode.fps()));
                measured = 0;
                overruns = 0;
                encoder.request_keyframe()?;
                continue;
            }
        };
        wire[28..32].copy_from_slice(&encode_us.to_be_bytes());
        if !indicator.active()
            || !lease.active(Instant::now())
            || business_guard.as_ref().is_some_and(|guard| !guard.active())
        {
            break;
        }
        measured += 1;
        overruns += u32::from(start.elapsed() > interval);
        let send_start = Instant::now();
        runtime.block_on(sender.send_frame(&wire, keyframe))?;
        tracing::trace!(
            frame = sent,
            capture_us,
            scale_us,
            encode_us,
            send_us = send_start.elapsed().as_micros() as u64,
            bytes = wire.len(),
            "host pipeline"
        );
        sent += 1;
        if measured >= 120 {
            if overruns > measured / 20 && !matches!(encoder, EncoderBackend::Software(_)) {
                encoder = encoder.downgrade(&devices, &desktop, sender.target_bitrate())?;
                mode = encoder.mode();
                cached = None;
                scaler = Scaler::open(&desktop, mode)?;
                interval = Duration::from_nanos(1_000_000_000 / u64::from(mode.fps()));
                next = Instant::now();
                pointer_valid = false;
                input.release_all();
                encoder.request_keyframe()?;
                panel.log(&format!(
                    "Frame budget exceeded; using {} ({mode:?})",
                    encoder.name()
                ));
            }
            measured = 0;
            overruns = 0;
        }
    }
    lease.revoke();
    input.release_all();
    drop(voice);
    let _ = runtime.block_on(controls.finish());
    feedback_task.abort();
    println!("Session ended. Sent {sent} video frames.");
    Ok(())
}
