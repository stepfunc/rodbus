// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! How a session's units authorize requests: by the handler's own method for each, for the role

use std::sync::Arc;

use rodbus_core::app::{AddressRange, UnitId};
use rodbus_core::server::{RequestKind, Unit, Units};

use super::harness::Values;
use crate::server::handler::test_util::{Check, Denies, Recorder};
use crate::server::task::{AuthorizationType, SessionUnits};
use crate::server::{Authorization, RequestHandler, ServerHandlerMap};
use crate::tcp::tls::server::RoleAuthorizer;
use crate::tcp::tls::test_util::ROLE;

/// A unit with its high bit set, above the unit most tests serve
const UNIT: UnitId = UnitId { value: 0x87 };

/// A range whose address and count both have two bytes that differ
const RANGE: AddressRange = match AddressRange::try_new(0x1234, 0x0156) {
    Ok(range) => range,
    Err(_) => panic!("the range isn't valid"),
};

const INDEX: u16 = 0x5678;

const REQUESTS: [RequestKind; 8] = [
    RequestKind::ReadCoils(RANGE),
    RequestKind::ReadDiscreteInputs(RANGE),
    RequestKind::ReadHoldingRegisters(RANGE),
    RequestKind::ReadInputRegisters(RANGE),
    RequestKind::WriteSingleCoil(INDEX),
    RequestKind::WriteSingleRegister(INDEX),
    RequestKind::WriteMultipleCoils(RANGE),
    RequestKind::WriteMultipleRegisters(RANGE),
];

// catches a request checked by another function's method, or for another unit, address, count or
// role, and a decision that isn't the handler's
#[test]
fn each_request_is_checked_by_its_method_for_the_role_and_gets_its_decision() {
    let decisions: [(Denies, Authorization); 2] = [
        (|_| false, Authorization::Allow),
        (|_| true, Authorization::Deny),
    ];
    for (denies, decision) in decisions {
        let (handler, checks) = Recorder::denying(denies);
        let auth = AuthorizationType::Handler(RoleAuthorizer::new(handler, ROLE.to_string()));
        let handlers = ServerHandlerMap::single(UNIT, Values.wrap());
        let mut units = SessionUnits::new(Arc::new(handlers), auth);
        for request in REQUESTS {
            let decided = units.unit(UNIT).unwrap().authorize(request);
            assert_eq!(decided, decision, "{request:?}");
            let check = Check {
                unit: UNIT,
                request,
                role: ROLE.to_string(),
            };
            assert_eq!(std::mem::take(&mut *checks.lock().unwrap()), [check]);
        }
    }
}
