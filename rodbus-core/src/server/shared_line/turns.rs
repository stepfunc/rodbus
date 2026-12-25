// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! What the master and the other devices do

use crc::{Crc, CRC_16_MODBUS};
use proptest::prelude::*;

use crate::test_support::{copy_into, rtu};

/// The unit the server serves
pub(super) const OURS: u8 = 1;

/// The register that only the writes spelled in other devices' answers name
pub(super) const SPELLED: u16 = 0x77;

/// One turn of the master
#[derive(Clone, Debug)]
pub(super) enum Turn {
    Write(Write),
    /// two writes, the second to unit 1, that the server reads together
    Together(Write, u16),
    /// a write to unit 1 that breaks off after this many bytes
    BrokenOff(usize),
    Other(Other),
}

/// The master writes a value to a register that the server has
#[derive(Clone, Copy, Debug)]
pub(super) enum Write {
    /// of unit 1, which answers with the same bytes
    Ours(u16),
    /// of every unit, which nobody answers
    Broadcast(u16),
}

/// The master sends a request to another unit
#[derive(Clone, Debug)]
pub(super) struct Other {
    pub(super) request: Vec<u8>,
    /// whether it sent the request before, without an answer
    pub(super) again: bool,
    /// what the master writes when it's tired of waiting, before the answer comes after all
    pub(super) moves_on: Option<Write>,
    /// whether the answer breaks off after its first byte, and comes again after a silence
    pub(super) stutters: bool,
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

/// The values of `count` registers, or a write to unit 1 among them where it fits
fn registers(count: usize) -> impl Strategy<Value = Vec<u8>> {
    let spelled = write_register(OURS, SPELLED, 0xBEEF);
    let size = count.saturating_mul(2);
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

/// A read of registers of `unit`, or of as many bytes of bits, or a write of them, and what the unit
/// answers. The largest is as large as a frame can be
fn exchange(unit: u8) -> impl Strategy<Value = (Vec<u8>, Vec<u8>)> {
    let function = prop::sample::select(vec![0x01u8, 0x02, 0x03, 0x04, 0x0F, 0x10]);
    let count = prop_oneof![4 => 1usize..=5, 4 => 1usize..=40, 1 => Just(125)];
    (count, function, any::<u16>()).prop_flat_map(move |(count, function, address)| {
        let writes = matches!(function, 0x0F | 0x10);
        let count = if writes { count.min(123) } else { count };
        registers(count).prop_map(move |data| {
            let bytes = u8::try_from(data.len()).unwrap();
            let bits = matches!(function, 0x01 | 0x02 | 0x0F);
            let quantity = if bits {
                count.saturating_mul(16)
            } else {
                count
            };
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

fn write() -> impl Strategy<Value = Write> {
    prop_oneof![
        any::<u16>().prop_map(Write::Ours),
        any::<u16>().prop_map(Write::Broadcast),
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
        prop::option::weighted(0.1, write()),
        prop::bool::weighted(0.1),
    )
        .prop_map(|((request, answer), how, again, moves_on, stutters)| {
            let answer = match how {
                0 => None,
                1 => Some(rtu(request[0], &[request[1] | 0x80, 0x02])),
                _ => Some(answer),
            };
            Other {
                request,
                again,
                moves_on,
                stutters,
                answer,
            }
        })
}

pub(super) fn turn() -> impl Strategy<Value = Turn> {
    prop_oneof![
        4 => write().prop_map(Turn::Write),
        1 => (write(), any::<u16>()).prop_map(|(first, second)| Turn::Together(first, second)),
        1 => (1..8usize).prop_map(Turn::BrokenOff),
        8 => other().prop_map(Turn::Other),
    ]
}
