//! NMEA 2000 on the wire: CAN identifiers, fast packets, and claiming an
//! address. No I/O and no heap: the same code runs in the daemon and on a
//! microcontroller.

/// ISO request: asks a device for a PGN.
pub const PGN_ISO_REQUEST: u32 = 59904;
/// ISO address claim: who holds which address.
pub const PGN_ADDRESS_CLAIM: u32 = 60928;
pub const BROADCAST: u8 = 255;
/// "No address": what a device that lost every address sends from.
pub const NULL_ADDRESS: u8 = 254;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CanId {
    pub priority: u8,
    pub pgn: u32,
    pub source: u8,
    /// 255 for PGNs that cannot be addressed.
    pub destination: u8,
}

impl CanId {
    /// From the 29-bit identifier of an extended frame.
    pub fn decode(id: u32) -> CanId {
        let (pf, ps) = ((id >> 16) as u8, (id >> 8) as u8);
        let page = (id >> 24) & 3;
        // PDU1 (PF below 240): PS is the destination. PDU2: part of the PGN.
        let (pgn, destination) = if pf < 240 { (page << 16 | u32::from(pf) << 8, ps) } else { (page << 16 | u32::from(pf) << 8 | u32::from(ps), BROADCAST) };
        CanId { priority: (id >> 26) as u8 & 7, pgn, source: id as u8, destination }
    }

    pub fn encode(&self) -> u32 {
        let pf = (self.pgn >> 8) as u8;
        let ps = if pf < 240 { u32::from(self.destination) } else { self.pgn & 0xff };
        u32::from(self.priority & 7) << 26 | (self.pgn & 0x3ff00) << 8 | ps << 8 | u32::from(self.source)
    }
}

/// PGNs sent as fast packets (up to 223 bytes over several frames). The
/// standard does not mark them on the wire; this is the published list, and
/// the proprietary fast-packet ranges.
pub fn is_fast_packet(pgn: u32) -> bool {
    const LIST: &[u32] = &[
        126208, 126464, 126983, 126984, 126985, 126986, 126987, 126988, 126996, 126998, 127233, 127237, 127489, 127496, 127497,
        127498, 127503, 127504, 127506, 127507, 127509, 127510, 127511, 127512, 127513, 127514, 128275, 128520, 129029, 129038,
        129039, 129040, 129041, 129044, 129045, 129284, 129285, 129301, 129302, 129538, 129540, 129541, 129542, 129545, 129547,
        129549, 129551, 129556, 129792, 129793, 129794, 129795, 129796, 129797, 129798, 129799, 129800, 129801, 129802, 129803,
        129804, 129805, 129806, 129807, 129808, 129809, 129810, 130052, 130053, 130054, 130060, 130061, 130064, 130065, 130066,
        130067, 130068, 130069, 130070, 130071, 130072, 130073, 130074, 130320, 130321, 130322, 130323, 130324, 130330, 130561,
        130562, 130563, 130564, 130565, 130566, 130567, 130569, 130570, 130571, 130572, 130573, 130574, 130577, 130578, 130580,
        130581, 130583, 130584, 130586,
    ];
    pgn == 126720 || (130816..=131071).contains(&pgn) || LIST.binary_search(&pgn).is_ok()
}

/// Longest fast-packet message.
pub const FAST_PACKET_MAX: usize = 223;

#[derive(Clone, Copy)]
struct Partial {
    used: bool,
    source: u8,
    pgn: u32,
    sequence: u8,
    total: usize,
    len: usize,
    next: u8,
    at: u64,
    data: [u8; FAST_PACKET_MAX],
}

const EMPTY: Partial = Partial { used: false, source: 0, pgn: 0, sequence: 0, total: 0, len: 0, next: 0, at: 0, data: [0; FAST_PACKET_MAX] };

/// Puts fast packets back together, for up to `SLOTS` messages in flight at
/// once (one per sender and PGN). When all are taken the stalest gives way.
pub struct FastPackets<const SLOTS: usize> {
    partial: [Partial; SLOTS],
}

impl<const SLOTS: usize> Default for FastPackets<SLOTS> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const SLOTS: usize> FastPackets<SLOTS> {
    /// A message in flight is given up after this long without a frame.
    const TIMEOUT_MS: u64 = 750;

