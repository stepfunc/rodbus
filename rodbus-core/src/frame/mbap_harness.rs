// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! Test support shared by the MBAP framing's unit tests and its model tests

use scursor::WriteCursor;

use crate::app::error::FrameParseError;
use crate::app::traits::{FormatError, Serialize};
use crate::decode::DecodeLevel;
use crate::driver::MonotonicTime;
use crate::frame::{FrameHeader, FramedReader};
use crate::test_support::read_frames;

/// A message whose body is these bytes
pub(super) struct MockBody<'a> {
    pub(super) body: &'a [u8],
}

impl Serialize for MockBody<'_> {
    fn serialize(&self, cursor: &mut WriteCursor) -> Result<(), FormatError> {
        for b in self.body {
            cursor.write_u8(*b)?;
        }
        Ok(())
    }
}

/// What the reader produced for a frame or an error
#[derive(Debug, PartialEq)]
pub(super) enum Outcome {
    Frame {
        header: FrameHeader,
        payload: Vec<u8>,
    },
    Error(FrameParseError),
}

/// Gives the reader one chunk at a time, and collects what it produces, with the index of the
/// chunk that completed it, up to the first error. Time changes nothing for MBAP frames, so it
/// stands still.
pub(super) fn read_chunks(reader: &mut FramedReader, chunks: &[&[u8]]) -> Vec<(usize, Outcome)> {
    let mut outcomes = Vec::new();
    for (index, bytes) in chunks.iter().enumerate() {
        let now = MonotonicTime::default();
        for frame in read_frames(reader, bytes, now, DecodeLevel::nothing()) {
            match frame {
                Ok(frame) => outcomes.push((
                    index,
                    Outcome::Frame {
                        header: frame.header,
                        payload: frame.payload().to_vec(),
                    },
                )),
                Err(error) => {
                    outcomes.push((index, Outcome::Error(error)));
                    return outcomes;
                }
            }
        }
    }
    outcomes
}
