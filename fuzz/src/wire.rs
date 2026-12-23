// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! Modbus frames, made and read independently of `rodbus-core`, and the pipe that hands a session
//! their bytes

use std::collections::VecDeque;
use std::time::Duration;

use arbitrary::{Arbitrary, Result, Unstructured};
use rodbus_core::driver::{Core, MonotonicTime, Read};

/// How many polls a session may take between two things that happen to it, which only one that is
/// stuck exceeds
const MAX_POLLS: usize = 5_000;

/// The CRC of an RTU frame, a bit at a time
fn crc(bytes: &[u8]) -> [u8; 2] {
    let mut crc = 0xFFFFu16;
    for byte in bytes {
        crc ^= u16::from(*byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0xA001
            } else {
                crc >> 1
            };
        }
    }
    crc.to_le_bytes()
}

/// `pdu` in an RTU frame
pub(crate) fn rtu(unit: u8, pdu: &[u8]) -> Vec<u8> {
    let mut frame = vec![unit];
    frame.extend(pdu);
    frame.extend(crc(&frame));
    frame
}

/// `pdu` in a TCP frame
pub(crate) fn mbap(tx_id: u16, unit: u8, pdu: &[u8]) -> Vec<u8> {
    let length = u16::try_from(pdu.len() + 1).unwrap();
    let mut frame = Vec::new();
    for field in [tx_id, 0, length] {
        frame.extend(field.to_be_bytes());
    }
    frame.push(unit);
    frame.extend(pdu);
    frame
}

/// The unit and the PDU of `frame`, which must be one whole RTU frame
pub(crate) fn open_rtu(frame: &[u8]) -> (u8, &[u8]) {
    let (body, check) = frame.split_at(frame.len().checked_sub(2).expect("a frame too short"));
    assert_eq!(crc(body), check, "a frame with a bad CRC: {frame:02X?}");
    let (unit, pdu) = body.split_first().expect("a frame without a unit");
    (*unit, pdu)
}

/// A TCP frame received
#[derive(Debug, PartialEq)]
pub(crate) struct Adu {
    pub(crate) tx_id: u16,
    pub(crate) unit: u8,
    pub(crate) pdu: Vec<u8>,
}

/// A TCP stream's header that isn't Modbus, which ends the session
#[derive(Debug, PartialEq)]
pub(crate) struct BadHeader;

/// The bytes of a TCP stream that aren't yet a whole frame
#[derive(Default)]
pub(crate) struct Stream(Vec<u8>);

impl Stream {
    pub(crate) fn extend(&mut self, bytes: &[u8]) {
        self.0.extend(bytes);
    }

    /// The next whole frame, or a bad header as soon as it's complete
    pub(crate) fn next(&mut self) -> Result<Option<Adu>, BadHeader> {
        let Some([tx_0, tx_1, protocol_0, protocol_1, length_0, length_1, unit]) =
            self.0.first_chunk().copied()
        else {
            return Ok(None);
        };
        let length = usize::from(u16::from_be_bytes([length_0, length_1]));
        if [protocol_0, protocol_1] != [0, 0] || !(1..=254).contains(&length) {
            return Err(BadHeader);
        }
        if self.0.len() < 6 + length {
            return Ok(None);
        }
        let pdu = self.0.drain(..6 + length).skip(7).collect();
        Ok(Some(Adu {
            tx_id: u16::from_be_bytes([tx_0, tx_1]),
            unit,
            pdu,
        }))
    }
}

/// How a session's I/O goes, over and over
#[derive(Arbitrary, Debug)]
pub(crate) struct Pace {
    /// how many bytes each read takes
    chunks: Vec<u8>,
    /// whether what a poll asks for isn't done, a bit for each poll: the next must ask for it again
    skips: u8,
}

/// The bytes on their way to a session, and its clock
pub(crate) struct Pipe {
    pending: VecDeque<u8>,
    chunks: Vec<u8>,
    skips: u8,
    reads: usize,
    polls: usize,
    pub(crate) now: MonotonicTime,
}

impl Pipe {
    pub(crate) fn new(pace: &Pace) -> Self {
        Self {
            pending: VecDeque::new(),
            chunks: pace.chunks.clone(),
            // some polls are answered, or the session would never go on
            skips: pace.skips & 0x7F,
            reads: 0,
            polls: 0,
            now: MonotonicTime::default(),
        }
    }

    pub(crate) fn push(&mut self, bytes: &[u8]) {
        self.pending.extend(bytes);
        self.polls = 0;
    }

