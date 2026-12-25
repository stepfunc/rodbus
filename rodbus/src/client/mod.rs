// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

/// persistent communication channel such as a TCP connection
pub(crate) mod channel;
pub(crate) mod connection;
mod host_addr;
pub(crate) mod listener;
pub(crate) mod message;
pub(crate) mod options;
pub(crate) mod queue;
pub(crate) mod run_state;
pub(crate) mod task;
mod tcp_client;
#[cfg(test)]
pub(crate) mod test_support;
mod write_multiple;

#[cfg(feature = "ffi")]
/// Only enabled for FFI builds
mod ffi_channel;

pub use channel::*;
pub use host_addr::*;
pub use listener::*;
pub use tcp_client::*;
pub use write_multiple::*;

pub use crate::retry::*;
#[doc(inline)]
pub use rodbus_core::client::{
    InvalidReadSet, ReadPlanOptions, ReadSet, ReadSetBuilder, ReadSetPlanner, ReadSetValues,
};

#[cfg(feature = "ffi")]
pub use ffi_channel::*;

#[cfg(feature = "serial")]
pub use crate::serial::client::RtuClient;

#[cfg(feature = "tls")]
pub use crate::tcp::tls::client::TlsClientConfig;
#[cfg(feature = "tls")]
pub use crate::tcp::tls::*;
