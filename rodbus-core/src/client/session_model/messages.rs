// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! The PDUs of requests and their answers (MODBUS Application Protocol Specification V1.1b3 6.1-6.6,
//! 6.11, 6.12), and what a request gets from one

use crate::app::error::RequestErrorKind;
use crate::app::exception::ExceptionCode;
use crate::app::types::strategies::{packed_bits, packed_registers};

/// What a sink gets
#[derive(Debug, PartialEq)]
pub(super) enum Event {
    /// The function, and each address with its value: a bit as 0 or 1, and for a write the two words
    /// of its request
    Values(u8, Vec<(u16, u16)>),
    /// A run succeeded
    Done,
    Failed(RequestErrorKind),
}

/// A PDU of a function code and two words
pub(super) fn words(function: u8, first: u16, second: u16) -> Vec<u8> {
    [&[function][..], &first.to_be_bytes(), &second.to_be_bytes()].concat()
}

/// The function code of a request, and the two words after it
fn parts(request: &[u8]) -> (u8, u16, u16) {
    let [function, a, b, c, d] = *request.first_chunk().unwrap();
    let [first, second] = [[a, b], [c, d]].map(u16::from_be_bytes);
    (function, first, second)
}

/// The addresses a read asks for
fn addresses(start: u16, count: u16) -> impl Iterator<Item = u16> {
    (start..=u16::MAX).take(count.into())
}

/// The answer to `request` of a device whose values depend on `seed`
pub(super) fn answer(request: &[u8], seed: u16) -> Vec<u8> {
    let (function, start, count) = parts(request);
    let values = addresses(start, count).map(|x| x.wrapping_mul(31) ^ seed.wrapping_mul(977));
    let data = match function {
        1 | 2 => packed_bits(&values.map(|x| x.count_ones() % 2 == 1).collect::<Vec<_>>()),
        3 | 4 => packed_registers(&values.collect::<Vec<_>>()),
        _ => return words(function, start, count),
    };
    [vec![function, data.len().try_into().unwrap()], data].concat()
}

/// Exceptions, by the code the peer sends for them
pub(super) const EXCEPTIONS: [(u8, ExceptionCode); 4] = [
    (0x02, ExceptionCode::IllegalDataAddress),
    (0x04, ExceptionCode::ServerDeviceFailure),
    (0x0B, ExceptionCode::GatewayTargetDeviceFailedToRespond),
    (0x7F, ExceptionCode::Unknown(0x7F)),
];

/// The exception response to `request` with `code`
pub(super) fn exception(request: &[u8], code: u8) -> Vec<u8> {
    vec![request[0] | 0x80, code]
}

/// What `request` gets from `pdu`, which over RTU may be the late answer to another one
pub(super) fn outcome(request: &[u8], pdu: &[u8]) -> Event {
    let (function, start, count) = parts(request);
    let thrown = EXCEPTIONS
        .iter()
        .find(|(code, _)| pdu == exception(request, *code));
    if let Some((_, exception)) = thrown {
        return Event::Failed(RequestErrorKind::Exception(*exception));
    }
    // whether it fits depends on the length of its values, and for a write on every byte
    let right = answer(request, 0);
    let fits = pdu.len() == right.len() && pdu[0] == function;
    if !fits || is_write(request) && pdu != right {
        return Event::Failed(RequestErrorKind::BadResponse);
    }
    let (bytes, addresses) = (&pdu[2..], addresses(start, count));
    match function {
        1 | 2 => {
            let bits = |byte: &u8| {
                (0..8).map({
                    let byte = *byte;
                    move |bit| u16::from(byte >> bit & 1)
                })
            };
            Event::Values(
                function,
                addresses.zip(bytes.iter().flat_map(bits)).collect(),
            )
        }
        3 | 4 => {
            let words = bytes.as_chunks().0.iter().map(|x| u16::from_be_bytes(*x));
            Event::Values(function, addresses.zip(words).collect())
        }
        _ => wrote(request),
    }
}

pub(super) fn is_write(request: &[u8]) -> bool {
    request[0] > 4
}

/// What a write that succeeds completes with
pub(super) fn wrote(request: &[u8]) -> Event {
    let (function, first, second) = parts(request);
    Event::Values(function, vec![(first, second)])
}
