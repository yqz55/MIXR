//! Authenticated RTP/NV video. The 32-byte prefix carries a 96-bit nonce,
//! frame number and tag. Frame numbers are also inside the authenticated
//! ciphertext and are cross-checked before any picture is allocated.
use crate::{
    Frame, Op,
    fec::{encode, parity, recover},
    invalid,
};
use aes_gcm::{
    Aes256Gcm, Nonce, Tag,
    aead::{AeadInPlace, KeyInit},
};
use std::{
    collections::BTreeMap,
    io,
    time::{Duration, Instant},
};

const PAYLOAD: usize = 1024;
const DATA: usize = 200;
const BLOCKS: usize = 4;
const KEY: i32 = 1 << 18;
pub const BYTES: usize = 1088;
pub const MAX_FRAME: usize = DATA * BLOCKS * PAYLOAD - 8;
type Datagram = [u8; BYTES];

fn descriptor_valid(d: i32) -> bool {
    matches!(d >> 24, 1 | 2) && d & 0x00f8_ffff == 0
}

pub struct Packetizer {
    cipher: Aes256Gcm,
    sequence: u64,
    index: u32,
}

impl Packetizer {
    /// The secret must be fresh and used by exactly one sending session.
    pub fn new(key: &[u8; 32]) -> Self {
        Self {
            cipher: Aes256Gcm::new(key.into()),
            sequence: 0,
            index: 0,
        }
    }

    pub fn split(&mut self, frame: &Frame, timestamp: u32) -> io::Result<Vec<Datagram>> {
        if frame.op != Op::Video || !descriptor_valid(frame.a) || frame.data.is_empty() {
            return Err(invalid("invalid game picture"));
        }
        if frame.data.len() > MAX_FRAME || self.index >= i32::MAX as u32 {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "video requires reliable transport",
            ));
        }
        self.index += 1;
        let size = frame.data.len() + 8;
        let count = size.div_ceil(PAYLOAD);
        let groups = count.div_ceil(DATA);
        let mut bytes = Vec::with_capacity(size);
        bytes.extend([1, 0, 0, if frame.a & KEY != 0 { 2 } else { 1 }]);
        bytes.extend(((1 + (size - 1) % PAYLOAD) as u16).to_le_bytes());
        bytes.extend([0, 0]);
        bytes.extend_from_slice(&frame.data);
        let mut packets = Vec::with_capacity(count + parity(count));
        for (group, source) in bytes.chunks(DATA * PAYLOAD).enumerate() {
            let n = source.len().div_ceil(PAYLOAD);
            let block_id = ((group << 4) | ((groups - 1) << 6)) as u8;
            let mut blocks = vec![[0u8; 1056]; n];
            for (i, chunk) in source.chunks(PAYLOAD).enumerate() {
                let body = &mut blocks[i];
                body[16..20].copy_from_slice(
                    &(((self.sequence as u32).wrapping_add(i as u32)) << 8).to_le_bytes(),
                );
                body[20..24].copy_from_slice(&self.index.to_le_bytes());
                body[24] = 1 | if i == 0 { 4 } else { 0 } | if i + 1 == n { 2 } else { 0 };
                body[26] = 0x10;
                body[27] = block_id;
                body[32..32 + chunk.len()].copy_from_slice(chunk);
            }
            blocks.extend(encode(&blocks));
            for (i, mut body) in blocks.into_iter().enumerate() {
                let fec = ((i << 12) | (n << 22) | (20 << 4)) as u32;
                body[0] = 0x90;
                body[2..4].copy_from_slice(&(self.sequence as u16).to_be_bytes());
                body[4..8].copy_from_slice(&timestamp.to_be_bytes());
                body[8..12].copy_from_slice(&frame.a.to_be_bytes());
                body[20..24].copy_from_slice(&self.index.to_le_bytes());
                body[27] = block_id;
                body[28..32].copy_from_slice(&fec.to_le_bytes());
                let mut packet = [0u8; BYTES];
                packet[..8].copy_from_slice(&self.sequence.to_le_bytes());
                packet[11] = b'V';
                self.sequence += 1;
                packet[12..16].copy_from_slice(&self.index.to_le_bytes());
                let tag = self
                    .cipher
                    .encrypt_in_place_detached(Nonce::from_slice(&packet[..12]), &[], &mut body)
                    .map_err(|_| invalid("video encryption failed"))?;
                packet[16..32].copy_from_slice(&tag);
                packet[32..].copy_from_slice(&body);
                packets.push(packet);
            }
        }
        Ok(packets)
    }
}

