// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! The units a server session serves, as its core reaches them: to look one up, authorize a
//! request to it and run the request on its handler

use core::fmt::{Display, Formatter};

use crate::app::function::FunctionCode;
use crate::app::types::{AddressRange, UnitId};
use crate::server::{Authorization, RequestHandler};

/// The units a session serves
pub trait Units {
    /// The handler of each unit
    type Handler: RequestHandler;

    /// The unit `id`, or `None` if this session doesn't serve it. Locks nothing
    fn unit(&mut self, id: UnitId) -> Option<impl Unit<Handler = Self::Handler> + '_>;

    /// Run `f` on every unit's handler in turn, for a broadcast write
    ///
    /// A broadcast is only received on a serial line, and [`Unit::authorize`] isn't called for it.
    fn with_each<F: FnMut(&mut Self::Handler)>(&mut self, f: F);
}

/// One unit, as this session's client may use it
pub trait Unit {
    /// The unit's handler
    type Handler: RequestHandler;

    /// Whether this session's client may make `request`. Never called while the handler is
    /// locked, so an authorizer that reaches the same handler can't deadlock
    fn authorize(&self, request: RequestKind) -> Authorization;

    /// Run one request on the handler, holding whatever lock it needs for that long
    fn with_handler<R, F: FnOnce(&mut Self::Handler) -> R>(self, f: F) -> R;
}

/// What a well-formed request asks for, without its values: what an authorizer decides on
///
/// A later version may serve other functions, so deny a kind that you don't know.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum RequestKind {
    /// A read of the coils in this range
    ReadCoils(AddressRange),
    /// A read of the discrete inputs in this range
    ReadDiscreteInputs(AddressRange),
    /// A read of the holding registers in this range
    ReadHoldingRegisters(AddressRange),
    /// A read of the input registers in this range
    ReadInputRegisters(AddressRange),
    /// A write of the coil at this index
    WriteSingleCoil(u16),
    /// A write of the register at this index
    WriteSingleRegister(u16),
    /// A write of the coils in this range
    WriteMultipleCoils(AddressRange),
    /// A write of the registers in this range
    WriteMultipleRegisters(AddressRange),
}

impl RequestKind {
    /// The request's function
    pub(crate) fn function(self) -> FunctionCode {
        match self {
            Self::ReadCoils(_) => FunctionCode::ReadCoils,
            Self::ReadDiscreteInputs(_) => FunctionCode::ReadDiscreteInputs,
            Self::ReadHoldingRegisters(_) => FunctionCode::ReadHoldingRegisters,
            Self::ReadInputRegisters(_) => FunctionCode::ReadInputRegisters,
            Self::WriteSingleCoil(_) => FunctionCode::WriteSingleCoil,
            Self::WriteSingleRegister(_) => FunctionCode::WriteSingleRegister,
            Self::WriteMultipleCoils(_) => FunctionCode::WriteMultipleCoils,
            Self::WriteMultipleRegisters(_) => FunctionCode::WriteMultipleRegisters,
        }
    }
}

/// The name of the request's function, such as `ReadCoils`
impl Display for RequestKind {
    fn fmt(&self, f: &mut Formatter<'_>) -> core::fmt::Result {
        write!(f, "{:?}", self.function())
    }
}
