use crate::{panel::Panel, session_logic};
use remote_audio::session::{IncomingAudio, VoiceSession};
use remote_common::control::{Button, ControlMessage, InputEvent, Permission};
use remote_common::media::VideoMetadata;
use remote_decode::{Decoder, Presenter};
use remote_encode::MediaFoundation;
use remote_transport::control::ControlConnection;
use remote_transport::{handshake, Event, Role, SessionKey};
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    error::Error,
    io,
    sync::{mpsc, Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::net::UdpSocket;
use windows::{
    core::{w, Result, PCWSTR},
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, WPARAM},
        System::LibraryLoader::GetModuleHandleW,
        UI::WindowsAndMessaging::*,
    },
};

thread_local! {
    static INPUT_QUEUE: RefCell<VecDeque<ControlMessage>> = const { RefCell::new(VecDeque::new()) };
    static CONTROL_ALLOWED: Cell<bool> = const { Cell::new(false) };
    static VIDEO_WINDOW: Cell<HWND> = Cell::new(HWND::default());
    static DEBUG_OVERLAY: Cell<bool> = const { Cell::new(true) };
}

fn queue_input(message: ControlMessage) {
    INPUT_QUEUE.with(|queue| {
        let mut queue = queue.borrow_mut();
        if queue.len() >= 256 {
            queue.clear();
            queue.push_back(ControlMessage::ReleaseAll);
            return;
        }
        if matches!(message, ControlMessage::Input(InputEvent::Move { .. }))
            && queue
                .back()
                .is_some_and(|last| matches!(last, ControlMessage::Input(InputEvent::Move { .. })))
        {
            queue.pop_back();
        }
        queue.push_back(message);
    });
}

unsafe extern "system" fn procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: Windows supplies a live window. Other messages use default handling.
    unsafe {
        if matches!(message, WM_KEYDOWN | WM_KEYUP) && wparam.0 == 0x7b {
            if message == WM_KEYDOWN && lparam.0 & (1 << 30) == 0 {
                DEBUG_OVERLAY.with(|visible| visible.set(!visible.get()));
            }
            return LRESULT(0);
        }
        if VIDEO_WINDOW.with(|video| video.get() == window) {
            if message == WM_KILLFOCUS {
                queue_input(ControlMessage::ReleaseAll);
            }
            if CONTROL_ALLOWED.with(Cell::get) {
                use windows::Win32::UI::Input::KeyboardAndMouse::{
                    ReleaseCapture, SetCapture, SetFocus,
                };
                let input = match message {
                    WM_MOUSEMOVE => {
                        let x = i32::from((lparam.0 as u16) as i16).clamp(0, 1279);
                        let y = i32::from(((lparam.0 >> 16) as u16) as i16).clamp(0, 719);
                        remote_input::map_pointer(x, y, 0, 0, 1280, 720)
                            .map(|(x, y)| InputEvent::Move { x, y })
                    }
                    WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN => {
                        let x = i32::from((lparam.0 as u16) as i16).clamp(0, 1279);
                        let y = i32::from(((lparam.0 >> 16) as u16) as i16).clamp(0, 719);
                        if let Some((x, y)) = remote_input::map_pointer(x, y, 0, 0, 1280, 720) {
                            queue_input(ControlMessage::Input(InputEvent::Move { x, y }));
                        }
                        let _ = SetFocus(Some(window));
                        SetCapture(window);
                        Some(InputEvent::Button {
                            button: if message == WM_LBUTTONDOWN {
                                Button::Left
                            } else if message == WM_RBUTTONDOWN {
                                Button::Right
                            } else {
                                Button::Middle
                            },
                            down: true,
                        })
                    }
                    WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP => {
                        let _ = ReleaseCapture();
                        Some(InputEvent::Button {
                            button: if message == WM_LBUTTONUP {
                                Button::Left
                            } else if message == WM_RBUTTONUP {
                                Button::Right
                            } else {
                                Button::Middle
                            },
                            down: false,
                        })
                    }
                    WM_MOUSEWHEEL => Some(InputEvent::Wheel {
                        delta: ((wparam.0 >> 16) as u16) as i16,
                    }),
                    WM_KEYDOWN | WM_SYSKEYDOWN | WM_KEYUP | WM_SYSKEYUP => Some(InputEvent::Key {
                        scan_code: ((lparam.0 >> 16) & 0xff) as u16,
                        extended: lparam.0 & (1 << 24) != 0,
                        down: matches!(message, WM_KEYDOWN | WM_SYSKEYDOWN),
                    }),
                    _ => None,
                };
                if let Some(input) = input {
                    queue_input(ControlMessage::Input(input));
                    return LRESULT(0);
                }
            }
        }
        match message {
            WM_CLOSE => {
                let _ = DestroyWindow(window);
                LRESULT(0)
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(window, message, wparam, lparam),
        }
    }
}

