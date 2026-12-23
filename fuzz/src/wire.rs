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

/// How many polls a session may take without reading, writing or time passing, which only one that is
/// stuck exceeds
const MAX_POLLS: usize = 5_000;

/// The silence that ends a partial RTU frame, at every rate a case uses
const SILENCE: Duration = Duration::from_millis(50);

/// `crc` with one more byte, a bit at a time
fn crc_with(mut crc: u16, byte: u8) -> u16 {
    crc ^= u16::from(byte);
    for _ in 0..8 {
        crc = if crc & 1 == 1 {
            (crc >> 1) ^ 0xA001
        } else {
            crc >> 1
        };
    }
    crc
}

/// The CRC of an RTU frame
pub(crate) fn crc(bytes: &[u8]) -> [u8; 2] {
    let crc = bytes.iter().fold(0xFFFF, |crc, byte| crc_with(crc, *byte));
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
    /// how many milliseconds pass between two reads of what was sent at once, fewer than [`SILENCE`]
    read_delay: u8,
    /// how many milliseconds pass before the poll after the last of them
    poll_delay: u8,
    /// how many milliseconds a write takes
    write_delay: u8,
}

/// When a serial line is quiet
struct Line {
    /// how long a character takes, 11 bits
    char_time: Duration,
    /// t3.5, the quiet time before a frame
    gap: Duration,
    quiet_from: MonotonicTime,
}

/// The bytes on their way to a session, and its clock
pub(crate) struct Pipe {
    pending: VecDeque<u8>,
    chunks: Vec<u8>,
    skips: u8,
    read_delay: Duration,
    poll_delay: Duration,
    write_delay: Duration,
    line: Option<Line>,
    reads: usize,
    polls: usize,
    pub(crate) now: MonotonicTime,
}

/// The time `duration` after `time`
pub(crate) fn later(time: MonotonicTime, duration: Duration) -> MonotonicTime {
    MonotonicTime::from_elapsed(time.elapsed() + duration)
}

impl Pipe {
    /// A pipe over TCP, or on a serial line at `baud_rate`
    pub(crate) fn new(pace: &Pace, baud_rate: Option<u32>) -> Self {
        let line = baud_rate.map(|rate| {
            let char_time = Duration::from_secs(11) / rate;
            Line {
                char_time,
                gap: match rate {
                    0..=19_200 => char_time * 35 / 10,
                    _ => Duration::from_micros(1750),
                },
                quiet_from: MonotonicTime::default(),
            }
        });
        let ms = |ms: u8| Duration::from_millis(ms.into());
        Self {
            pending: VecDeque::new(),
            chunks: pace.chunks.clone(),
            // some polls are answered, or the session would never go on
            skips: pace.skips & 0x7F,
            read_delay: ms(pace.read_delay % 50),
            poll_delay: ms(pace.poll_delay),
            write_delay: ms(pace.write_delay),
            line,
            reads: 0,
            polls: 0,
            now: MonotonicTime::default(),
        }
    }

    pub(crate) fn push(&mut self, bytes: &[u8]) {
        self.pending.extend(bytes);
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
        later(self.now, duration)
    }

    /// Let the time pass until `time`, unless it's past
    pub(crate) fn wait_until(&mut self, time: MonotonicTime) {
        if time > self.now {
            self.now = time;
            self.polls = 0;
        }
    }

    /// Wait until `ready_at`, when the session says that the line is ready for its next frame
    pub(crate) fn wait_for_line(&mut self, ready_at: MonotonicTime) {
        assert!(ready_at > self.now, "a pause that's over");
        assert_eq!(Some(ready_at), self.line_ready_at(), "the wrong pause");
        self.wait_until(ready_at);
    }

    /// On a serial line, when the next frame may start
    fn line_ready_at(&self) -> Option<MonotonicTime> {
        let line = self.line.as_ref()?;
        Some(later(line.quiet_from, line.gap))
    }

    /// Write `length` bytes, which takes a while, and return when the last is sent. A serial line sends
    /// them once they're written
    pub(crate) fn write(&mut self, length: usize) -> MonotonicTime {
        assert!(
            self.line_ready_at()
                .is_none_or(|ready_at| ready_at <= self.now),
            "a frame too soon after the last"
        );
        self.now = self.after(self.write_delay);
        self.polls = 0;
        let Some(line) = &mut self.line else {
            return self.now;
        };
        line.quiet_from = later(self.now, line.char_time * length as u32);
        line.quiet_from
    }

