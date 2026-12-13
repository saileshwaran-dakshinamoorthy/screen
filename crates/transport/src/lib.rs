//! Authenticated, paced video datagrams. Signaling supplies a fresh shared PSK.

pub mod control;
mod reliable;
pub use reliable::ReliableSender;
mod fec;
mod secure;

use fec::{Assembler, Fragment, Recover};
use secure::Link;
pub use secure::{handshake, Datagram, Role, SessionKey};
use std::{
    future::Future,
    io,
    sync::{atomic::Ordering, Arc},
    time::Duration,
};
use tokio::time::{self, Instant};

pub const MAX_DATAGRAM: usize = 1200;
const UDP_RECEIVE: usize = 65_536;
pub const MAX_FRAME: usize = 512 * 1024;
const MIN_BITRATE: u32 = 300_000;
const MAX_BITRATE: u32 = 20_000_000;
const INITIAL_BITRATE: u32 = 4_000_000;
const KEYFRAME_INTERVAL: Duration = Duration::from_millis(200);
const REPORT_INTERVAL: Duration = Duration::from_millis(250);
const PACING_BURST_BYTES: u64 = 10 * (MAX_DATAGRAM as u64 + 48);
const KEYFRAME: u8 = 2;
const REPORT: u8 = 3;
const AUDIO: u8 = 5;

pub struct AudioSender<D> {
    link: Arc<Link<D>>,
}
impl<D> Clone for AudioSender<D> {
    fn clone(&self) -> Self {
        Self {
            link: self.link.clone(),
        }
    }
}
impl<D: Datagram> AudioSender<D> {
    pub async fn send(&self, stream: u8, sequence: u64, packet: &[u8]) -> io::Result<()> {
        if !matches!(stream, 1 | 2) || packet.is_empty() || packet.len() > 1100 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid audio packet",
            ));
        }
        let mut payload = [0; 1110];
        payload[0] = AUDIO;
        payload[1] = stream;
        payload[2..10].copy_from_slice(&sequence.to_be_bytes());
        payload[10..10 + packet.len()].copy_from_slice(packet);
        self.link.send(&payload[..10 + packet.len()]).await
    }
}

pub struct Session<D> {
    link: Arc<Link<D>>,
    first: Option<Vec<u8>>,
}

pub struct Sender<D> {
    link: Arc<Link<D>>,
    next_id: u64,
    next_packet: Instant,
    fec: fec::Packetizer,
}

pub struct Receiver<D> {
    link: Arc<Link<D>>,
    frames: Assembler,
    last_key_request: Option<Instant>,
    last_peer_key_request: Option<Instant>,
    last_peer_report: Option<Instant>,
    wire: Vec<u8>,
    first: Option<Vec<u8>>,
    next_report: Instant,
    received: u32,
    dropped: u32,
    controller: BitrateController,
    reliable: reliable::RxState,
}

#[derive(Debug, PartialEq, Eq)]
pub struct VideoFrame {
    pub id: u64,
    pub keyframe: bool,
    pub data: Vec<u8>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Event {
    Video(VideoFrame),
    KeyframeRequested,
    BitrateChanged(u32),
    Audio {
        stream: u8,
        sequence: u64,
        packet: Vec<u8>,
    },
    Control(remote_common::control::ControlMessage),
}

impl<D: Datagram> Session<D> {
    pub fn set_initial_bitrate(&self, bitrate: u32) -> io::Result<()> {
        if !(MIN_BITRATE..=MAX_BITRATE).contains(&bitrate) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "initial bitrate is outside supported bounds",
            ));
        }
        self.link.bitrate.store(bitrate, Ordering::Relaxed);
        Ok(())
    }

    pub fn split(self) -> (Sender<D>, Receiver<D>) {
        let target = self.link.bitrate.load(Ordering::Relaxed);
        (
            Sender {
                link: self.link.clone(),
                next_id: 0,
                next_packet: Instant::now(),
                fec: fec::Packetizer::new(),
            },
            Receiver {
                link: self.link,
                frames: Assembler::new(),
                last_key_request: None,
                last_peer_key_request: None,
                last_peer_report: None,
                wire: vec![0; UDP_RECEIVE],
                first: self.first,
                next_report: Instant::now() + REPORT_INTERVAL,
                received: 0,
                dropped: 0,
                controller: BitrateController {
                    target,
                    good_reports: 0,
                },
                reliable: reliable::RxState::new(),
            },
        )
    }
}