    pub const fn new() -> Self {
        FastPackets { partial: [EMPTY; SLOTS] }
    }

    fn slot(&mut self, source: u8, pgn: u32) -> Option<usize> {
        self.partial.iter().position(|p| p.used && p.source == source && p.pgn == pgn)
    }

    /// Takes one frame of a fast-packet PGN; returns the message when this
    /// frame completes it.
    pub fn push(&mut self, id: &CanId, frame: &[u8], now_ms: u64) -> Option<&[u8]> {
        let (&head, rest) = frame.split_first()?;
        let (sequence, index) = (head >> 5, head & 0x1f);
        let known = self.slot(id.source, id.pgn);
        if index == 0 {
            let (&total, data) = rest.split_first()?;
            let total = usize::from(total);
            if total > FAST_PACKET_MAX {
                return None;
            }
            // The sender's previous message, a free slot, or the stalest.
            let at = known.or_else(|| self.partial.iter().position(|p| !p.used)).or_else(|| {
                self.partial.iter().enumerate().min_by_key(|(_, p)| p.at).map(|(i, _)| i)
            })?;
            let part = &mut self.partial[at];
            let len = data.len().min(total);
            *part = Partial { used: len < total, source: id.source, pgn: id.pgn, sequence, total, len, next: 1, at: now_ms, data: part.data };
            part.data[..len].copy_from_slice(&data[..len]);
            return (len == total).then(|| &self.partial[at].data[..total]);
        }
        let part = &mut self.partial[known?];
        if part.sequence != sequence || part.next != index || now_ms.saturating_sub(part.at) > Self::TIMEOUT_MS {
            part.used = false; // a frame was lost; wait for the next message
            return None;
        }
        let take = rest.len().min(part.total - part.len);
        part.data[part.len..part.len + take].copy_from_slice(&rest[..take]);
        part.len += take;
        part.next += 1;
        part.at = now_ms;
        if part.len < part.total {
            return None;
        }
        part.used = false;
        let total = part.total;
        Some(&part.data[..total])
    }

    pub fn expire(&mut self, now_ms: u64) {
        for part in &mut self.partial {
            if now_ms.saturating_sub(part.at) > Self::TIMEOUT_MS {
                part.used = false;
            }
        }
    }
}

/// How many frames a fast packet of `len` bytes takes.
pub fn fast_packet_frames(len: usize) -> usize {
    if len <= 6 { 1 } else { 1 + (len - 6).div_ceil(7) }
}

/// Frame number `index` of a fast packet; `None` past its end. `sequence`
/// tells consecutive messages of one PGN apart (0..=7, counted by the
/// sender).
pub fn fast_packet_frame(sequence: u8, data: &[u8], index: usize) -> Option<[u8; 8]> {
    if index >= fast_packet_frames(data.len()) || data.len() > FAST_PACKET_MAX {
        return None;
    }
    let mut frame = [0xffu8; 8];
    frame[0] = sequence << 5 | index as u8;
    if index == 0 {
        frame[1] = data.len() as u8;
        let head = data.len().min(6);
        frame[2..2 + head].copy_from_slice(&data[..head]);
    } else {
        let chunk = &data[6 + (index - 1) * 7..];
        let chunk = &chunk[..chunk.len().min(7)];
        frame[1..1 + chunk.len()].copy_from_slice(chunk);
    }
    Some(frame)
}

/// What to send in answer to something heard: (PGN, destination, data).
pub type Reply = (u32, u8, [u8; 8]);

/// Holds an address on the bus the way ISO 11783-5 asks: announce the claim,
/// defend it against a device with a weaker name, move on when a stronger
/// one takes it.
pub struct AddressClaim {
    name: u64,
    address: u8,
    /// When the present claim went out; the address is ours 250 ms later.
    claimed_at: Option<u64>,
}

impl AddressClaim {
    /// Addresses tried, in order: the upper part of the range, where
    /// instruments rarely sit.
    const FIRST: u8 = 100;
    const LAST: u8 = 251;

    /// `unique`: tells this device from others of its kind (21 bits used).
    pub fn new(unique: u64) -> AddressClaim {
        // NAME: identity 21 bits, manufacturer 11 (2046: none assigned), then
        // device instance, function 130 (PC gateway), class 25
        // (inter/intranetwork device), system instance, industry group 4
        // (marine), and the "can change its address" bit.
        let name = (unique & 0x1f_ffff) | 2046 << 21 | 130 << 40 | 25 << 49 | 4 << 60 | 1 << 63;
        AddressClaim { name, address: Self::FIRST + (unique % u64::from(Self::LAST - Self::FIRST + 1)) as u8, claimed_at: None }
    }

