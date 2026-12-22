// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

mod address_filter;
pub(crate) mod control;
pub(crate) mod handler;
mod spawn;
pub(crate) mod task;
mod tcp_server;

pub use address_filter::*;
pub use control::*;
pub use handler::*;
pub use spawn::*;
pub use tcp_server::*;

#[doc(inline)]
pub use rodbus_core::server::{
    Authorization, IllegalAddressConversion, RequestHandler, WriteCoils, WriteRegisters,
};

#[cfg(feature = "serial")]
pub use crate::serial::server::RtuServer;

// re-export to the public API
#[cfg(feature = "enable-tls")]
pub use crate::tcp::tls::server::TlsServerConfig;
#[cfg(feature = "enable-tls")]
pub use crate::tcp::tls::*;