impl<D: Datagram> Sender<D> {
    pub fn control_sender(&self) -> ReliableSender<D> {
        ReliableSender::new(self.link.clone())
    }
    pub fn audio_sender(&self) -> AudioSender<D> {
        AudioSender {
            link: self.link.clone(),
        }
    }
    pub fn target_bitrate(&self) -> u32 {
        self.link.bitrate.load(Ordering::Relaxed)
    }

    /// Submit a complete encoded access unit. Start the stream with a keyframe.
    /// One call in flight per stream keeps the send queue bounded.
    pub async fn send_frame(&mut self, bytes: &[u8], keyframe: bool) -> io::Result<()> {
        if bytes.is_empty() || bytes.len() > MAX_FRAME {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid frame size",
            ));
        }
        let id = self.next_id;
        self.next_id = id
            .checked_add(1)
            .ok_or_else(|| io::Error::other("frame sequence exhausted"))?;
        let link = &self.link;
        let next_packet = &mut self.next_packet;
        let mut packetizer = self.fec.frame(id, keyframe, bytes);
        while let Some(packet) = packetizer.next_packet()? {
            let now = Instant::now();
            let wire_rate = u64::from(link.bitrate.load(Ordering::Relaxed)) * 3 / 2;
            let burst =
                Duration::from_nanos((PACING_BURST_BYTES * 8_000_000_000).div_ceil(wire_rate));
            // One FEC group's burst budget avoids a timer wake for each shard.
            let ahead = next_packet.saturating_duration_since(now);
            if ahead > burst {
                time::sleep_until(now + (ahead - burst)).await;
            }
            link.send(packet).await?;
            let cost =
                ((packet.len() + secure::OVERHEAD + 48) as u64 * 8_000_000_000).div_ceil(wire_rate);
            *next_packet = (*next_packet).max(now) + Duration::from_nanos(cost);
        }
        Ok(())
    }
}

impl<D: Datagram> Receiver<D> {
    pub async fn request_keyframe(&mut self) -> io::Result<()> {
        let now = Instant::now();
        if self
            .last_key_request
            .is_none_or(|sent| now.duration_since(sent) >= KEYFRAME_INTERVAL)
        {
            self.link.send(&[KEYFRAME]).await?;
            self.last_key_request = Some(now);
        }
        Ok(())
    }

