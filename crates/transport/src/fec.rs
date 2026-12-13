use super::{VideoFrame, MAX_FRAME};
use reed_solomon_erasure::galois_8::ReedSolomon;
use std::{collections::BTreeMap, io, time::Duration};
use tokio::time::Instant;

const VIDEO: u8 = 1;
const SHARD: usize = 1024;
const DATA: usize = 8;
const PARITY: usize = 2;
const GROUP: usize = DATA * SHARD;
const HEADER: usize = 17;
const MAX_ACTIVE: usize = 8;
const MAX_AGE: Duration = Duration::from_millis(120);

fn codec_table() -> [ReedSolomon; DATA] {
    std::array::from_fn(|index| {
        ReedSolomon::new(index + 1, PARITY).expect("valid FEC configuration")
    })
}

pub struct Packetizer {
    codecs: [ReedSolomon; DATA],
    shards: [[u8; SHARD]; DATA + PARITY],
    wire: [u8; HEADER + SHARD],
}

impl Packetizer {
    pub fn new() -> Self {
        Self {
            codecs: codec_table(),
            shards: [[0; SHARD]; DATA + PARITY],
            wire: [0; HEADER + SHARD],
        }
    }

    pub fn frame<'a>(&'a mut self, id: u64, keyframe: bool, data: &'a [u8]) -> Packets<'a> {
        self.wire[0] = VIDEO;
        self.wire[1..9].copy_from_slice(&id.to_be_bytes());
        self.wire[9..13].copy_from_slice(&(data.len() as u32).to_be_bytes());
        self.wire[16] = u8::from(keyframe);
        Packets {
            inner: self,
            data,
            group: 0,
            shard: 0,
        }
    }
}

pub struct Packets<'a> {
    inner: &'a mut Packetizer,
    data: &'a [u8],
    group: usize,
    shard: usize,
}

impl Packets<'_> {
    pub fn next_packet(&mut self) -> io::Result<Option<&[u8]>> {
        let start = self.group * GROUP;
        if start >= self.data.len() {
            return Ok(None);
        }
        let group = &self.data[start..self.data.len().min(start + GROUP)];
        let count = group.len().div_ceil(SHARD);
        if self.shard == 0 {
            let (data, parity) = self.inner.shards[..count + PARITY].split_at_mut(count);
            for (destination, source) in data.iter_mut().zip(group.chunks(SHARD)) {
                destination[..source.len()].copy_from_slice(source);
                destination[source.len()..].fill(0);
            }
            self.inner.codecs[count - 1]
                .encode_sep(data, parity)
                .map_err(io::Error::other)?;
            self.inner.wire[13..15].copy_from_slice(&(self.group as u16).to_be_bytes());
        }
        self.inner.wire[15] = self.shard as u8;
        self.inner.wire[HEADER..].copy_from_slice(&self.inner.shards[self.shard]);
        self.shard += 1;
        if self.shard == count + PARITY {
            self.shard = 0;
            self.group += 1;
        }
        Ok(Some(&self.inner.wire))
    }
}

pub struct Fragment<'a> {
    id: u64,
    len: usize,
    group: usize,
    shard: usize,
    keyframe: bool,
    data: &'a [u8],
}

impl<'a> Fragment<'a> {
    pub fn parse(packet: &'a [u8]) -> Option<Self> {
        if packet.len() != HEADER + SHARD || packet[0] != VIDEO || packet[16] > 1 {
            return None;
        }
        let id = u64::from_be_bytes(packet[1..9].try_into().ok()?);
        let len = u32::from_be_bytes(packet[9..13].try_into().ok()?) as usize;
        let group = u16::from_be_bytes(packet[13..15].try_into().ok()?) as usize;
        let shard = usize::from(packet[15]);
        if id == u64::MAX || !(1..=MAX_FRAME).contains(&len) || group >= len.div_ceil(GROUP) {
            return None;
        }
        let count = (len - group * GROUP).min(GROUP).div_ceil(SHARD);
        if shard >= count + PARITY {
            return None;
        }
        Some(Self {
            id,
            len,
            group,
            shard,
            keyframe: packet[16] == 1,
            data: &packet[HEADER..],
        })
    }
}

enum Group {
    Empty,
    Partial {
        shards: Box<[Option<Vec<u8>>; DATA + PARITY]>,
        count: usize,
    },
    Complete,
}

struct PartialFrame {
    deadline: Instant,
    keyframe: bool,
    data: Vec<u8>,
    groups: Vec<Group>,
    done: usize,
}

pub enum Recover {
    Pending,
    Gap(u32),
    Frame(VideoFrame, u32),
}

pub struct Assembler {
    next_id: u64,
    synced: bool,
    active: BTreeMap<u64, PartialFrame>,
    codecs: [ReedSolomon; DATA],
}

