use crate::{secure::Link, Datagram};
use remote_common::control::ControlMessage;
use std::{
    collections::BTreeMap,
    io,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tokio::{
    sync::Notify,
    time::{self, Instant},
};

pub(crate) const DATA: u8 = 6;
pub(crate) const ACK: u8 = 7;
const SHARD: usize = 1100;
const HEADER: usize = 13;
const WINDOW: u64 = 32;
const MAX_RECORD: usize = 65_535;
const RETRY: Duration = Duration::from_millis(50);
const DEADLINE: Duration = Duration::from_secs(10);

pub(crate) struct TxState {
    next: AtomicU64,
    acknowledgements: Mutex<BTreeMap<u64, u64>>,
    changed: Notify,
    pub broken: AtomicBool,
}
impl TxState {
    pub fn new() -> Self {
        Self {
            next: AtomicU64::new(0),
            acknowledgements: Mutex::new(BTreeMap::new()),
            changed: Notify::new(),
            broken: AtomicBool::new(false),
        }
    }
    pub fn acknowledge(&self, sequence: u64, shard: u8) {
        if shard >= 64 {
            return;
        }
        if let Some(mask) = self.acknowledgements.lock().unwrap().get_mut(&sequence) {
            *mask |= 1u64 << shard;
            self.changed.notify_waiters();
        }
    }
}

pub struct ReliableSender<D> {
    link: Arc<Link<D>>,
}
impl<D> Clone for ReliableSender<D> {
    fn clone(&self) -> Self {
        Self {
            link: self.link.clone(),
        }
    }
}
impl<D: Datagram> ReliableSender<D> {
    pub(crate) fn new(link: Arc<Link<D>>) -> Self {
        Self { link }
    }

    /// Reserve sequence numbers before spawning sends to preserve application order.
    pub fn prepare(&self, message: &ControlMessage) -> io::Result<Prepared<D>> {
        if self.link.reliable.broken.load(Ordering::Relaxed) || !message.validate() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid control message or closed control channel",
            ));
        }
        let payload = postcard::to_allocvec(message).map_err(io::Error::other)?;
        if payload.is_empty() || payload.len() > MAX_RECORD {
            return Err(io::Error::other("control record exceeds limit"));
        }
        let mut pending = self.link.reliable.acknowledgements.lock().unwrap();
        if pending.len() >= WINDOW as usize {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "reliable control window is full",
            ));
        }
        let sequence = self
            .link
            .reliable
            .next
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
                value.checked_add(1)
            })
            .map_err(|_| io::Error::other("control sequence exhausted"))?;
        pending.insert(sequence, 0);
        Ok(Prepared {
            link: self.link.clone(),
            sequence,
            payload,
            complete: false,
        })
    }
    pub async fn send(&self, message: &ControlMessage) -> io::Result<()> {
        self.prepare(message)?.send().await
    }
}

pub struct Prepared<D> {
    link: Arc<Link<D>>,
    sequence: u64,
    payload: Vec<u8>,
    complete: bool,
}
impl<D: Datagram> Prepared<D> {
    pub async fn send(mut self) -> io::Result<()> {
        let shards = self.payload.len().div_ceil(SHARD);
        let all = if shards == 64 {
            u64::MAX
        } else {
            (1u64 << shards) - 1
        };
        let deadline = Instant::now() + DEADLINE;
        let mut wire = [0; HEADER + SHARD];
        wire[0] = DATA;
        wire[1..9].copy_from_slice(&self.sequence.to_be_bytes());
        wire[10] = shards as u8;
        wire[11..13].copy_from_slice(&(self.payload.len() as u16).to_be_bytes());
        loop {
            if Instant::now() >= deadline || self.link.reliable.broken.load(Ordering::Relaxed) {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "reliable control delivery timed out",
                ));
            }
            let notified = self.link.reliable.changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let mask = self
                .link
                .reliable
                .acknowledgements
                .lock()
                .unwrap()
                .get(&self.sequence)
                .copied()
                .unwrap_or(0);
            if mask & all == all {
                self.complete = true;
                return Ok(());
            }
            // Bound each flight to eight shards to leave room for live audio/video.
            let mut sent = 0;
            for (index, payload) in self.payload.chunks(SHARD).enumerate() {
                if mask & (1u64 << index) != 0 {
                    continue;
                }
                wire[9] = index as u8;
                wire[HEADER..HEADER + payload.len()].copy_from_slice(payload);
                self.link.send(&wire[..HEADER + payload.len()]).await?;
                sent += 1;
                if sent == 8 {
                    break;
                }
            }
            let _ = time::timeout_at((Instant::now() + RETRY).min(deadline), notified).await;
        }
    }
}
impl<D> Drop for Prepared<D> {
    fn drop(&mut self) {
        self.link
            .reliable
            .acknowledgements
            .lock()
            .unwrap()
            .remove(&self.sequence);
        if !self.complete {
            self.link.reliable.broken.store(true, Ordering::Relaxed);
            self.link.reliable.changed.notify_waiters();
        }
    }
}

