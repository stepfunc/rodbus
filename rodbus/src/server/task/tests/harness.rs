// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! What the tests of the server's sessions share: a handler, the sessions they run, and the
//! requests they send

use std::sync::Arc;

use crate::common::phys::PhysLayer;
use crate::common::test_support::Link;
use crate::decode::DecodeLevel;
use crate::exception::ExceptionCode;
use crate::server::control::{pair, ServerObserver};
use crate::server::handler::{RequestHandler, ServerHandlerMap};
use crate::server::task::{AuthorizationType, SessionEnd, SessionTask};

/// Holding registers hold their address
pub(super) struct Values;

impl RequestHandler for Values {
    fn read_holding_register(&self, address: u16) -> Result<u16, ExceptionCode> {
        Ok(address)
    }
}

/// A level other than [`DecodeLevel::nothing`]
pub(super) fn data_values() -> DecodeLevel {
    DecodeLevel::nothing().application(crate::AppDecodeLevel::DataValues)
}

/// A session over `link` serving `handlers`, which authorizes nothing
pub(super) fn unauthorized<T: RequestHandler>(
    link: Link,
    handlers: ServerHandlerMap<T>,
    control: ServerObserver,
) -> SessionTask<T> {
    match link {
        Link::Tcp => SessionTask::tcp(Arc::new(handlers), AuthorizationType::None, control),
        #[cfg(feature = "serial")]
        Link::Rtu => SessionTask::rtu(
            Arc::new(handlers),
            crate::serial::SerialSettings::default().baud_rate,
            control,
        ),
    }
}

/// The session `new` makes from what the handle sets, run over a pipe until the peer closes
/// it; returns the peer
pub(super) fn serve<T: RequestHandler>(
    new: impl FnOnce(ServerObserver) -> SessionTask<T>,
) -> tokio::io::DuplexStream {
    run_session(new).0
}

/// Like [`serve`], also returning how the session ends
pub(super) fn run_session<T: RequestHandler>(
    new: impl FnOnce(ServerObserver) -> SessionTask<T>,
) -> (tokio::io::DuplexStream, tokio::task::JoinHandle<SessionEnd>) {
    let (handle, control) = pair(DecodeLevel::nothing());
    let mut session = new(control);
    let (local, peer) = tokio::io::duplex(1024);
    let task = tokio::spawn(async move {
        let _handle = handle;
        session.run(&mut PhysLayer::new_duplex(local)).await
    });
    (peer, task)
}

/// The PDU of a read of the holding register at 0x10
pub(super) const READ_REGISTER_0X10: [u8; 5] = [0x03, 0x00, 0x10, 0x00, 0x01];

/// The PDU of the reply to [`READ_REGISTER_0X10`] from [`Values`]
pub(super) const REGISTER_0X10: [u8; 4] = [0x03, 0x02, 0x00, 0x10];

/// Counts the registers written to it
pub(super) struct CountsWrites(pub(super) std::sync::Arc<std::sync::atomic::AtomicUsize>);

impl RequestHandler for CountsWrites {
    fn write_single_register(
        &mut self,
        _: crate::types::Indexed<u16>,
    ) -> Result<(), ExceptionCode> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }
}
