// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! What both roles share at the application layer: addresses, values, exceptions and errors

pub(crate) mod bits;
/// Public constant values related to the Modbus specification
pub mod constants;
pub(crate) mod error;
pub(crate) mod exception;
pub(crate) mod function;
mod parse;
pub(crate) mod period;
mod serialize;
pub(crate) mod traits;
pub(crate) mod types;

pub use error::*;
pub use exception::*;
pub use period::*;
pub use types::*;