impl Assembler {
    pub fn new() -> Self {
        Self {
            next_id: 0,
            synced: false,
            active: BTreeMap::new(),
            codecs: codec_table(),
        }
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.active.values().map(|frame| frame.deadline).min()
    }

    pub fn expire(&mut self, now: Instant) -> u32 {
        let expired = self
            .active
            .iter()
            .rfind(|(_, frame)| frame.deadline <= now)
            .map(|(&id, _)| id);
        expired.map_or(0, |id| self.skip_to(id + 1))
    }

    fn skip_to(&mut self, next: u64) -> u32 {
        let skipped = (next - self.next_id).min(u64::from(u32::MAX)) as u32;
        self.next_id = next;
        self.synced = false;
        self.active.retain(|&id, _| id >= next);
        skipped
    }

    pub fn insert(&mut self, fragment: Fragment<'_>, now: Instant) -> Recover {
        let Fragment {
            id,
            len,
            group,
            shard,
            keyframe,
            data,
        } = fragment;
        if id < self.next_id {
            return Recover::Pending;
        }
        if self.active.len() == MAX_ACTIVE && !self.active.contains_key(&id) {
            return Recover::Pending;
        }
        let frame = self.active.entry(id).or_insert_with(|| PartialFrame {
            deadline: now + MAX_AGE,
            keyframe,
            data: vec![0; len],
            groups: std::iter::repeat_with(|| Group::Empty)
                .take(len.div_ceil(GROUP))
                .collect(),
            done: 0,
        });
        if len != frame.data.len() || keyframe != frame.keyframe {
            return Recover::Pending;
        }
        let state = &mut frame.groups[group];
        if matches!(state, Group::Empty) {
            *state = Group::Partial {
                shards: Box::default(),
                count: 0,
            };
        }
        let Group::Partial { shards, count } = state else {
            return Recover::Pending;
        };
        if shards[shard].is_some() {
            return Recover::Pending;
        }
        shards[shard] = Some(data.to_vec());
        *count += 1;
        let start = group * GROUP;
        let end = (start + GROUP).min(len);
        let data_count = (end - start).div_ceil(SHARD);
        if *count < data_count {
            return Recover::Pending;
        }
        if self.codecs[data_count - 1]
            .reconstruct_data(&mut shards[..data_count + PARITY])
            .is_err()
        {
            return Recover::Pending;
        }
        for (output, input) in frame.data[start..end].chunks_mut(SHARD).zip(shards.iter()) {
            let bytes = input.as_ref().expect("FEC returned each data shard");
            output.copy_from_slice(&bytes[..output.len()]);
        }
        *state = Group::Complete;
        frame.done += 1;
        if frame.done != frame.groups.len() {
            return Recover::Pending;
        }
        let frame = self.active.remove(&id).expect("complete frame");
        if !keyframe && (!self.synced || id != self.next_id) {
            return Recover::Gap(self.skip_to(id + 1));
        }
        let skipped = (id - self.next_id).min(u64::from(u32::MAX)) as u32;
        self.next_id = id + 1;
        self.active.retain(|&id, _| id >= self.next_id);
        self.synced = true;
        Recover::Frame(
            VideoFrame {
                id,
                keyframe,
                data: frame.data,
            },
            skipped,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconstructs_multiple_groups_with_shuffled_shards_and_short_tail() {
        let input: Vec<_> = (0..(2 * GROUP + 17))
            .map(|index| (index % 251) as u8)
            .collect();
        let mut fec = Packetizer::new();
        let mut packets = fec.frame(0, true, &input);
        let mut kept = Vec::new();
        while let Some(packet) = packets.next_packet().unwrap() {
            let fragment = Fragment::parse(packet).unwrap();
            if fragment.shard >= 2 {
                kept.push(packet.to_vec());
            }
        }
        let mut assembler = Assembler::new();
        let mut complete = None;
        for packet in kept.iter().rev() {
            let fragment = Fragment::parse(packet).unwrap();
            if let Recover::Frame(frame, 0) = assembler.insert(fragment, Instant::now()) {
                complete = Some(frame.data);
            }
        }
        assert_eq!(complete, Some(input));
    }

    #[test]
    fn rejects_untrusted_lengths_indexes_and_flags() {
        let mut fec = Packetizer::new();
        let mut packets = fec.frame(0, true, &[1, 2, 3]);
        let original = packets.next_packet().unwrap().unwrap().to_vec();
        assert!(Fragment::parse(&original[..HEADER]).is_none());
        for offset in [9, 13, 15, 16] {
            let mut invalid = original.clone();
            invalid[offset] = 255;
            assert!(Fragment::parse(&invalid).is_none());
        }
    }
}
