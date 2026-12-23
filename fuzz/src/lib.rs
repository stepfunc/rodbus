// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! Fuzz targets for `rodbus`, for what its no-panic proof doesn't cover: whether the sessions behave,
//! the text they log, and the parser of the role in a client's certificate
//!
//! Each target lives in a module of this crate, and a file in `fuzz_targets` hands it the fuzzer's
//! input. The session targets run `rodbus-core` through its public API and speak to it in bytes, which
//! [`wire`] frames and checks independently of the core.

pub mod client;
mod log;
// its way into the parser is only there in fuzzing builds
#[cfg(fuzzing)]
pub mod role;
pub mod server;
mod wire;
