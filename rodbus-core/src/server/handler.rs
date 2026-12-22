// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

#[cfg(feature = "std")]
use std::boxed::Box;
#[cfg(feature = "std")]
use std::sync::{Arc, Mutex};

use crate::app::exception::ExceptionCode;
use crate::app::types::*;
use crate::server::{WriteCoils, WriteRegisters};

/// Trait implemented by the user to process requests received from the client
///
/// Implementations do **NOT** need to validate these requests before they're called: the server
/// answers a request whose length doesn't match its function, whose byte count disagrees with the
/// values it carries, whose quantity is zero or above its function's limit (2000 bits or 125
/// registers for a read, 1968 coils or 123 registers for a write), or whose single coil value
/// isn't ON or OFF with [`ExceptionCode::IllegalDataValue`], and one whose values are valid but whose range runs past
/// address 0xFFFF with [`ExceptionCode::IllegalDataAddress`], without calling the handler.
///
/// A read calls its method for each address in the requested range, in order, and stops at the
/// first call that returns an [`ExceptionCode`]. The server then answers the whole request with
/// that exception.
///
/// A method that an implementation doesn't override answers with
/// [`ExceptionCode::IllegalFunction`].
pub trait RequestHandler {
    /// Moves a server handler implementation into an `Arc<Mutex<Box<Self>>>`
    /// suitable for passing to the server
    #[cfg(feature = "std")]
    fn wrap(self) -> Arc<Mutex<Box<Self>>>
    where
        Self: Sized,
    {
        Arc::new(Mutex::new(Box::new(self)))
    }

    /// Read single coil or return an ExceptionCode
    fn read_coil(&self, _address: u16) -> Result<bool, ExceptionCode> {
        Err(ExceptionCode::IllegalFunction)
    }

    /// Read single discrete input or return an ExceptionCode
    fn read_discrete_input(&self, _address: u16) -> Result<bool, ExceptionCode> {
        Err(ExceptionCode::IllegalFunction)
    }

    /// Read single holding register or return an ExceptionCode
    fn read_holding_register(&self, _address: u16) -> Result<u16, ExceptionCode> {
        Err(ExceptionCode::IllegalFunction)
    }

    /// Read single input register or return an ExceptionCode
    fn read_input_register(&self, _address: u16) -> Result<u16, ExceptionCode> {
        Err(ExceptionCode::IllegalFunction)
    }

    /// Write a single coil value
    fn write_single_coil(&mut self, _value: Indexed<bool>) -> Result<(), ExceptionCode> {
        Err(ExceptionCode::IllegalFunction)
    }

    /// Write a single register value
    fn write_single_register(&mut self, _value: Indexed<u16>) -> Result<(), ExceptionCode> {
        Err(ExceptionCode::IllegalFunction)
    }

    /// Write multiple coils
    fn write_multiple_coils(&mut self, _values: WriteCoils) -> Result<(), ExceptionCode> {
        Err(ExceptionCode::IllegalFunction)
    }

    /// Write multiple registers
    fn write_multiple_registers(&mut self, _values: WriteRegisters) -> Result<(), ExceptionCode> {
        Err(ExceptionCode::IllegalFunction)
    }
}

/// Trait useful for converting None into IllegalDataAddress
pub trait IllegalAddressConversion<T> {
    /// convert into a Result of the value
    fn to_result(self) -> Result<T, ExceptionCode>;
}

impl<T> IllegalAddressConversion<T> for Option<&T>
where
    T: Copy,
{
    fn to_result(self) -> Result<T, ExceptionCode> {
        match self {
            None => Err(ExceptionCode::IllegalDataAddress),
            Some(x) => Ok(*x),
        }
    }
}

/// Authorization result
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    feature = "serialization",
    derive(serde::Serialize, serde::Deserialize)
)]
pub enum Authorization {
    /// Client is authorized to perform the operation
    Allow,
    /// Client is not authorized to perform the operation
    Deny,
}

#[cfg(test)]
mod tests {
    use super::*;

    struct DefaultHandler;
    impl RequestHandler for DefaultHandler {}

    #[test]
    fn default_handler_returns_illegal_function() {
        let mut handler = DefaultHandler {};
        assert_eq!(handler.read_coil(0), Err(ExceptionCode::IllegalFunction));
        assert_eq!(
            handler.read_discrete_input(0),
            Err(ExceptionCode::IllegalFunction)
        );
        assert_eq!(
            handler.read_holding_register(0),
            Err(ExceptionCode::IllegalFunction)
        );
        assert_eq!(
            handler.read_input_register(0),
            Err(ExceptionCode::IllegalFunction)
        );
        assert_eq!(
            handler.write_single_coil(Indexed::new(0, true)),
            Err(ExceptionCode::IllegalFunction)
        );
        assert_eq!(
            handler.write_single_register(Indexed::new(0, 0)),
            Err(ExceptionCode::IllegalFunction)
        );
        let range = AddressRange::try_from(0, 1).unwrap();
        let coil = [0x01];
        let mut cursor = scursor::ReadCursor::new(&coil);
        let coils = WriteCoils::new(range, BitIterator::parse_all(range, &mut cursor).unwrap());
        assert_eq!(
            handler.write_multiple_coils(coils),
            Err(ExceptionCode::IllegalFunction)
        );
        let register = [0x12, 0x34];
        let mut cursor = scursor::ReadCursor::new(&register);
        let registers = WriteRegisters::new(
            range,
            RegisterIterator::parse_all(range, &mut cursor).unwrap(),
        );
        assert_eq!(
            handler.write_multiple_registers(registers),
            Err(ExceptionCode::IllegalFunction)
        );
    }

    #[test]
    fn a_present_value_converts_to_itself() {
        assert_eq!(Some(&0x1234u16).to_result(), Ok(0x1234));
    }

    #[test]
    fn a_missing_value_converts_to_illegal_data_address() {
        assert_eq!(
            None::<&u16>.to_result(),
            Err(ExceptionCode::IllegalDataAddress)
        );
    }
}
