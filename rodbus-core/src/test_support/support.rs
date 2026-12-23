// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! Test support shared by the framing, the session cores and the I/O code: PDUs and frames, reads
//! into a reader, and the watchdog's thread. None of it needs a runtime

use core::time::Duration;
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crate::app::error::{FrameParseError, InternalError};
use crate::app::traits::{FormatError, Loggable, Serialize};
use crate::app::types::Indexed;
use crate::decode::{AppDecodeLevel, DecodeLevel};
use crate::driver::MonotonicTime;
use crate::frame::{Frame, FramedReader};

use scursor::WriteCursor;

/// Single coil writes and their bytes, from the example of MODBUS Application Protocol
/// Specification V1.1b3 6.5 with the coil both on and off
pub(crate) const SINGLE_COIL_WRITES: [(Indexed<bool>, [u8; 4]); 2] = [
    (
        Indexed {
            index: 0x00AC,
            value: true,
        },
        [0x00, 0xAC, 0xFF, 0x00],
    ),
    (
        Indexed {
            index: 0x00AC,
            value: false,
        },
        [0x00, 0xAC, 0x00, 0x00],
    ),
];

/// A single register write and its bytes, from the example of MODBUS Application Protocol
/// Specification V1.1b3 6.6
pub(crate) const SINGLE_REGISTER_WRITE: (Indexed<u16>, [u8; 4]) = (
    Indexed {
        index: 0x0001,
        value: 0x0003,
    },
    [0x00, 0x01, 0x00, 0x03],
);

/// The PDU of a read of the holding register at 0x10
pub(crate) const READ_REGISTER: [u8; 5] = [0x03, 0x00, 0x10, 0x00, 0x01];

/// The PDU of the response to [`READ_REGISTER`] when the register holds `value`
pub(crate) const fn register_value(value: u16) -> [u8; 4] {
    let [high, low] = value.to_be_bytes();
    [0x03, 0x02, high, low]
}

/// How long a test may run in wall-clock time before its watchdog fails it
pub(crate) const WATCHDOG: Duration = Duration::from_secs(30);

/// How long a test may take to fail after [`WATCHDOG`] expires before the process is aborted
const ABORT_GRACE: Duration = Duration::from_secs(5);

/// Start the thread of a watchdog for the test running on this thread: once [`WATCHDOG`]
/// expires it calls `expired`, and it aborts the process if the test still hasn't finished
/// [`ABORT_GRACE`] later. The test finishes when the guard returned drops
pub(crate) fn arm<E: FnOnce() + Send + 'static>(expired: E) -> Finished {
    let name = std::thread::current()
        .name()
        .unwrap_or("<unnamed>")
        .to_owned();
    let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
    let settled = Arc::new(AtomicBool::new(false));
    let finished = Finished {
        settled: settled.clone(),
        _wake: done_tx,
    };
    std::thread::spawn(move || {
        use std::sync::mpsc::RecvTimeoutError;
        if done_rx.recv_timeout(WATCHDOG) != Err(RecvTimeoutError::Timeout) {
            return;
        }
        expired();
        if done_rx.recv_timeout(ABORT_GRACE) != Err(RecvTimeoutError::Timeout) {
            return;
        }
        // the test may finish after the timeout, so only abort if it hasn't settled first
        if settled.swap(true, Ordering::SeqCst) {
            return;
        }
        // the test harness captures eprintln!, and the capture is lost when aborting
        drop(writeln!(
            std::io::stderr(),
            "test {name} didn't finish within {WATCHDOG:?} of wall-clock time, \
             and didn't fail within {ABORT_GRACE:?} more; aborting"
        ));
        std::process::abort();
    });
    finished
}

/// Settles a watchdog when the test finishes, panics or is dropped, so the watchdog thread
/// can't abort the process afterwards, then wakes the thread by dropping the sender
pub(crate) struct Finished {
    settled: Arc<AtomicBool>,
    _wake: std::sync::mpsc::Sender<()>,
}

impl Drop for Finished {
    fn drop(&mut self) {
        self.settled.store(true, Ordering::SeqCst);
    }
}

/// The framing a session runs over
#[derive(Copy, Clone, Debug, PartialEq)]
pub(crate) enum Link {
    Tcp,
    Rtu,
}