    /// Count a poll, which a session that is stuck makes too many of, and return whether to skip what
    /// it asks for
    pub(crate) fn count_poll(&mut self) -> bool {
        self.polls += 1;
        assert!(self.polls < MAX_POLLS, "the session is stuck");
        self.skips >> (self.polls % 8) & 1 == 1
    }

    /// The time `duration` from now
    pub(crate) fn after(&self, duration: Duration) -> MonotonicTime {
        MonotonicTime::from_elapsed(self.now.elapsed() + duration)
    }

    /// Let the time pass until `time`, unless it's past
    pub(crate) fn wait_until(&mut self, time: MonotonicTime) {
        if time > self.now {
            self.now = time;
            self.polls = 0;
        }
    }

    /// Read what is pending into the space `read` lends, or nothing if this poll is to `skip`, and
    /// return whether anything was pending
    pub(crate) fn read<C: Core>(&mut self, mut read: Read<'_, C>, skip: bool) -> bool {
        if self.pending.is_empty() {
            return false;
        }
        if skip {
            read.received(0, self.now);
            return true;
        }
        let chunk = match self.chunks.len() {
            0 => usize::MAX,
            len => usize::from(self.chunks[self.reads % len]) + 1,
        };
        self.reads += 1;
        let space = read.space();
        assert!(!space.is_empty(), "a read without space");
        let count = chunk.min(space.len()).min(self.pending.len());
        for (to, from) in space.iter_mut().zip(self.pending.drain(..count)) {
            *to = from;
        }
        read.received(count, self.now);
        true
    }
}

/// The start and the quantity at the front of a request or of the answer to a write
pub(crate) fn words(first: u16, second: u16) -> [u8; 4] {
    let ([a, b], [c, d]) = (first.to_be_bytes(), second.to_be_bytes());
    [a, b, c, d]
}

/// `bits` packed eight to a byte, the first in the lowest bit
pub(crate) fn pack(bits: &[bool]) -> Vec<u8> {
    let byte = |bits: &[bool]| {
        bits.iter()
            .rev()
            .fold(0, |byte, bit| byte << 1 | u8::from(*bit))
    };
    bits.chunks(8).map(byte).collect()
}

/// The first `count` bits packed in `bytes`
pub(crate) fn unpack(bytes: &[u8], count: usize) -> Vec<bool> {
    let bits = bytes
        .iter()
        .flat_map(|byte| (0..8).map(move |i| byte >> i & 1 == 1));
    bits.take(count).collect()
}

/// How many values a request is for: often next to a limit, where a mistake would be
#[derive(Clone, Copy, Debug)]
pub(crate) struct Count(pub(crate) u16);

impl<'a> Arbitrary<'a> for Count {
    fn arbitrary(u: &mut Unstructured<'a>) -> Result<Self> {
        const LIMITS: [u16; 8] = [0, 8, 123, 125, 1968, 2000, 0x8000, 0xFFFF];
        let choice: u8 = u.arbitrary()?;
        Ok(Self(if choice < 192 {
            let limit = LIMITS[usize::from(choice % 8)];
            // from two below the limit to two above it
            limit
                .wrapping_add(u16::from(choice / 8 % 5))
                .wrapping_sub(2)
        } else {
            u.int_in_range(0..=2100)?
        }))
    }
}

/// The address a request starts at: any, or often one as far from the last as a [`Count`] says
#[derive(Clone, Copy, Debug)]
pub(crate) struct Address(pub(crate) u16);

impl<'a> Arbitrary<'a> for Address {
    fn arbitrary(u: &mut Unstructured<'a>) -> Result<Self> {
        Ok(Self(match u.arbitrary()? {
            true => u.arbitrary()?,
            false => 0u16.wrapping_sub(Count::arbitrary(u)?.0),
        }))
    }
}

/// `count` values that `seed` gives, at most a few more than any request may write
pub(crate) fn values(count: Count, seed: u8) -> Vec<u16> {
    let value = |i: u16| (i ^ u16::from(seed)).wrapping_mul(0x9E37);
    (0..count.0.min(2100)).map(value).collect()
}

/// `values` as coils
pub(crate) fn coils(values: &[u16]) -> Vec<bool> {
    values.iter().map(|x| x & 0x100 != 0).collect()
}

/// `pdu` with `padding` more bytes, as far as the largest PDU goes
pub(crate) fn padded(pdu: &[u8], padding: u8) -> Vec<u8> {
    let mut pdu = pdu.to_vec();
    pdu.resize(pdu.len() + usize::from(padding), padding);
    pdu.truncate(253);
    pdu
}