#[derive(Default)]
struct Group {
    count: usize,
    received: usize,
    shards: Vec<Option<Box<[u8; PAYLOAD]>>>,
}
impl Group {
    fn insert(&mut self, n: usize, row: usize, data: &[u8]) -> bool {
        if self.count == 0 {
            self.count = n;
            self.shards.resize_with(n + parity(n), || None);
        }
        if self.count != n || self.received >= n || self.shards[row].is_some() {
            return false;
        }
        self.shards[row] = Some(Box::new(data.try_into().unwrap()));
        self.received += 1;
        if self.received == n && !recover(&mut self.shards, n) {
            self.received -= 1;
            self.shards[row] = None;
            return false;
        }
        true
    }
}

struct Pending {
    descriptor: i32,
    start: Instant,
    groups: Vec<Group>,
}
impl Pending {
    fn ready(&self) -> bool {
        self.groups
            .iter()
            .all(|g| g.count != 0 && g.count == g.received)
    }
    fn assemble(self) -> io::Result<Frame> {
        let head = self.groups[0].shards[0]
            .as_deref()
            .ok_or_else(|| invalid("missing video header"))?;
        let tail = u16::from_le_bytes([head[4], head[5]]) as usize;
        if head[0] != 1
            || !(1..=PAYLOAD).contains(&tail)
            || head[3] != if self.descriptor & KEY != 0 { 2 } else { 1 }
        {
            return Err(invalid("invalid short video header"));
        }
        let count = self.groups.iter().map(|g| g.count).sum::<usize>();
        let length = (count - 1) * PAYLOAD + tail;
        if length <= 8 {
            return Err(invalid("empty picture"));
        }
        let mut data = Vec::with_capacity(length - 8);
        for group in self.groups {
            for bytes in group.shards.into_iter().take(group.count) {
                let chunk = bytes.ok_or_else(|| invalid("missing shard"))?;
                let skip = if data.is_empty() { 8 } else { 0 };
                let take = (length - 8 - data.len()).min(PAYLOAD - skip);
                data.extend_from_slice(&chunk[skip..skip + take]);
            }
        }
        Ok(Frame::new(Op::Video, self.descriptor, 0, data))
    }
}

/// Loss on the video socket, before FEC. Count every authenticated data or
/// parity datagram once, including late parity for an already decoded frame.
/// Keep a bounded reorder history and let the last interval settle for one
/// more sample. A sequence gap must not drive a proportional allocation.
struct PacketStats {
    seen: [(u64, u64); 128],
    start: u64,
    split: u64,
    end: u64,
    previous: u64,
    current: u64,
}
impl Default for PacketStats {
    fn default() -> Self {
        Self {
            seen: [(0, 0); 128],
            start: 0,
            split: 0,
            end: 0,
            previous: 0,
            current: 0,
        }
    }
}
impl PacketStats {
    fn observe(&mut self, seq: u64) {
        if seq < self.start || seq == u64::MAX {
            return;
        }
        let block = seq / 64;
        let (tag, bits) = &mut self.seen[block as usize % 128];
        if *tag > block {
            return;
        }
        if *tag != block {
            *tag = block;
            *bits = 0;
        }
        let bit = 1u64 << (seq % 64);
        if *bits & bit != 0 {
            return;
        }
        *bits |= bit;
        self.end = self.end.max(seq + 1);
        if seq < self.split {
            self.previous += 1;
        } else {
            self.current += 1;
        }
    }

    fn sample(&mut self) -> Option<f64> {
        let sent = self.split - self.start;
        let lost = sent - self.previous;
        self.start = self.split;
        self.split = self.end;
        self.previous = std::mem::take(&mut self.current);
        (sent > 0).then(|| lost as f64 / sent as f64)
    }
}

