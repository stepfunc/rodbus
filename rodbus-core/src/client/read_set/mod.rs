// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! A set of reads that a channel runs with one call, and the values it returns together

#[cfg(test)]
mod model;
mod plan;
mod set;
#[cfg(test)]
mod tests;
mod values;

pub use plan::*;
pub use set::*;
pub use values::*;