    /// Read what is pending into the space `read` lends, or nothing if this poll is to `skip`. Returns
    /// what was read, or `None` if nothing is pending
    pub(crate) fn read<C: Core>(&mut self, mut read: Read<'_, C>, skip: bool) -> Option<Vec<u8>> {
        if self.pending.is_empty() {
            return None;
        }
        if skip {
            read.received(0, self.now);
            return Some(Vec::new());
        }
        let chunk = match self.chunks.len() {
            0 => usize::MAX,
            len => usize::from(self.chunks[self.reads % len]) + 1,
        };
        self.reads += 1;
        self.polls = 0;
        let space = read.space();
        assert!(!space.is_empty(), "a read without space");
        let count = chunk.min(space.len()).min(self.pending.len());
        let bytes: Vec<u8> = self.pending.drain(..count).collect();
        space[..count].copy_from_slice(&bytes);
        read.received(count, self.now);
        if let Some(line) = &mut self.line {
            line.quiet_from = line.quiet_from.max(self.now);
        }
        self.now = self.after(match self.pending.is_empty() {
            true => self.poll_delay,
            false => self.read_delay,
        });
        Some(bytes)
    }
}

/// What arrived on a serial line since some event, and what of it a reader can't misread
pub(crate) struct Arrived {
    bytes: Vec<u8>,
    /// how much arrived before a silence that may have cut a frame
    whole: Option<usize>,
    last: MonotonicTime,
}

impl Arrived {
    pub(crate) fn new() -> Self {
        Self {
            bytes: Vec::new(),
            whole: None,
            last: MonotonicTime::default(),
        }
    }

    /// `bytes` were read at `now`
    pub(crate) fn extend(&mut self, bytes: &[u8], now: MonotonicTime) {
        if bytes.is_empty() {
            return;
        }
        if self.whole.is_none() && now >= later(self.last, SILENCE) {
            let read: usize = self.answers().iter().map(|(_, pdu)| pdu.len() + 3).sum();
            self.whole = (read < self.bytes.len()).then_some(read);
        }
        self.bytes.extend(bytes);
        self.last = now;
    }

    /// The units and the PDUs of the answers in front, up to anything else
    pub(crate) fn answers(&self) -> Vec<(u8, &[u8])> {
        let mut bytes = &self.bytes[..self.whole.unwrap_or(self.bytes.len())];
        let mut answers = Vec::new();
        while let Some((frame, rest)) = answer_length(bytes).and_then(|x| bytes.split_at_checked(x))
        {
            if crc(frame) != [0, 0] {
                break;
            }
            answers.push((frame[0], &frame[1..frame.len() - 2]));
            bytes = rest;
        }
        answers
    }

    /// The units and the PDUs of all that may be a frame, wherever it starts
    pub(crate) fn frames(&self) -> Vec<(u8, &[u8])> {
        frames(&self.bytes)
    }
}

/// How long the RTU frame of the answer that starts `bytes` is, by its function and byte count, if
/// that's known
fn answer_length(bytes: &[u8]) -> Option<usize> {
    let length = match (bytes.get(1)?, bytes.get(2)?) {
        (1..=4, count) => 5 + usize::from(*count),
        (5 | 6 | 15 | 16, _) => 8,
        (0x81..=0x86 | 0x8F | 0x90, _) => 5,
        _ => return None,
    };
    (length <= 256).then_some(length)
}

/// The units and the PDUs of all in `bytes` that may be an RTU frame, wherever it starts
pub(crate) fn frames(bytes: &[u8]) -> Vec<(u8, &[u8])> {
    let mut frames = Vec::new();
    for start in 0..bytes.len() {
        let rest = &bytes[start..bytes.len().min(start + 256)];
        let mut check = 0xFFFF;
        for (index, byte) in rest.iter().enumerate() {
            check = crc_with(check, *byte);
            // the CRC of a frame and its own CRC is zero
            if check == 0 && index >= 3 {
                frames.push((rest[0], &rest[1..index - 1]));
            }
        }
    }
    frames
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