/// At most four in-flight pictures. Gaps expire within 100 ms and cause
/// a request for an independently decodable frame on the reliable channel.
pub struct Reassembler {
    cipher: Aes256Gcm,
    packets: PacketStats,
    pending: BTreeMap<u32, Pending>,
    next: u32,
    need_key: bool,
    request: bool,
}
impl Reassembler {
    pub fn new(key: &[u8; 32]) -> Self {
        Self {
            cipher: Aes256Gcm::new(key.into()),
            packets: PacketStats::default(),
            pending: BTreeMap::new(),
            next: 1,
            need_key: true,
            request: false,
        }
    }
    pub(crate) fn sample_loss(&mut self) -> Option<f64> {
        self.packets.sample()
    }
    pub fn feed(&mut self, packet: &[u8]) -> bool {
        if packet.len() != BYTES || packet[11] != b'V' {
            return false;
        }
        let mut body = [0u8; 1056];
        body.copy_from_slice(&packet[32..]);
        if self
            .cipher
            .decrypt_in_place_detached(
                Nonce::from_slice(&packet[..12]),
                &[],
                &mut body,
                Tag::from_slice(&packet[16..32]),
            )
            .is_err()
        {
            return false;
        }
        let id = u32::from_le_bytes(body[20..24].try_into().unwrap());
        let desc = i32::from_be_bytes(body[8..12].try_into().unwrap());
        let group = ((body[27] >> 4) & 3) as usize;
        let groups = 1 + (body[27] >> 6) as usize;
        let fec = u32::from_le_bytes(body[28..32].try_into().unwrap()) as usize;
        let rows = fec >> 22;
        let row = (fec >> 12) & 1023;
        if packet[12..16] != body[20..24]
            || id == 0
            || id > i32::MAX as u32
            || body[0] != 0x90
            || !descriptor_valid(desc)
            || body[27] & 15 != 0
            || group >= groups
            || !(1..=DATA).contains(&rows)
            || (group + 1 < groups && rows != DATA)
            || fec & 4095 != 20 << 4
            || row >= rows + parity(rows)
        {
            return false;
        }
        self.packets
            .observe(u64::from_le_bytes(packet[..8].try_into().unwrap()));
        if id < self.next {
            return false;
        }
        if self.need_key && desc & KEY == 0 {
            if self.pending.is_empty() {
                self.next = id + 1;
                self.request = true;
            }
            return false;
        }
        if id - self.next >= 4 {
            self.pending.clear();
            self.next = id;
            self.need_key = true;
            self.request = desc & KEY == 0;
            if self.request {
                return false;
            }
        }
        let picture = self.pending.entry(id).or_insert_with(|| Pending {
            descriptor: desc,
            start: Instant::now(),
            groups: (0..groups).map(|_| Group::default()).collect(),
        });
        if picture.groups.len() != groups || picture.descriptor != desc {
            return false;
        }
        picture.groups[group].insert(rows, row, &body[32..])
    }
    pub fn pop(&mut self) -> io::Result<Option<Frame>> {
        if std::mem::take(&mut self.request) {
            return Ok(Some(refresh()));
        }
        let Some((&first, pic)) = self.pending.first_key_value() else {
            return Ok(None);
        };
        let id = if first == self.next && pic.ready() {
            first
        } else if let Some((&id, _)) = self
            .pending
            .iter()
            .find(|(_, p)| p.descriptor & KEY != 0 && p.ready())
        {
            id
        } else {
            let last = *self.pending.last_key_value().unwrap().0;
            if last - self.next < 3 && pic.start.elapsed() < Duration::from_millis(100) {
                return Ok(None);
            }
            self.pending.clear();
            self.next = last + 1;
            self.need_key = true;
            return Ok(Some(refresh()));
        };
        let frame = self.pending.remove(&id).unwrap().assemble()?;
        self.pending.retain(|&k, _| k > id);
        self.next = id + 1;
        self.need_key = false;
        self.request = false;
        Ok(Some(frame))
    }
}
fn refresh() -> Frame {
    Frame::control(Op::DatagramControl, 3, 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn video(size: usize, key: bool) -> Frame {
        Frame::new(
            Op::Video,
            0x0100_0000 | if key { KEY } else { 0 },
            0,
            (0..size).map(|i| (i * 97) as u8).collect(),
        )
    }
    #[test]
    fn packet_stats_defer_late_packets_and_bound_reorder_history() {
        let mut s = PacketStats::default();
        for seq in [0, 3, 3, 1, 5] {
            s.observe(seq);
        }
        assert_eq!(s.sample(), None);
        for seq in [6, 7, 7, 8, 2, 1] {
            s.observe(seq);
        }
        assert_eq!(s.sample(), Some(1. / 6.));
        s.observe(4); // Already reported as missing, not part of the next sample.
        assert_eq!(s.sample(), Some(0.));
        assert_eq!(s.sample(), None);

        let mut s = PacketStats::default();
        for seq in 0..100_000 {
            s.observe(seq);
        }
        s.observe(1);
        s.observe(u64::MAX);
        assert_eq!(s.sample(), None);
        assert_eq!(s.sample(), Some(0.));
    }

    #[test]
    fn loss_counts_parity_but_not_corrupt_packets_or_duplicates() {
        let (mut tx, mut rx) = (Packetizer::new(&[7; 32]), Reassembler::new(&[7; 32]));
        let frame = video(19, true);
        let first = tx.split(&frame, 0).unwrap();
        let second = tx.split(&frame, 1).unwrap();
        let mut broken = first[0];
        broken[BYTES - 1] ^= 1;
        assert!(!rx.feed(&broken));
        assert!(rx.feed(&first[1]));
        assert_eq!(rx.pop().unwrap(), Some(frame.clone()));
        assert!(rx.feed(&second[0]));
        assert_eq!(rx.pop().unwrap(), Some(frame));
        assert!(!rx.feed(&second[1]));
        assert!(!rx.feed(&second[1]));
        assert_eq!(rx.sample_loss(), None);
        assert_eq!(rx.sample_loss(), Some(0.25));
    }

    #[test]
    fn reference_packet_layout() {
        // MIXR 0.5 reference media module 7D3FEEF5...98EDC0. The first data
        // and last parity tags cover headers, payload, FEC and nonce order.
        let mut tx = Packetizer::new(&[7; 32]);
        for (size, count, first, last) in [
            (
                1,
                2,
                "8bb4dba8425a64898c8400174af569e2",
                "6b32312ae013ddec4f5e2a3af20bb325",
            ),
            (
                1017,
                3,
                "f6143046cc9d794d0d7dcd847e5af37b",
                "10ea04d7c562cc10e885b75780f25ecf",
            ),
            (
                13155,
                16,
                "5f08cdaf2c2efe7f898978ee1c6a7ee2",
                "b036f102c0c79cf1744c252d58637794",
            ),
            (
                204793,
                242,
                "29c720872d729a8044ab160c09bc87c1",
                "f59ef561ddf3b45fc09504b2fa627d34",
            ),
        ] {
            let packets = tx.split(&video(size, true), 1234).unwrap();
            let tag = |index: usize| {
                packets[index][16..32]
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<String>()
            };
            assert_eq!(packets.len(), count);
            assert_eq!(tag(0), first);
            assert_eq!(tag(count - 1), last);
        }
    }
    #[test]
    fn loss_reorder_stale_and_corruption() {
        let (mut tx, mut rx) = (Packetizer::new(&[7; 32]), Reassembler::new(&[7; 32]));
        let mut foreign = Reassembler::new(&[8; 32]);
        for n in [1, 1016, 1017, 13155, 204793, MAX_FRAME] {
            let picture = video(n, true);
            let packets = tx.split(&picture, 1234).unwrap();
            for i in [0, 12, 16, 32, 47, BYTES - 1] {
                let mut broken = packets[0];
                broken[i] ^= 1;
                assert!(!rx.feed(&broken));
            }
            assert!(!foreign.feed(&packets[0]));
            for (i, packet) in packets.iter().enumerate().rev() {
                if i % 6 != 0 {
                    rx.feed(packet);
                    assert!(!rx.feed(packet));
                }
            }
            assert_eq!(rx.pop().unwrap(), Some(picture));
            assert!(!rx.feed(&packets[0]));
            assert!(rx.pop().unwrap().is_none());
        }
        assert!(tx.split(&video(MAX_FRAME + 1, true), 0).is_err());
    }
    #[test]
    fn keyframe_request_and_order() {
        let (mut tx, mut rx) = (Packetizer::new(&[2; 32]), Reassembler::new(&[2; 32]));
        let mut packet = |n, k| tx.split(&video(n, k), 0).unwrap()[0];
        assert!(!rx.feed(&packet(10, false)));
        assert_eq!(rx.pop().unwrap(), Some(refresh()));
        assert!(rx.feed(&packet(11, true)));
        assert_eq!(rx.pop().unwrap(), Some(video(11, true)));
        let a = packet(12, false);
        let b = packet(13, false);
        assert!(rx.feed(&b));
        assert_eq!(rx.pop().unwrap(), None);
        assert!(rx.feed(&a));
        assert_eq!(rx.pop().unwrap(), Some(video(12, false)));
        assert_eq!(rx.pop().unwrap(), Some(video(13, false)));
        assert!(rx.feed(&packet(1500, false)));
        rx.pending.values_mut().next().unwrap().start -= Duration::from_millis(101);
        assert_eq!(rx.pop().unwrap(), Some(refresh()));
    }
}
