// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! The server session core, which does no I/O and reads no clock: the I/O loop polls it, writes
//! the replies it offers, reads into the space it lends and hands it the units to run each
//! request on

mod action;
mod core;
mod handler;
#[cfg(test)]
mod harness;
pub(crate) mod request;
pub(crate) mod response;
mod types;
mod units;

#[cfg(test)]
mod request_model;
#[cfg(test)]
mod session_model;
#[cfg(test)]
mod shared_line;
#[cfg(test)]
mod tests;

pub use self::core::*;
pub use action::*;
pub use handler::*;
#[cfg(test)]
pub(crate) use harness::*;
pub use types::*;
pub use units::*;