struct Window {
    handle: HWND,
    overlay: HWND,
    video: HWND,
}
impl Window {
    fn open() -> Result<Self> {
        // SAFETY: Static class strings and the callback remain live through this window.
        unsafe {
            let instance = GetModuleHandleW(None)?;
            let class = WNDCLASSW {
                hInstance: instance.into(),
                lpszClassName: w!("GuideBotViewer"),
                lpfnWndProc: Some(procedure),
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                ..Default::default()
            };
            if RegisterClassW(&class) == 0 {
                return Err(windows::core::Error::from_thread());
            }
            let style = WS_OVERLAPPED
                | WS_CAPTION
                | WS_SYSMENU
                | WS_MINIMIZEBOX
                | WS_VISIBLE
                | WS_CLIPCHILDREN;
            let mut bounds = windows::Win32::Foundation::RECT {
                left: 0,
                top: 0,
                right: 1280,
                bottom: 980,
            };
            AdjustWindowRectEx(&mut bounds, style, false, WINDOW_EX_STYLE(0))?;
            let handle = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class.lpszClassName,
                w!("Guide Bot Viewer — Waiting for host approval"),
                style,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                bounds.right - bounds.left,
                bounds.bottom - bounds.top,
                None,
                None,
                Some(instance.into()),
                None,
            )?;
            let overlay = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!("Authenticated. Waiting for host approval and the first video frame."),
                WS_CHILD | WS_VISIBLE,
                12,
                10,
                1240,
                58,
                Some(handle),
                None,
                Some(instance.into()),
                None,
            )?;
            let video = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class.lpszClassName,
                w!(""),
                WS_CHILD | WS_VISIBLE | WS_TABSTOP,
                0,
                60,
                1280,
                720,
                Some(handle),
                None,
                Some(instance.into()),
                None,
            )?;
            VIDEO_WINDOW.with(|window| window.set(video));
            Ok(Self {
                handle,
                overlay,
                video,
            })
        }
    }
    fn active(&self) -> bool {
        // SAFETY: Message dispatch and HWND checks occur on the creating thread.
        unsafe {
            let mut message = MSG::default();
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                if message.message == WM_QUIT {
                    return false;
                }
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
            IsWindow(Some(self.handle)).as_bool()
        }
    }
    fn text(&self, text: &str) {
        let text: Vec<_> = text.encode_utf16().chain(Some(0)).collect();
        // SAFETY: The UTF-16 buffer is terminated and both HWNDs are live.
        unsafe {
            let _ = SetWindowTextW(self.overlay, PCWSTR(text.as_ptr()));
            let _ = SetWindowTextW(self.handle, PCWSTR(text.as_ptr()));
        }
    }
}
impl Drop for Window {
    fn drop(&mut self) {
        // SAFETY: The window is destroyed on the creating thread if still live.
        unsafe {
            if IsWindow(Some(self.handle)).as_bool() {
                let _ = DestroyWindow(self.handle);
            }
        }
    }
}

