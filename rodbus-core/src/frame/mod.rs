// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! Reading and writing frames: MBAP over TCP, and RTU with its CRC and timing

pub(crate) mod buffer;
#[cfg(test)]
mod buffer_model;
pub(crate) mod crc;
mod framing;
pub(crate) mod line;
pub(crate) mod mbap;
#[cfg(test)]
mod mbap_harness;
#[cfg(test)]
mod mbap_model;
pub(crate) mod rtu;
#[cfg(test)]
mod rtu_harness;
#[cfg(test)]
mod rtu_model;
pub(crate) mod timing;
#[cfg(test)]
mod timing_model;

pub(crate) use framing::*;
