// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! This repository's lints deny a dependency that a crate doesn't use, and an example gets every
//! dependency of its package. The examples name the ones they don't use here; your own code needs
//! none of this.

use {crc as _, proptest as _, scursor as _, thiserror as _};

#[cfg(feature = "log")]
use log as _;
#[cfg(feature = "serialization")]
use serde as _;
#[cfg(feature = "tracing")]
use tracing as _;