/// A frame carrying `pdu` to or from `unit` over `link`; `tx_id` is used by MBAP only
pub(crate) fn frame(link: Link, tx_id: u16, unit: u8, pdu: &[u8]) -> Vec<u8> {
    match link {
        Link::Tcp => mbap(tx_id, unit, pdu),
        Link::Rtu => rtu(unit, pdu),
    }
}

/// An MBAP frame carrying `pdu` to or from `unit`, with transaction id `tx_id`
pub(crate) fn mbap(tx_id: u16, unit: u8, pdu: &[u8]) -> Vec<u8> {
    let [tx_high, tx_low] = tx_id.to_be_bytes();
    // the length counts the unit id and the PDU
    let mut unit_and_pdu = vec![unit];
    unit_and_pdu.extend_from_slice(pdu);
    let [len_high, len_low] = u16::try_from(unit_and_pdu.len()).unwrap().to_be_bytes();
    let mut frame = vec![tx_high, tx_low, 0, 0, len_high, len_low];
    frame.extend_from_slice(&unit_and_pdu);
    frame
}

/// `frame` followed by its CRC-16/MODBUS, low byte first, as an RTU frame ends
///
/// This builds its CRC with the crc crate rather than the one the RTU framing uses, so tests
/// don't check the framing against itself.
pub(crate) fn with_crc(frame: &[u8]) -> Vec<u8> {
    let crc = crc::Crc::<u16>::new(&crc::CRC_16_MODBUS).checksum(frame);
    frame.iter().copied().chain(crc.to_le_bytes()).collect()
}

/// An RTU frame carrying `pdu` to or from `unit`
pub(crate) fn rtu(unit: u8, pdu: &[u8]) -> Vec<u8> {
    with_crc(&[&[unit], pdu].concat())
}

/// t3.5 at 9600 baud, in whole nanoseconds
pub(crate) const T3_5_AT_9600: Duration = Duration::from_nanos(4_010_415);

/// One character time at 9600 baud, in whole nanoseconds
pub(crate) const CHAR_TIME_AT_9600: Duration = Duration::from_nanos(1_145_833);

/// Copy as many of `bytes` as fit into `space`, as a read would; returns how many
pub(crate) fn copy_into(space: &mut [u8], bytes: &[u8]) -> usize {
    space
        .iter_mut()
        .zip(bytes)
        .map(|(dest, src)| *dest = *src)
        .count()
}

/// Splits `stream` into chunks of the given sizes, starting over at the first when they run out
pub(crate) fn split<'a>(mut stream: &'a [u8], sizes: &[usize]) -> Vec<&'a [u8]> {
    let mut chunks = Vec::new();
    for size in sizes.iter().cycle() {
        if stream.is_empty() {
            break;
        }
        let (chunk, rest) = stream.split_at_checked(*size).unwrap_or((stream, &[]));
        chunks.push(chunk);
        stream = rest;
    }
    chunks
}

/// What `reader` produces once `bytes` arrive at `now`: each whole frame, up to the first error
///
/// Bytes past the reader's free space are read in parts, as they wait in a socket or a port's
/// receive buffer. Without bytes, the reader is only asked for a frame at `now`.
pub(crate) fn read_frames(
    reader: &mut FramedReader,
    mut bytes: &[u8],
    now: MonotonicTime,
    level: DecodeLevel,
) -> Vec<Result<Frame, FrameParseError>> {
    let mut frames = Vec::new();
    loop {
        let count = copy_into(reader.space(), bytes);
        assert!(count > 0 || bytes.is_empty(), "no space to read into");
        reader.received(count, now);
        bytes = &bytes[count..];
        while let Some(frame) = reader.next(now, level).transpose() {
            let failed = frame.is_err();
            frames.push(frame);
            if failed {
                return frames;
            }
        }
        if bytes.is_empty() {
            return frames;
        }
    }
}

/// A body that can't be formatted, which fails once part of it is written
pub(crate) struct FailingMessage;

impl Serialize for FailingMessage {
    fn serialize(&self, cursor: &mut WriteCursor) -> Result<(), FormatError> {
        cursor.write_u8(0xAA)?;
        Err(InternalError::BadSeekOperation.into())
    }
}

impl Loggable for FailingMessage {
    fn log(
        &self,
        _bytes: &[u8],
        _level: AppDecodeLevel,
        _f: &mut core::fmt::Formatter,
    ) -> core::fmt::Result {
        Ok(())
    }
}
