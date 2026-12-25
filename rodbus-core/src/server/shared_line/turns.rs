// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! What the master and the other devices do

use crc::{Crc, CRC_16_MODBUS};
use proptest::prelude::*;

use crate::app::types::Indexed;
use crate::test_support::{copy_into, rtu};

/// The unit the server serves
pub(super) const OURS: u8 = 1;

/// The register that only the writes spelled in other devices' answers name
pub(super) const SPELLED: u16 = 0x77;

/// One turn of the master
#[derive(Clone, Debug)]
pub(super) enum Turn {
    /// a request that is for the server, or two that it reads together
    Ours(Vec<Request>),
    /// a write to unit 1 that breaks off after this many bytes
    BrokenOff(usize),
    Other(Other),
}

/// A request that is for the server
#[derive(Clone, Copy, Debug)]
pub(super) enum Request {
    /// a write to a register of unit 1, which answers with the same bytes
    Write(Indexed<u16>),
    /// a write to a register of every unit, which nobody answers
    Broadcast(Indexed<u16>),
    /// a read of unit 1, which it refuses
    Refused,
}

/// The master sends a request to another unit
#[derive(Clone, Debug)]
pub(super) struct Other {
    pub(super) request: Vec<u8>,
    /// whether it sent the request before, without an answer
    pub(super) again: bool,
    /// what the master sends when it's tired of waiting, before the answer comes after all
    pub(super) moves_on: Option<Request>,
    /// after how many bytes the answer breaks off, to come again after a silence, if it does
    pub(super) breaks_off: Option<usize>,
    /// what the unit answers, unless it's gone
    pub(super) answer: Option<Vec<u8>>,
}

/// The frame of a write of `value` to the register at `index` of `unit`
pub(super) fn write_register(unit: u8, index: u16, value: u16) -> Vec<u8> {
    let [index_high, index_low] = index.to_be_bytes();
    let [high, low] = value.to_be_bytes();
    rtu(unit, &[0x06, index_high, index_low, high, low])
}

/// Whether some of the first bytes of `frame` are a whole frame too, by their CRC
pub(super) fn starts_with_another(frame: &[u8]) -> bool {
    let crc = Crc::<u16>::new(&CRC_16_MODBUS);
    let mut digest = crc.digest();
    frame.iter().enumerate().any(|(length, byte)| {
        let (_, rest) = frame.split_at_checked(length).unwrap();
        let crc = digest.clone().finalize().to_le_bytes();
        digest.update(&[*byte]);
        // the last two bytes are the frame's own CRC
        length >= 2 && rest.len() > 2 && rest.starts_with(&crc)
    })
}

/// The `size` bytes of some values, or a write to unit 1 among them where it fits
fn data(size: usize) -> impl Strategy<Value = Vec<u8>> {
    let spelled = write_register(OURS, SPELLED, 0xBEEF);
    let last = size.saturating_sub(spelled.len());
    let at = (0..=last, any::<bool>());
    (prop::collection::vec(any::<u8>(), size), at).prop_map(move |(mut data, (at, spell))| {
        if let Some(space) = data
            .get_mut(at..)
            .filter(|x| spell && x.len() >= spelled.len())
        {
            copy_into(space, &spelled);
        }
        data
    })
}

/// A read of values of `unit`, or a write of them, and what the unit answers. The largest are as large as
/// a frame can be
fn exchange(unit: u8) -> impl Strategy<Value = (Vec<u8>, Vec<u8>)> {
    let function = prop::sample::select(vec![0x01u8, 0x02, 0x03, 0x04, 0x0F, 0x10]);
    let size = prop_oneof![4 => 1usize..=10, 4 => 1usize..=80, 1 => Just(250)];
    (size, function, any::<u16>()).prop_flat_map(move |(size, function, address)| {
        let writes = matches!(function, 0x0F | 0x10);
        let size = if writes { size.min(246) } else { size };
        let bits = matches!(function, 0x01 | 0x02 | 0x0F);
        // a register takes two bytes
        let size = if bits { size } else { size.next_multiple_of(2) };
        let quantity = if bits {
            size.saturating_mul(8)
        } else {
            size / 2
        };
        data(size).prop_map(move |data| {
            let bytes = u8::try_from(data.len()).unwrap();
            let [high, low] = address.to_be_bytes();
            let [quantity_high, quantity_low] = u16::try_from(quantity).unwrap().to_be_bytes();
            let start = [function, high, low, quantity_high, quantity_low];
            if writes {
                let request = [&start[..], &[bytes], &data].concat();
                (rtu(unit, &request), rtu(unit, &start))
            } else {
                let answer = [&[function, bytes][..], &data].concat();
                (rtu(unit, &start), rtu(unit, &answer))
            }
        })
    })
}

/// A write of one register or coil of `unit`, which the unit answers with the same bytes
fn single_write(unit: u8) -> impl Strategy<Value = (Vec<u8>, Vec<u8>)> {
    let register = (any::<u16>(), any::<u16>())
        .prop_map(move |(index, value)| write_register(unit, index, value));
    let coil =
        any::<[u8; 2]>().prop_map(move |[high, low]| rtu(unit, &[0x05, high, low, 0xFF, 0x00]));
    prop_oneof![register, coil].prop_map(|request| (request.clone(), request))
}

/// Some are the same as others
fn request() -> impl Strategy<Value = Request> {
    let index = prop::sample::select(vec![0x10, 0x20]);
    let value = prop_oneof![any::<u16>(), Just(7)];
    let write = (index, value).prop_map(|(index, value)| Indexed::new(index, value));
    prop_oneof![
        2 => write.clone().prop_map(Request::Write),
        2 => write.prop_map(Request::Broadcast),
        1 => Just(Request::Refused),
    ]
}

fn other() -> impl Strategy<Value = Other> {
    let exchange = prop::sample::select(vec![2u8, 8])
        .prop_flat_map(|unit| prop_oneof![4 => exchange(unit), 1 => single_write(unit)])
        .prop_filter("a frame that starts with another", |(request, answer)| {
            !starts_with_another(request) && !starts_with_another(answer)
        });
    (
        exchange,
        0..10u8,
        prop::bool::weighted(0.25),
        prop::option::weighted(0.1, request()),
        prop::option::weighted(0.1, prop_oneof![Just(1), 1..255usize]),
    )
        .prop_map(|((request, answer), how, again, moves_on, breaks_off)| {
            let answer = match how {
                0 => None,
                1 => Some(rtu(request[0], &[request[1] | 0x80, 0x02])),
                _ => Some(answer),
            };
            Other {
                request,
                again,
                moves_on,
                breaks_off,
                answer,
            }
        })
}

pub(super) fn turn() -> impl Strategy<Value = Turn> {
    prop_oneof![
        5 => prop::collection::vec(request(), 1..=2).prop_map(Turn::Ours),
        1 => (1..8usize).prop_map(Turn::BrokenOff),
        8 => other().prop_map(Turn::Other),
    ]
}
