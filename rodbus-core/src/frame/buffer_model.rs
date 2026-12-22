// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! The read buffer against a model: a bounded queue of the unread bytes

use alloc::collections::VecDeque;

use proptest::prelude::*;

use crate::frame::buffer::ReadBuffer;

const CAPACITY: usize = crate::frame::constants::MAX_FRAME_LENGTH;

/// `count` bytes counting up from `first` and wrapping, so that any 256 in a row differ
fn counting(first: u8, count: usize) -> Vec<u8> {
    core::iter::successors(Some(first), |x| Some(x.wrapping_add(1)))
        .take(count)
        .collect()
}

#[derive(Clone, Debug)]
enum Op {
    /// offer the next this many bytes of a counter that wraps, as a read would
    Fill(usize),
    Consume(usize),
    Peek,
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        3 => (0usize..=300).prop_map(Op::Fill),
        3 => prop_oneof![4 => 0usize..=300, 1 => Just(0), 1 => Just(usize::MAX)]
            .prop_map(Op::Consume),
        2 => Just(Op::Peek),
    ]
}

/// the buffer behaves as a queue of the unread bytes, holding up to `CAPACITY`
fn check(ops: &[Op]) -> Result<(), TestCaseError> {
    let mut buffer = ReadBuffer::new();
    let mut model: VecDeque<u8> = VecDeque::new();
    let mut next: u8 = 0;
    for op in ops {
        match *op {
            Op::Fill(count) => {
                let chunk = counting(next, count);
                let room = CAPACITY.saturating_sub(model.len());
                let taken = buffer.fill(&chunk);
                prop_assert!(taken <= count.min(room), "took {taken} of {count}");
                // a read with room in the buffer never sees an empty space
                if count > 0 && room > 0 {
                    prop_assert!(taken > 0, "took nothing with {room} free");
                }
                let taken = chunk.get(..taken).unwrap_or_default();
                model.extend(taken);
                next = taken.last().map_or(next, |x| x.wrapping_add(1));
            }
            Op::Consume(count) => {
                // more than is buffered consumes what is
                model = core::mem::take(&mut model)
                    .into_iter()
                    .skip(count)
                    .collect();
                buffer.consume(count);
            }
            Op::Peek => {
                prop_assert_eq!(buffer.peek(), model.make_contiguous());
            }
        }
        prop_assert_eq!(buffer.len(), model.len());
        prop_assert_eq!(buffer.is_empty(), model.is_empty());
    }
    prop_assert_eq!(buffer.peek(), model.make_contiguous());
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn read_buffer_behaves_as_a_bounded_byte_queue(
        ops in prop::collection::vec(op(), 0..=32),
    ) {
        check(&ops)?;
    }
}
