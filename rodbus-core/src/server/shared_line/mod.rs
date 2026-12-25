// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! An RTU server on a line with other devices, whose requests and answers it hears too
//!
//! The server serves unit 1. A master takes turns with units 1, 2 and 8 and with all of them, and
//! units 2 and 8 answer it, refuse, or stay silent. The server has to run the master's writes to it
//! and to all units, each once and in order, answer the ones to it once the line was quiet for t3.5,
//! and do nothing else, however the bytes are cut into reads. Some of the other devices' registers
//! spell a whole write to unit 1.
//!
//! The line carries only what the devices sent. RTU doesn't tell frames apart by their content
//! alone, so a frame whose first bytes also have the CRC of a shorter one isn't generated.
//!
//! - `turns`: what the master and the other devices do
//! - `line`: what the server hears of that and when, and what it must do

mod line;
mod tests;
mod turns;
