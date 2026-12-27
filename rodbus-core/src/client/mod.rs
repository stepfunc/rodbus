// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! The client session core, which does no I/O and reads no clock: the I/O loop polls it, hands it
//! requests while it has room, writes the frames it offers and reads into the space it lends. It
//! completes each request inside a poll

mod action;
mod completion;
mod core;
#[cfg(test)]
mod harness;
mod options;
mod read_set;
#[cfg(test)]
mod recording;
mod request;
pub(crate) mod requests;
#[cfg(test)]
mod response_model;
#[cfg(test)]
mod session_model;
#[cfg(test)]
mod tests;

pub use self::core::*;
pub use action::*;
pub use completion::*;
#[cfg(test)]
pub(crate) use harness::*;
pub use options::*;
pub use read_set::*;
#[cfg(test)]
pub(crate) use recording::*;
pub use request::*;
pub use requests::write_multiple::*;
