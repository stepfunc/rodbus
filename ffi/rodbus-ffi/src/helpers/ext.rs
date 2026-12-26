// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use crate::ffi;
use rodbus::{BitIterator, ExceptionCode, RegisterIterator, RequestError};

impl ffi::BitReadCallback {
    pub(crate) fn complete(self, result: Result<BitIterator, RequestError>) {
        match result {
            Ok(x) => {
                let mut iter = crate::iterator::BitValueIterator::new(x);
                self.on_complete(&mut iter);
            }
            Err(err) => {
                self.on_failure(err.into());
            }
        }
    }
}

impl ffi::RegisterReadCallback {
    pub(crate) fn complete(self, result: Result<RegisterIterator, RequestError>) {
        match result {
            Ok(x) => {
                let mut iter = crate::iterator::RegisterValueIterator::new(x);
                self.on_complete(&mut iter);
            }
            Err(err) => {
                self.on_failure(err.into());
            }
        }
    }
}

impl ffi::WriteCallback {
    pub(crate) fn complete<T>(self, result: Result<T, RequestError>) {
        match result {
            Ok(_) => {
                self.on_complete(ffi::Nothing::Nothing);
            }
            Err(err) => {
                self.on_failure(err.into());
            }
        }
    }
}

impl ffi::WriteResult {
    /// The exception of a write whose outcome is one
    pub(crate) fn exception_code(&self) -> ExceptionCode {
        match self.exception() {
            ffi::ModbusException::Acknowledge => ExceptionCode::Acknowledge,
            ffi::ModbusException::GatewayPathUnavailable => ExceptionCode::GatewayPathUnavailable,
            ffi::ModbusException::GatewayTargetDeviceFailedToRespond => {
                ExceptionCode::GatewayTargetDeviceFailedToRespond
            }
            ffi::ModbusException::IllegalDataAddress => ExceptionCode::IllegalDataAddress,
            ffi::ModbusException::IllegalDataValue => ExceptionCode::IllegalDataValue,
            ffi::ModbusException::IllegalFunction => ExceptionCode::IllegalFunction,
            ffi::ModbusException::MemoryParityError => ExceptionCode::MemoryParityError,
            ffi::ModbusException::ServerDeviceBusy => ExceptionCode::ServerDeviceBusy,
            ffi::ModbusException::ServerDeviceFailure => ExceptionCode::ServerDeviceFailure,
            // a code that has a name becomes that exception
            ffi::ModbusException::Unknown => ExceptionCode::from(self.raw_exception()),
        }
    }
}
