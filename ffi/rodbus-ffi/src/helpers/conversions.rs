// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use rodbus::AddressRange;
use rodbus::Period;
use rodbus::client::RetryStrategy;
use rodbus::server::Authorization;

use crate::ffi;

impl From<ffi::DecodeLevel> for rodbus::DecodeLevel {
    fn from(level: ffi::DecodeLevel) -> Self {
        rodbus::DecodeLevel {
            application: match level.application() {
                ffi::AppDecodeLevel::Nothing => rodbus::AppDecodeLevel::Nothing,
                ffi::AppDecodeLevel::Header => rodbus::AppDecodeLevel::Header,
                ffi::AppDecodeLevel::Values => rodbus::AppDecodeLevel::Values,
            },
            frame: match level.frame() {
                ffi::FrameDecodeLevel::Nothing => rodbus::FrameDecodeLevel::Nothing,
                ffi::FrameDecodeLevel::Header => rodbus::FrameDecodeLevel::Header,
                ffi::FrameDecodeLevel::Payload => rodbus::FrameDecodeLevel::Payload,
            },
            physical: match level.physical() {
                ffi::PhysDecodeLevel::Nothing => rodbus::PhysDecodeLevel::Nothing,
                ffi::PhysDecodeLevel::Length => rodbus::PhysDecodeLevel::Length,
                ffi::PhysDecodeLevel::Data => rodbus::PhysDecodeLevel::Data,
            },
        }
    }
}

impl From<rodbus::RequestError> for ffi::RequestError {
    fn from(err: rodbus::RequestError) -> Self {
        match err.kind() {
            rodbus::RequestErrorKind::NoConnection => ffi::RequestError::NoConnection,
            rodbus::RequestErrorKind::BadFrame => ffi::RequestError::BadFraming,
            rodbus::RequestErrorKind::Shutdown => ffi::RequestError::Shutdown,
            rodbus::RequestErrorKind::ResponseTimeout => ffi::RequestError::ResponseTimeout,
            rodbus::RequestErrorKind::BadRequest => ffi::RequestError::BadRequest,
            rodbus::RequestErrorKind::Exception(ex) => ex.into(),
            rodbus::RequestErrorKind::Io => ffi::RequestError::IoError,
            rodbus::RequestErrorKind::BadResponse => ffi::RequestError::BadResponse,
            // an internal error, or a kind added since
            _ => ffi::RequestError::InternalError,
        }
    }
}

impl From<rodbus::ExceptionCode> for ffi::RequestError {
    fn from(x: rodbus::ExceptionCode) -> Self {
        match x {
            rodbus::ExceptionCode::Acknowledge => ffi::RequestError::ModbusExceptionAcknowledge,
            rodbus::ExceptionCode::GatewayPathUnavailable => {
                ffi::RequestError::ModbusExceptionGatewayPathUnavailable
            }
            rodbus::ExceptionCode::GatewayTargetDeviceFailedToRespond => {
                ffi::RequestError::ModbusExceptionGatewayTargetDeviceFailedToRespond
            }
            rodbus::ExceptionCode::IllegalDataAddress => {
                ffi::RequestError::ModbusExceptionIllegalDataAddress
            }
            rodbus::ExceptionCode::IllegalDataValue => {
                ffi::RequestError::ModbusExceptionIllegalDataValue
            }
            rodbus::ExceptionCode::IllegalFunction => {
                ffi::RequestError::ModbusExceptionIllegalFunction
            }
            rodbus::ExceptionCode::MemoryParityError => {
                ffi::RequestError::ModbusExceptionMemoryParityError
            }
            rodbus::ExceptionCode::ServerDeviceBusy => {
                ffi::RequestError::ModbusExceptionServerDeviceBusy
            }
            rodbus::ExceptionCode::ServerDeviceFailure => {
                ffi::RequestError::ModbusExceptionServerDeviceFailure
            }
            rodbus::ExceptionCode::Unknown(_) => ffi::RequestError::ModbusExceptionUnknown,
        }
    }
}

impl std::convert::From<ffi::BitValue> for rodbus::Indexed<bool> {
    fn from(x: ffi::BitValue) -> Self {
        rodbus::Indexed::new(x.index, x.value)
    }
}

impl std::convert::From<ffi::RegisterValue> for rodbus::Indexed<u16> {
    fn from(x: ffi::RegisterValue) -> Self {
        rodbus::Indexed::new(x.index, x.value)
    }
}

impl From<AddressRange> for ffi::AddressRange {
    fn from(x: AddressRange) -> Self {
        ffi::AddressRange {
            start: x.start(),
            count: x.count(),
        }
    }
}

impl From<ffi::Authorization> for Authorization {
    fn from(x: ffi::Authorization) -> Self {
        match x {
            ffi::Authorization::Allow => Self::Allow,
            ffi::Authorization::Deny => Self::Deny,
        }
    }
}

impl From<ffi::RetryStrategy> for Box<dyn RetryStrategy> {
    fn from(from: ffi::RetryStrategy) -> Self {
        rodbus::doubling_retry_strategy(
            Period::saturating(from.min_delay()),
            Period::saturating(from.max_delay()),
        )
    }
}