pub fn run() -> std::result::Result<(), Box<dyn Error>> {
    let args: Vec<_> = std::env::args().collect();
    if args.iter().any(|arg| arg == "--self-test") {
        return self_test();
    }
    let seconds = args
        .iter()
        .position(|arg| arg == "--seconds")
        .and_then(|index| args.get(index + 1))
        .map(|value| value.parse::<u64>())
        .transpose()?
        .unwrap_or(1800)
        .clamp(1, 1800);
    let runtime = tokio::runtime::Runtime::new()?;
    let (session, business_guard, expected_permission, session_duration) =
        if crate::business::enabled(&args) {
            let connection = crate::business::connect(&runtime, Role::Initiator, |_, _| None)?;
            (
                connection.session,
                Some(connection.guard),
                Some(connection.permission),
                connection.remaining.min(Duration::from_secs(seconds)),
            )
        } else {
            if !cfg!(feature = "development-pairing") {
                return Err("Direct pairing is available only in development builds. Open Viewer from the business portal or use --business HTTPS_ORIGIN.".into());
            }
            let address = args.iter().position(|arg| arg == "--connect").and_then(|index| args.get(index + 1))
        .ok_or("Usage: remote-viewer --connect HOST:9800 [--seconds 30]. Set GUIDE_BOT_SESSION_KEY or enter it at the prompt.")?.clone();
            let key = match std::env::var("GUIDE_BOT_SESSION_KEY") {
                Ok(value) => value,
                Err(_) => {
                    println!("Enter the host's one-time session key:");
                    let mut value = String::new();
                    io::stdin().read_line(&mut value)?;
                    value.trim().to_owned()
                }
            };
            if key.len() != 64 || !key.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return Err("session key must contain 64 hexadecimal characters".into());
            }
            let mut key_bytes = [0; 32];
            for (index, byte) in key_bytes.iter_mut().enumerate() {
                *byte = u8::from_str_radix(&key[index * 2..index * 2 + 2], 16)?;
            }
            let socket = runtime.block_on(async {
                let peer: std::net::SocketAddr = address.parse()?;
                let socket = UdpSocket::bind(if peer.is_ipv4() {
                    "0.0.0.0:0"
                } else {
                    "[::]:0"
                })
                .await?;
                socket.connect(peer).await?;
                Ok::<_, Box<dyn Error>>(socket)
            })?;
            let session = runtime.block_on(handshake(
                crate::business::MediaPath::Direct(socket),
                Role::Initiator,
                &SessionKey::from_bytes(key_bytes),
            ))?;
            (session, None, None, Duration::from_secs(seconds))
        };
    let (_sender, mut receiver) = session.split();
    let (controls, inbox) =
        ControlConnection::start_datagram(_sender.control_sender(), runtime.handle());
    let audio_sender = _sender.audio_sender();
    let audio_input: Arc<Mutex<Option<mpsc::SyncSender<IncomingAudio>>>> =
        Arc::new(Mutex::new(None));
    let receiver_audio = audio_input.clone();
    let (frames_tx, frames_rx) = mpsc::sync_channel(2);
    let receiver_task = runtime.spawn(async move {
        loop {
            match receiver.next_event().await {
                Ok(Event::Control(message)) => {
                    if !inbox.deliver(message) {
                        break;
                    }
                }
                Ok(Event::Video(frame)) => match frames_tx.try_send(frame) {
                    Ok(()) => {}
                    Err(mpsc::TrySendError::Full(_)) => {
                        let _ = receiver.request_keyframe().await;
                    }
                    Err(mpsc::TrySendError::Disconnected(_)) => break,
                },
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
                Ok(_) => {}
                Err(_) => break,
            }
        }
        inbox.closed();
    });
    let _mf = MediaFoundation::start()?;
    let window = Window::open()?;
    let mut panel = Panel::open(window.handle, 780, 1280)?;
    panel.volumes().set_microphone_muted(true);
    let mut files = session_logic::files()?;
    let mut voice = None;
    let mut audio_attempted = false;
    let mut audio_failure_reported = false;
    let mut approved = false;
    let mut audio_enabled = false;
    let mut deadline = Instant::now() + session_duration;
    let mut video = None;
    let mut rendered = 0u64;
    let mut last_frame = Instant::now();
    let mut recover = false;
    let mut previous_id = None;
    'session: while window.active()
        && Instant::now() < deadline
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
        while let Ok(message) = controls.incoming.try_recv() {
            match message {
                ControlMessage::SessionReady {
                    permission,
                    audio,
                    expires_unix_ms,
                } => {
                    if expected_permission.is_some_and(|expected| expected != permission) {
                        return Err(
                            "host permission differs from the approved business session".into()
                        );
                    }
                    approved = true;
                    audio_enabled = audio && !args.iter().any(|arg| arg == "--no-audio");
                    CONTROL_ALLOWED.with(|allowed| allowed.set(permission == Permission::Control));
                    panel.enable(permission == Permission::Control);
                    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as u64;
                    if business_guard.is_none() {
                        deadline = deadline.min(
                            Instant::now()
                                + Duration::from_millis(
                                    expires_unix_ms.saturating_sub(now).min(1_800_000),
                                ),
                        );
                    }
                    panel.log(if permission == Permission::Control {
                        "Host approved keyboard and mouse control."
                    } else {
                        "Host approved a view-only session."
                    });
                }
                ControlMessage::SessionEnd => break 'session,
                message => session_logic::receive(&mut panel, &controls, &mut files, message)?,
            }
        }
        while let Some(message) = INPUT_QUEUE.with(|queue| queue.borrow_mut().pop_front()) {
            controls.queue(message)?;
        }
        session_logic::tick(&mut panel, &controls, &mut files)?;
        let frame = match frames_rx.try_recv() {
            Ok(frame) => frame,
            Err(mpsc::TryRecvError::Disconnected) => break,
            Err(mpsc::TryRecvError::Empty) => {
                if last_frame.elapsed() > Duration::from_secs(70) {
                    return Err("no video received before session timeout".into());
                }
                std::thread::sleep(Duration::from_millis(2));
                continue;
            }
        };
        last_frame = Instant::now();
        let Some((metadata, payload)) = VideoMetadata::parse(&frame.data) else {
            continue;
        };
        if approved && audio_enabled && !audio_attempted {
            audio_attempted = true;
            match VoiceSession::start(
                audio_sender.clone(),
                runtime.handle().clone(),
                panel.volumes(),
            ) {
                Ok(session) => {
                    panel.audio_available(true, session.system_audio);
                    *audio_input.lock().unwrap() = Some(session.incoming.clone());
                    voice = Some(session);
                    panel.log("Your microphone is muted. Click Microphone to talk.");
                    panel.log(
                        if voice.as_ref().is_some_and(|session| session.system_audio) {
                            "Two-way voice and process-excluded system audio started."
                        } else {
                            "Two-way voice started. Process-excluded system audio is unavailable."
                        },
                    );
                }
                Err(error) => panel.log(&format!("Audio unavailable: {error}")),
            }
        }
        if video
            .as_ref()
            .is_some_and(|(_, _, dimensions)| *dimensions != (metadata.width, metadata.height))
        {
            if !frame.keyframe {
                continue;
            }
            // Release the old swapchain before creating another for this window.
            video = None;
            previous_id = None;
            recover = false;
        }
        if video.is_none() {
            if !frame.keyframe {
                continue;
            }
            let presenter =
                Presenter::open(window.video, metadata.width.into(), metadata.height.into())?;
            let decoder = Decoder::open(
                presenter.device(),
                metadata.width.into(),
                metadata.height.into(),
            )?;
            video = Some((presenter, decoder, (metadata.width, metadata.height)));
        }
        let (presenter, decoder, _) = video.as_mut().expect("initialized renderer");
        if previous_id.is_some_and(|previous| frame.id != previous + 1) {
            recover = true;
        }
        if recover && !frame.keyframe {
            continue;
        }
        if recover {
            *decoder = Decoder::open(
                presenter.device(),
                metadata.width.into(),
                metadata.height.into(),
            )?;
        }
        let decode_start = Instant::now();
        if decoder
            .submit(payload, (frame.id * 10_000_000 / 60) as i64)
            .is_err()
        {
            recover = true;
            continue;
        }
        previous_id = Some(frame.id);
        let decoded = match decoder.receive() {
            Ok(decoded) => decoded,
            Err(error) => {
                eprintln!("Decode error: {error}");
                recover = true;
                continue;
            }
        };
        if let Some(sample) = decoded {
            recover = false;
            let decode_ms = decode_start.elapsed().as_secs_f64() * 1000.0;
            let render_start = Instant::now();
            presenter.present(&sample)?;
            let render_ms = render_start.elapsed().as_secs_f64() * 1000.0;
            tracing::trace!(frame = frame.id, decode_ms, render_ms, "viewer pipeline");
            rendered += 1;
            let host_ms = (u64::from(metadata.capture_us)
                + u64::from(metadata.scale_us)
                + u64::from(metadata.encode_us)) as f64
                / 1000.0;
            let notice = if metadata.protected {
                "Protected content can't be shared."
            } else {
                ""
            };
            if DEBUG_OVERLAY.with(Cell::get) {
                window.text(&format!("Guide Bot | Frame {rendered} | Host {host_ms:.1} ms | Decode {decode_ms:.1} ms | Present {render_ms:.1} ms | F12: metrics\n{notice}"));
            } else {
                window.text(&format!("Guide Bot | F12: metrics\n{notice}"));
            }
        }
    }
    CONTROL_ALLOWED.with(|allowed| allowed.set(false));
    let _ = controls.queue(ControlMessage::ReleaseAll);
    drop(voice);
    let _ = runtime.block_on(controls.finish());
    receiver_task.abort();
    println!("Viewer ended. Presented {rendered} video frames.");
    if rendered == 0 {
        return Err("viewer ended without presenting a video frame".into());
    }
    Ok(())
}

