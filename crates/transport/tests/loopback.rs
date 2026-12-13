use remote_transport::{handshake, Event, Role, SessionKey, MAX_DATAGRAM};
use std::{
    io,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::{
    net::UdpSocket,
    task::JoinHandle,
    time::{self, Instant},
};

const FRAMES: usize = 40;
const NETWORK: Duration = Duration::from_millis(12);
const KEY: [u8; 32] = [7; 32];

#[derive(Clone, Copy)]
enum Impair {
    None,
    LossAndDelay,
    LoseFirstVideo,
    LoseReplies,
}

async fn socket() -> UdpSocket {
    UdpSocket::bind("127.0.0.1:0").await.unwrap()
}

struct Proxy {
    tasks: [JoinHandle<io::Result<()>>; 2],
    lost: Arc<AtomicUsize>,
}

impl Drop for Proxy {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

async fn network(outbound: Impair, inbound: Impair) -> (UdpSocket, UdpSocket, Proxy) {
    let a = socket().await;
    let b = socket().await;
    let left = Arc::new(socket().await);
    let right = Arc::new(socket().await);
    a.connect(left.local_addr().unwrap()).await.unwrap();
    left.connect(a.local_addr().unwrap()).await.unwrap();
    b.connect(right.local_addr().unwrap()).await.unwrap();
    right.connect(b.local_addr().unwrap()).await.unwrap();
    let lost = Arc::new(AtomicUsize::new(0));
    let tasks = [
        tokio::spawn(forward(left.clone(), right.clone(), outbound, lost.clone())),
        tokio::spawn(forward(right, left, inbound, lost.clone())),
    ];
    (a, b, Proxy { tasks, lost })
}

async fn forward(
    from: Arc<UdpSocket>,
    to: Arc<UdpSocket>,
    impairment: Impair,
    lost: Arc<AtomicUsize>,
) -> io::Result<()> {
    let mut wire = [0; MAX_DATAGRAM + 1];
    let mut packet_index = 0usize;
    let mut video_index = 0usize;
    loop {
        let size = from.recv(&mut wire).await?;
        packet_index += 1;
        let protected = wire[0] == 3;
        if protected {
            video_index += 1;
        }
        let drop = match impairment {
            Impair::None => false,
            Impair::LossAndDelay => {
                packet_index == 1 || (protected && video_index.is_multiple_of(7))
            }
            Impair::LoseFirstVideo => protected && video_index <= 3,
            Impair::LoseReplies => packet_index == 1,
        };
        if drop {
            if protected {
                lost.fetch_add(1, Ordering::Relaxed);
            }
            continue;
        }
        if matches!(impairment, Impair::LossAndDelay) {
            let packet = wire[..size].to_vec();
            let to = to.clone();
            let at = Instant::now() + NETWORK + Duration::from_millis((packet_index % 3) as u64);
            tokio::spawn(async move {
                time::sleep_until(at).await;
                let _ = to.send(&packet).await;
            });
        } else {
            to.send(&wire[..size]).await?;
        }
    }
}

async fn run(impaired: bool) -> (Vec<f64>, usize) {
    let outbound = if impaired {
        Impair::LossAndDelay
    } else {
        Impair::None
    };
    let inbound = if impaired {
        Impair::LoseReplies
    } else {
        Impair::None
    };
    let (a, b, proxy) = network(outbound, inbound).await;
    let key = SessionKey::from_bytes(KEY);
    let metrics = time::timeout(Duration::from_secs(8), async {
        let (a, b) = tokio::join!(
            handshake(a, Role::Initiator, &key),
            handshake(b, Role::Responder, &key)
        );
        let (mut sender, _feedback) = a.unwrap().split();
        let (_sender, mut receiver) = b.unwrap().split();
        let (times, mut starts) = tokio::sync::mpsc::channel(FRAMES);
        let emit = async {
            let mut tick = time::interval(Duration::from_micros(16_667));
            tick.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
            for id in 0..FRAMES {
                tick.tick().await;
                let data = vec![id as u8; 5500];
                times.send(Instant::now()).await.unwrap();
                sender.send_frame(&data, id == 0).await.unwrap();
            }
        };
        let collect = async {
            let mut latency = Vec::with_capacity(FRAMES);
            for id in 0..FRAMES {
                let Event::Video(frame) = receiver.next_event().await.unwrap() else {
                    panic!("expected video");
                };
                let received = Instant::now();
                let sent = starts.recv().await.unwrap();
                assert_eq!(frame.id, id as u64);
                assert_eq!(frame.keyframe, id == 0);
                assert!(
                    frame.data.len() == 5500 && frame.data.iter().all(|&value| value == id as u8)
                );
                latency.push(received.duration_since(sent).as_secs_f64() * 1000.0);
            }
            latency
        };
        tokio::join!(emit, collect).1
    })
    .await
    .expect("loopback handshake and frames completed");
    (metrics, proxy.lost.load(Ordering::Relaxed))
}

fn percentile(samples: &[f64], percent: usize) -> f64 {
    let mut sorted = samples.to_vec();
    sorted.sort_unstable_by(f64::total_cmp);
    sorted[(sorted.len() * percent).div_ceil(100) - 1]
}

#[tokio::test]
async fn paced_video_survives_loss_and_measures_latency() {
    let (baseline, _) = run(false).await;
    let (impaired, losses) = run(true).await;
    assert!(losses >= 30);
    let p50_clean = percentile(&baseline, 50);
    let p95_clean = percentile(&baseline, 95);
    let p50_impaired = percentile(&impaired, 50);
    let p95_impaired = percentile(&impaired, 95);
    let network = NETWORK.as_secs_f64() * 1000.0;
    println!("{FRAMES}/{FRAMES} frames; {losses} media UDP datagrams dropped");
    println!("baseline p50/p95 {p50_clean:.2}/{p95_clean:.2} ms; impaired {p50_impaired:.2}/{p95_impaired:.2} ms");
    println!("added vs baseline p50/p95 {:.2}/{:.2} ms; impaired minus {network:.0} ms fixed delay {:.2}/{:.2} ms",
        p50_impaired - p50_clean, p95_impaired - p95_clean, p50_impaired - network, p95_impaired - network);
    assert!(p50_impaired >= network);
}

#[tokio::test]
async fn unrecoverable_frame_requests_keyframe_and_reduces_bitrate() {
    let (a, b, _proxy) = network(Impair::LoseFirstVideo, Impair::None).await;
    let key = SessionKey::from_bytes(KEY);
    let (a, b) = tokio::join!(
        handshake(a, Role::Initiator, &key),
        handshake(b, Role::Responder, &key)
    );
    let (mut sender, mut feedback) = a.unwrap().split();
    let (_, mut receiver) = b.unwrap().split();
    let initial = sender.target_bitrate();
    let receiver = tokio::spawn(async move { receiver.next_event().await.unwrap() });
    time::timeout(Duration::from_secs(5), async {
        sender.send_frame(&[10; 5500], true).await.unwrap();
        sender.send_frame(&[11; 5500], false).await.unwrap();
        assert_eq!(feedback.next_event().await.unwrap(), Event::KeyframeRequested);
        assert_eq!(feedback.next_event().await.unwrap(), Event::BitrateChanged(initial * 4 / 5));
        assert_eq!(sender.target_bitrate(), initial * 4 / 5);
        sender.send_frame(&[12; 5500], true).await.unwrap();
        assert!(matches!(receiver.await.unwrap(), Event::Video(frame) if frame.id == 2 && frame.keyframe));
    }).await.expect("loss feedback and fresh keyframe");
}
#[tokio::test]
async fn reliable_controls_survive_loss_and_remain_ordered() {
    use remote_common::control::ControlMessage;
    use remote_transport::control::ControlConnection;
    let (a, b, proxy) = network(Impair::LossAndDelay, Impair::LossAndDelay).await;
    time::timeout(Duration::from_secs(12), async {
        let key = SessionKey::from_bytes(KEY);
        let (a, b) = tokio::join!(
            handshake(a, Role::Initiator, &key),
            handshake(b, Role::Responder, &key)
        );
        let (sender_a, mut receiver_a) = a.unwrap().split();
        let (sender_b, mut receiver_b) = b.unwrap().split();
        let (a, inbox_a) = ControlConnection::start_datagram(
            sender_a.control_sender(),
            &tokio::runtime::Handle::current(),
        );
        let (b, inbox_b) = ControlConnection::start_datagram(
            sender_b.control_sender(),
            &tokio::runtime::Handle::current(),
        );
        let pump_a = tokio::spawn(async move {
            while let Ok(event) = receiver_a.next_event().await {
                if let Event::Control(message) = event {
                    assert!(inbox_a.deliver(message));
                }
            }
        });
        let pump_b = tokio::spawn(async move {
            while let Ok(event) = receiver_b.next_event().await {
                if let Event::Control(message) = event {
                    assert!(inbox_b.deliver(message));
                }
            }
        });
        for index in 0..20 {
            a.queue(ControlMessage::Chat(format!(
                "{index}:{}",
                "a".repeat(4000)
            )))
            .unwrap();
            b.queue(ControlMessage::Chat(format!(
                "{index}:{}",
                "b".repeat(4000)
            )))
            .unwrap();
        }
        for index in 0..20 {
            for (connection, letter) in [(&a, "b"), (&b, "a")] {
                let message = loop {
                    if let Ok(message) = connection.incoming.try_recv() {
                        break message;
                    }
                    assert!(connection.active());
                    time::sleep(Duration::from_millis(2)).await;
                };
                assert_eq!(
                    message,
                    ControlMessage::Chat(format!("{index}:{}", letter.repeat(4000)))
                );
            }
        }
        assert!(proxy.lost.load(Ordering::Relaxed) > 0);
        a.queue(ControlMessage::ReleaseAll).unwrap();
        a.finish().await.unwrap();
        for expected in [ControlMessage::ReleaseAll, ControlMessage::SessionEnd] {
            let received = loop {
                if let Ok(message) = b.incoming.try_recv() {
                    break message;
                }
                time::sleep(Duration::from_millis(2)).await;
            };
            assert_eq!(received, expected);
        }
        pump_a.abort();
        pump_b.abort();
    })
    .await
    .expect("bidirectional reliable control survived loss");
}
#[tokio::test]
async fn canceled_reliable_record_requires_reconnect() {
    use remote_common::control::ControlMessage;
    let (a, b, _proxy) = network(Impair::None, Impair::None).await;
    let key = SessionKey::from_bytes(KEY);
    let (a, b) = tokio::join!(
        handshake(a, Role::Initiator, &key),
        handshake(b, Role::Responder, &key)
    );
    let (sender, _receiver) = a.unwrap().split();
    let _peer = b.unwrap();
    let control = sender.control_sender();
    drop(
        control
            .prepare(&ControlMessage::Chat("canceled".into()))
            .unwrap(),
    );
    assert!(control.prepare(&ControlMessage::ReleaseAll).is_err());
}