    #[cfg(test)]
    pub fn name(&self) -> u64 {
        self.name
    }

    /// The address, once it may be used to send ordinary messages.
    pub fn address(&self, now_ms: u64) -> Option<u8> {
        (self.address != NULL_ADDRESS && self.claimed_at.is_some_and(|at| now_ms.saturating_sub(at) >= 250)).then_some(self.address)
    }

    /// The source to send claims from (also before the address is settled).
    pub fn source(&self) -> u8 {
        self.address
    }

    /// The claim to send now: at start, and whenever the address changed.
    pub fn claim(&mut self, now_ms: u64) -> Reply {
        self.claimed_at = Some(now_ms);
        (PGN_ADDRESS_CLAIM, BROADCAST, self.name.to_le_bytes())
    }

    fn next_address(&mut self) {
        self.address = if self.address >= Self::LAST { Self::FIRST } else { self.address + 1 };
    }

    /// Looks at a received frame; returns what has to be sent in answer.
    pub fn heard(&mut self, id: &CanId, data: &[u8], now_ms: u64) -> Option<Reply> {
        match id.pgn {
            PGN_ADDRESS_CLAIM if id.source == self.address && data.len() >= 8 => {
                let theirs = u64::from_le_bytes(data[..8].try_into().ok()?);
                if theirs < self.name {
                    self.next_address(); // the lower name wins the address
                }
                Some(self.claim(now_ms))
            }
            PGN_ISO_REQUEST if data.len() >= 3 && (id.destination == self.address || id.destination == BROADCAST) => {
                let wanted = u32::from(data[0]) | u32::from(data[1]) << 8 | u32::from(data[2]) << 16;
                (wanted == PGN_ADDRESS_CLAIM).then(|| self.claim(now_ms))
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    extern crate std;
    use std::vec::Vec;

    fn split(sequence: u8, data: &[u8]) -> Vec<[u8; 8]> {
        (0..).map_while(|index| fast_packet_frame(sequence, data, index)).collect()
    }

    #[test]
    fn identifiers_round_trip_for_both_kinds_of_pgn() {
        // Position, rapid update: PDU2, broadcast. 0x09F80123
        let id = CanId::decode(0x09F8_0123);
        assert_eq!(id, CanId { priority: 2, pgn: 129025, source: 0x23, destination: 255 });
        assert_eq!(id.encode(), 0x09F8_0123);
        // ISO request to address 0x10 from 0x23: PDU1. 0x18EA1023
        let id = CanId::decode(0x18EA_1023);
        assert_eq!(id, CanId { priority: 6, pgn: 59904, source: 0x23, destination: 0x10 });
        assert_eq!(id.encode(), 0x18EA_1023);
        let tunnel = CanId { priority: 6, pgn: 130816, source: 100, destination: 255 };
        assert_eq!(CanId::decode(tunnel.encode()), tunnel);
        assert!(is_fast_packet(130816) && is_fast_packet(129029) && !is_fast_packet(129025) && !is_fast_packet(60928));
        assert!(is_fast_packet(126208) && is_fast_packet(130586) && is_fast_packet(126720) && !is_fast_packet(130306));
    }

    #[test]
    fn fast_packets_of_every_length_survive_the_trip() {
        for len in [0usize, 1, 6, 7, 13, 14, 100, 223] {
            let data: Vec<u8> = (0..len).map(|i| i as u8).collect();
            let frames = split(3, &data);
            assert_eq!(frames.len(), if len <= 6 { 1 } else { 1 + (len - 6).div_ceil(7) });
            assert_eq!(fast_packet_frame(3, &data, frames.len()), None);
            let id = CanId { priority: 6, pgn: 130816, source: 9, destination: 255 };
            let mut assembler = FastPackets::<4>::new();
            let mut out = None;
            for frame in &frames {
                assert!(out.is_none());
                out = assembler.push(&id, frame, 10).map(<[u8]>::to_vec);
            }
            assert_eq!(out, Some(data), "{len}");
        }
    }

    #[test]
    fn interleaved_senders_and_lost_frames() {
        let (a, b) = (CanId { priority: 6, pgn: 130816, source: 1, destination: 255 }, CanId { priority: 6, pgn: 130816, source: 2, destination: 255 });
        let (one, two) = (split(0, &[1; 20]), split(0, &[2; 20]));
        let mut assembler = FastPackets::<4>::new();
        assert_eq!(assembler.push(&a, &one[0], 0), None);
        assert_eq!(assembler.push(&b, &two[0], 0), None);
        assert_eq!(assembler.push(&a, &one[1], 1), None);
        assert_eq!(assembler.push(&b, &two[1], 1), None);
        assert_eq!(assembler.push(&b, &two[2], 2), Some(&[2; 20][..]));
        assert_eq!(assembler.push(&a, &one[2], 2), Some(&[1; 20][..]));
        // A frame missing: nothing comes out, and the next message is whole.
        assert_eq!(assembler.push(&a, &one[0], 10), None);
        assert_eq!(assembler.push(&a, &one[2], 11), None);
        let next = split(1, &[3; 10]);
        assert_eq!(assembler.push(&a, &next[0], 12), None);
        assert_eq!(assembler.push(&a, &next[1], 13), Some(&[3; 10][..]));
        // More senders than slots: the stalest message gives way, the rest complete.
        let mut small = FastPackets::<2>::new();
        let from = |source| CanId { priority: 6, pgn: 130816, source, destination: 255 };
        assert_eq!(small.push(&from(1), &one[0], 0), None);
        assert_eq!(small.push(&from(2), &one[0], 5), None);
        assert_eq!(small.push(&from(3), &one[0], 9), None);
        assert_eq!(small.push(&from(1), &one[1], 10), None, "sender 1 lost its slot");
        assert_eq!(small.push(&from(2), &one[1], 10), None);
        assert_eq!(small.push(&from(2), &one[2], 11), Some(&[1; 20][..]));
        assert_eq!(small.push(&from(3), &one[1], 11), None);
        assert_eq!(small.push(&from(3), &one[2], 12), Some(&[1; 20][..]));
        // Too slow: given up.
        assert_eq!(assembler.push(&a, &one[0], 100), None);
        assert_eq!(assembler.push(&a, &one[1], 2_000), None);
    }

    #[test]
    fn an_address_is_claimed_defended_and_given_up() {
        let mut claim = AddressClaim::new(5);
        let address = claim.source();
        assert!((100..=251).contains(&address));
        assert_eq!(claim.address(0), None);
        let (pgn, to, data) = claim.claim(1_000);
        assert_eq!((pgn, to, u64::from_le_bytes(data)), (PGN_ADDRESS_CLAIM, 255, claim.name()));
        assert_eq!(claim.address(1_100), None, "not ours before 250 ms passed");
        assert_eq!(claim.address(1_250), Some(address));

        let from = |source, pgn, destination| CanId { priority: 6, pgn, source, destination };
        // Somebody asks who is there.
        assert!(claim.heard(&from(7, PGN_ISO_REQUEST, 255), &[0x00, 0xEE, 0x00], 2_000).is_some());
        assert!(claim.heard(&from(7, PGN_ISO_REQUEST, 255), &[0x14, 0xF0, 0x01], 2_000).is_none());
        assert!(claim.heard(&from(7, PGN_ISO_REQUEST, 9), &[0x00, 0xEE, 0x00], 2_000).is_none());
        // A weaker name (larger number) wants our address: we say it again.
        let weaker = (claim.name() + 1).to_le_bytes();
        assert!(claim.heard(&from(address, PGN_ADDRESS_CLAIM, 255), &weaker, 3_000).is_some());
        assert_eq!(claim.source(), address);
        // A stronger one: we move and claim the next address.
        let stronger = (claim.name() - 1).to_le_bytes();
        assert!(claim.heard(&from(address, PGN_ADDRESS_CLAIM, 255), &stronger, 4_000).is_some());
        assert_ne!(claim.source(), address);
        assert_eq!(claim.address(4_100), None);
        assert!(claim.address(4_300).is_some());
        // Claims for other addresses are none of our business.
        assert!(claim.heard(&from(3, PGN_ADDRESS_CLAIM, 255), &stronger, 5_000).is_none());
    }
}