    /// Drive this on both peers, including a peer that only sends video.
    pub async fn next_event(&mut self) -> io::Result<Event> {
        let mut plain = [0; MAX_DATAGRAM];
        loop {
            if self.link.reliable.broken.load(Ordering::Relaxed) {
                return Err(io::Error::other("reliable control channel closed"));
            }
            if let Some(message) = self.reliable.ready()? {
                return Ok(Event::Control(message));
            }
            let now = Instant::now();
            let expired = self.frames.expire(now);
            if expired != 0 {
                self.dropped = self.dropped.saturating_add(expired);
                self.request_keyframe().await?;
            }
            if now >= self.next_report {
                self.next_report = now + REPORT_INTERVAL;
                if self.received != 0 || self.dropped != 0 {
                    let mut report = [REPORT; 9];
                    report[1..5].copy_from_slice(&self.received.to_be_bytes());
                    report[5..9].copy_from_slice(&self.dropped.to_be_bytes());
                    self.link.send(&report).await?;
                    self.received = 0;
                    self.dropped = 0;
                }
            }
            let deadline = self
                .next_report
                .min(self.frames.deadline().unwrap_or(self.next_report));
            let size = if let Some(first) = self.first.take() {
                self.wire[..first.len()].copy_from_slice(&first);
                first.len()
            } else {
                match time::timeout_at(deadline, self.link.io.recv_datagram(&mut self.wire)).await {
                    Ok(result) => result?,
                    Err(_) => continue,
                }
            };
            if size > MAX_DATAGRAM {
                continue;
            }
            let now = Instant::now();
            let Some(length) = self.link.open(&self.wire[..size], &mut plain) else {
                continue;
            };
            let data = &plain[..length];
            match data {
                [reliable::ACK, rest @ ..] if rest.len() == 9 => {
                    let sequence = u64::from_be_bytes(
                        rest[..8]
                            .try_into()
                            .expect("bounded control acknowledgement"),
                    );
                    self.link.reliable.acknowledge(sequence, rest[8]);
                }
                [reliable::DATA, ..] => {
                    if let Some(ack) = self.reliable.insert(data)? {
                        self.link.send(&ack).await?;
                    }
                }
                [AUDIO, stream @ (1 | 2), rest @ ..] if (9..=1108).contains(&rest.len()) => {
                    let sequence =
                        u64::from_be_bytes(rest[..8].try_into().expect("validated audio header"));
                    return Ok(Event::Audio {
                        stream: *stream,
                        sequence,
                        packet: rest[8..].to_vec(),
                    });
                }
                [KEYFRAME] => {
                    if self
                        .last_peer_key_request
                        .is_none_or(|request| now.duration_since(request) >= KEYFRAME_INTERVAL)
                    {
                        self.last_peer_key_request = Some(now);
                        return Ok(Event::KeyframeRequested);
                    }
                }
                [REPORT, good @ .., a, b, c, d] if good.len() == 4 => {
                    if self
                        .last_peer_report
                        .is_some_and(|report| now.duration_since(report) < REPORT_INTERVAL / 2)
                    {
                        continue;
                    }
                    self.last_peer_report = Some(now);
                    let received = u32::from_be_bytes(good.try_into().expect("four bytes"));
                    let dropped = u32::from_be_bytes([*a, *b, *c, *d]);
                    if let Some(rate) = self.controller.update(received, dropped) {
                        self.link.bitrate.store(rate, Ordering::Relaxed);
                        return Ok(Event::BitrateChanged(rate));
                    }
                }
                _ => {
                    let Some(fragment) = Fragment::parse(data) else {
                        continue;
                    };
                    match self.frames.insert(fragment, now) {
                        Recover::Frame(frame, skipped) => {
                            self.dropped = self.dropped.saturating_add(skipped);
                            self.received = self.received.saturating_add(1);
                            return Ok(Event::Video(frame));
                        }
                        Recover::Gap(skipped) => {
                            self.dropped = self.dropped.saturating_add(skipped);
                            self.request_keyframe().await?;
                        }
                        Recover::Pending => {}
                    }
                }
            }
        }
    }
}

pub struct BitrateController {
    target: u32,
    good_reports: u8,
}

impl Default for BitrateController {
    fn default() -> Self {
        Self {
            target: INITIAL_BITRATE,
            good_reports: 0,
        }
    }
}

impl BitrateController {
    pub fn update(&mut self, received: u32, dropped: u32) -> Option<u32> {
        let total = u64::from(received) + u64::from(dropped);
        if total == 0 {
            return None;
        }
        let old = self.target;
        if u64::from(dropped) * 20 >= total {
            self.target = (self.target * 4 / 5).max(MIN_BITRATE);
            self.good_reports = 0;
        } else if dropped == 0 && received >= 3 {
            self.good_reports += 1;
            if self.good_reports >= 4 {
                self.target = (self.target + self.target / 20).min(MAX_BITRATE);
                self.good_reports = 0;
            }
        } else {
            self.good_reports = 0;
        }
        (old != self.target).then_some(self.target)
    }
}

impl Datagram for tokio::net::UdpSocket {
    async fn send_datagram(&self, packet: &[u8]) -> io::Result<()> {
        if self.send(packet).await? != packet.len() {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "partial UDP datagram",
            ));
        }
        Ok(())
    }

    fn recv_datagram(&self, packet: &mut [u8]) -> impl Future<Output = io::Result<usize>> + Send {
        self.recv(packet)
    }
}