/// Local diagnostic with no remote session or input injection.
fn self_test() -> std::result::Result<(), Box<dyn Error>> {
    use remote_capture::{Desktop, Scaler, VideoMode};
    use remote_encode::{EncoderBackend, FrameEncoder, H264Config};
    let mf = MediaFoundation::start()?;
    let desktop = Desktop::open(0)?;
    let devices = mf.hardware_encoders(&desktop).unwrap_or_default();
    let mut encoder = if std::env::args().any(|arg| arg == "--software") {
        EncoderBackend::software(&desktop, H264Config::for_mode(VideoMode::Hd30).bitrate)?
    } else {
        EncoderBackend::open(
            &devices,
            &desktop,
            VideoMode::Hd60,
            H264Config::for_mode(VideoMode::Hd60).bitrate,
        )?
    };
    let mode = encoder.mode();
    println!("Local diagnostic encoder: {}", encoder.name());
    let mut scaler = Scaler::open(&desktop, mode)?;
    let window = Window::open()?;
    let mut presenter = Presenter::open(window.video, 1280, 720)?;
    let mut decoder = Decoder::open(presenter.device(), 1280, 720)?;
    let start = Instant::now();
    let mut presented = 0;
    let mut encoded = Vec::with_capacity(remote_transport::MAX_FRAME);
    while start.elapsed() < Duration::from_secs(5) && window.active() {
        let Some(frame) = desktop.acquire(100)? else {
            continue;
        };
        let nv12 = scaler.scale(&frame)?;
        encoded.clear();
        encoder.encode_into(&nv12, &mut encoded, remote_transport::MAX_FRAME)?;
        decoder.submit(&encoded, presented * 10_000_000 / i64::from(mode.fps()))?;
        while let Some(sample) = decoder.receive()? {
            presenter.present(&sample)?;
            presented += 1;
            window.text(&format!(
                "Guide Bot local GPU pipeline self-test | {presented} frames presented"
            ));
        }
    }
    if presented == 0 {
        return Err("local pipeline produced no rendered video".into());
    }
    println!("Local capture -> H.264 -> D3D11 decode -> flip-model presentation passed ({presented} frames).");
    Ok(())
}
