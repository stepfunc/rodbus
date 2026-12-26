// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use thiserror::Error;

/// Exception codes defined in the Modbus specification
#[derive(Clone, Copy, Debug, PartialEq, PartialOrd, Ord, Eq, Error)]
pub enum ExceptionCode {
    /// The function code received in the query is not an allowable action for the server
    #[error("function code received in the query is not an allowable action for the server")]
    IllegalFunction,
    /// The data address received in the query is not an allowable address for the server
    #[error("data address received in the query is not an allowable address for the server")]
    IllegalDataAddress,
    /// A value contained in the request is not an allowable value for server
    #[error("value contained in the request is not an allowable value for server")]
    IllegalDataValue,
    /// An unrecoverable error occurred while the server was attempting to perform the requested
    /// action
    #[error(
        "unrecoverable error occurred while the server was attempting to perform the requested action"
    )]
    ServerDeviceFailure,
    /// Specialized use in conjunction with programming commands
    ///
    /// The server has accepted the request and is processing it
    #[error("server has accepted the request and is processing it")]
    Acknowledge,
    /// Specialized use in conjunction with programming commands
    ///
    /// The server is engaged in processing a long–duration program command, try again later
    #[error("server is engaged in processing a long–duration program command, try again later")]
    ServerDeviceBusy,
    /// Specialized use in conjunction with function codes 20 and 21 and reference type 6, to
    /// indicate that the extended file area failed to pass a consistency check.
    ///
    /// The server attempted to read a record file, but detected a parity error in the memory
    #[error("server attempted to read a record file, but detected a parity error in the memory")]
    MemoryParityError,
    /// Specialized use in conjunction with gateways.
    ///
    /// Indicates that the gateway was unable to allocate an internal communication path from
    /// the input port to the output port for processing the request. Usually means that the
    /// gateway is mis-configured or overloaded
    #[error(
        "gateway was unable to allocate an internal communication path from the input port to the output port for processing the request"
    )]
    GatewayPathUnavailable,
    /// Specialized use in conjunction with gateways.
    ///
    /// Indicates that no response was obtained from the target device. Usually means that the
    /// device is not present on the network.
    #[error("gateway did not receive a response from the target device")]
    GatewayTargetDeviceFailedToRespond,
    /// The exception code received is not defined in the standard
    #[error("received unknown exception code: {0}")]
    Unknown(u8),
}

impl From<u8> for ExceptionCode {
    fn from(value: u8) -> Self {
        match value {
            crate::app::constants::exceptions::ILLEGAL_FUNCTION => ExceptionCode::IllegalFunction,
            crate::app::constants::exceptions::ILLEGAL_DATA_ADDRESS => {
                ExceptionCode::IllegalDataAddress
            }
            crate::app::constants::exceptions::ILLEGAL_DATA_VALUE => {
                ExceptionCode::IllegalDataValue
            }
            crate::app::constants::exceptions::SERVER_DEVICE_FAILURE => {
                ExceptionCode::ServerDeviceFailure
            }
            crate::app::constants::exceptions::ACKNOWLEDGE => ExceptionCode::Acknowledge,
            crate::app::constants::exceptions::SERVER_DEVICE_BUSY => {
                ExceptionCode::ServerDeviceBusy
            }
            crate::app::constants::exceptions::MEMORY_PARITY_ERROR => {
                ExceptionCode::MemoryParityError
            }
            crate::app::constants::exceptions::GATEWAY_PATH_UNAVAILABLE => {
                ExceptionCode::GatewayPathUnavailable
            }
            crate::app::constants::exceptions::GATEWAY_TARGET_DEVICE_FAILED_TO_RESPOND => {
                ExceptionCode::GatewayTargetDeviceFailedToRespond
            }
            _ => ExceptionCode::Unknown(value),
        }
    }
}

impl From<ExceptionCode> for u8 {
    fn from(ex: ExceptionCode) -> Self {
        match ex {
            ExceptionCode::IllegalFunction => crate::app::constants::exceptions::ILLEGAL_FUNCTION,
            ExceptionCode::IllegalDataAddress => {
                crate::app::constants::exceptions::ILLEGAL_DATA_ADDRESS
            }
            ExceptionCode::IllegalDataValue => {
                crate::app::constants::exceptions::ILLEGAL_DATA_VALUE
            }
            ExceptionCode::ServerDeviceFailure => {
                crate::app::constants::exceptions::SERVER_DEVICE_FAILURE
            }
            ExceptionCode::Acknowledge => crate::app::constants::exceptions::ACKNOWLEDGE,
            ExceptionCode::ServerDeviceBusy => {
                crate::app::constants::exceptions::SERVER_DEVICE_BUSY
            }
            ExceptionCode::MemoryParityError => {
                crate::app::constants::exceptions::MEMORY_PARITY_ERROR
            }
            ExceptionCode::GatewayPathUnavailable => {
                crate::app::constants::exceptions::GATEWAY_PATH_UNAVAILABLE
            }
            ExceptionCode::GatewayTargetDeviceFailedToRespond => {
                crate::app::constants::exceptions::GATEWAY_TARGET_DEVICE_FAILED_TO_RESPOND
            }
            ExceptionCode::Unknown(value) => value,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // MODBUS Application Protocol Specification V1.1b3 7
    const NAMED_CODES: [(u8, ExceptionCode); 9] = [
        (0x01, ExceptionCode::IllegalFunction),
        (0x02, ExceptionCode::IllegalDataAddress),
        (0x03, ExceptionCode::IllegalDataValue),
        (0x04, ExceptionCode::ServerDeviceFailure),
        (0x05, ExceptionCode::Acknowledge),
        (0x06, ExceptionCode::ServerDeviceBusy),
        (0x08, ExceptionCode::MemoryParityError),
        (0x0A, ExceptionCode::GatewayPathUnavailable),
        (0x0B, ExceptionCode::GatewayTargetDeviceFailedToRespond),
    ];

    #[test]
    fn every_byte_is_its_named_code_or_unknown_and_converts_back() {
        for value in u8::MIN..=u8::MAX {
            let expected = NAMED_CODES
                .iter()
                .find(|(code, _)| *code == value)
                .map_or(ExceptionCode::Unknown(value), |(_, ex)| *ex);
            assert_eq!(ExceptionCode::from(value), expected);
            assert_eq!(u8::from(expected), value);
        }
    }
}