struct Record {
    size: usize,
    shards: Vec<Option<Vec<u8>>>,
    deadline: Instant,
    message: Option<ControlMessage>,
}
pub(crate) struct RxState {
    next: u64,
    records: BTreeMap<u64, Record>,
}
impl RxState {
    pub fn new() -> Self {
        Self {
            next: 0,
            records: BTreeMap::new(),
        }
    }
    pub fn ready(&mut self) -> io::Result<Option<ControlMessage>> {
        if self
            .records
            .values()
            .any(|record| record.deadline <= Instant::now())
        {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "control reassembly timed out",
            ));
        }
        let message = self
            .records
            .get_mut(&self.next)
            .and_then(|record| record.message.take());
        if message.is_some() {
            self.records.remove(&self.next);
            self.next = self
                .next
                .checked_add(1)
                .ok_or_else(|| io::Error::other("control sequence exhausted"))?;
        }
        Ok(message)
    }

    pub fn insert(&mut self, wire: &[u8]) -> io::Result<Option<[u8; 10]>> {
        if wire.len() <= HEADER || wire[0] != DATA {
            return Ok(None);
        }
        let sequence = u64::from_be_bytes(wire[1..9].try_into().expect("bounded control header"));
        let index = usize::from(wire[9]);
        let count = usize::from(wire[10]);
        let size = usize::from(u16::from_be_bytes(
            wire[11..13].try_into().expect("bounded control length"),
        ));
        if size == 0
            || size.div_ceil(SHARD) != count
            || index >= count
            || wire.len() - HEADER != (size - index * SHARD).min(SHARD)
            || sequence >= self.next.saturating_add(WINDOW)
        {
            return Ok(None);
        }
        let mut ack = [ACK; 10];
        ack[1..9].copy_from_slice(&sequence.to_be_bytes());
        ack[9] = index as u8;
        if sequence < self.next {
            return Ok(Some(ack));
        }
        let record = self.records.entry(sequence).or_insert_with(|| Record {
            size,
            shards: vec![None; count],
            deadline: Instant::now() + DEADLINE,
            message: None,
        });
        if record.size != size || record.shards.len() != count {
            return Ok(None);
        }
        if record.shards[index].is_none() {
            record.shards[index] = Some(wire[HEADER..].to_vec());
            if record.shards.iter().all(Option::is_some) {
                let mut bytes = Vec::with_capacity(size);
                for shard in &record.shards {
                    bytes.extend_from_slice(shard.as_ref().expect("complete record"));
                }
                let message: ControlMessage =
                    postcard::from_bytes(&bytes).map_err(io::Error::other)?;
                if !message.validate() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "invalid control record",
                    ));
                }
                record.message = Some(message);
            }
        } else if record.shards[index].as_deref() != Some(&wire[HEADER..]) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "inconsistent control retransmission",
            ));
        }
        Ok(Some(ack))
    }
}
