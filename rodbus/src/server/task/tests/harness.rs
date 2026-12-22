// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! What the tests of the server's sessions share: a handler, the sessions they run, and the
//! requests they send

use std::sync::{Arc, Mutex};

use crate::common::core_test_support::register_value;
use crate::common::phys::PhysLayer;
use crate::decode::DecodeLevel;
use crate::exception::ExceptionCode;
use crate::server::control::{pair, ServerObserver};
use crate::server::handler::{RequestHandler, ServerHandlerMap};
use crate::server::task::{AuthorizationType, SessionEnd, SessionTask};
use crate::types::{Indexed, UnitId};

/// Holding registers hold their address
pub(super) struct Values;

impl RequestHandler for Values {
    fn read_holding_register(&self, address: u16) -> Result<u16, ExceptionCode> {
        Ok(address)
    }
}

/// A TCP session serving `handlers`, which authorizes nothing
pub(super) fn unauthorized<T: RequestHandler>(
    handlers: ServerHandlerMap<T>,
    control: ServerObserver,
) -> SessionTask<T> {
    SessionTask::tcp(Arc::new(handlers), AuthorizationType::None, control)
}

/// The session `new` makes from what the handle sets, run over a pipe until the peer closes
/// it; returns the peer and how the session ends
pub(super) fn run_session<T, F>(
    new: F,
) -> (tokio::io::DuplexStream, tokio::task::JoinHandle<SessionEnd>)
where
    T: RequestHandler + Send + 'static,
    F: FnOnce(ServerObserver) -> SessionTask<T>,
{
    let (handle, control) = pair(DecodeLevel::nothing());
    let mut session = new(control);
    let (local, peer) = tokio::io::duplex(1024);
    let task = tokio::spawn(async move {
        let _handle = handle;
        session.run(&mut PhysLayer::new_duplex(local)).await
    });
    (peer, task)
}

/// The PDU of the reply to [`READ_REGISTER`](crate::common::core_test_support::READ_REGISTER) from
/// [`Values`]
pub(super) const REGISTER_0X10: [u8; 4] = register_value(0x10);

/// The unit and the value of each write to a [`RecordsWrites`], in the order they were made
pub(super) type Writes = Arc<Mutex<Vec<(u8, u16)>>>;

/// Records the registers written to its unit
pub(super) struct RecordsWrites {
    unit: u8,
    writes: Writes,
}

impl RecordsWrites {
    fn record(&self, value: u16) {
        self.writes.lock().unwrap().push((self.unit, value));
    }
}

impl RequestHandler for RecordsWrites {
    fn write_single_register(&mut self, value: Indexed<u16>) -> Result<(), ExceptionCode> {
        self.record(value.value);
        Ok(())
    }
}

/// A handler for each of `units`, and the one record of the writes to all of them
pub(super) fn recording(units: &[u8]) -> (ServerHandlerMap<RecordsWrites>, Writes) {
    let writes = Writes::default();
    let mut handlers = ServerHandlerMap::new();
    for unit in units {
        let handler = RecordsWrites {
            unit: *unit,
            writes: writes.clone(),
        };
        handlers.add(UnitId::new(*unit), handler.wrap());
    }
    (handlers, writes)
}
