// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! Why a session ends: what a core finds wrong, and what the I/O loop tells a client core

use std::io::ErrorKind;

use thiserror::Error;

use crate::error::{FrameParseError, RequestError, RequestErrorDetail};

/// What ends a session from inside a core
#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
#[error("{0}")]
pub(crate) struct Fault(FaultDetail);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
enum FaultDetail {
    /// The bytes received aren't a valid TCP frame; an RTU session drops such bytes instead
    #[error(transparent)]
    BadFrame(FrameParseError),
    /// This many of a client's requests in a row timed out, the session's limit
    #[error("Maximum number ({0}) of consecutive timeouts reached")]
    MaxTimeouts(usize),
}

impl Fault {
    /// `max` of a client's requests in a row timed out, the session's limit
    pub(crate) fn max_timeouts(max: usize) -> Self {
        Self(FaultDetail::MaxTimeouts(max))
    }
}

impl From<FrameParseError> for Fault {
    fn from(err: FrameParseError) -> Self {
        Self(FaultDetail::BadFrame(err))
    }
}

/// An I/O failure of the connection or port
#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
#[error("{0}")]
pub(crate) struct IoFault(ErrorKind);

impl From<ErrorKind> for IoFault {
    fn from(kind: ErrorKind) -> Self {
        Self(kind)
    }
}

/// Why a client's session ended, which decides what the requests without an answer fail with
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EndReason {
    /// There is no connection, or it was lost without an I/O error to say why
    Disconnected,
    /// The channel was disabled
    Disabled,
    /// The channel was shut down
    Shutdown,
    /// The core closed the session
    Fault(Fault),
    /// Reading from or writing to the connection or port failed
    Io(IoFault),
}

/// What a request without an answer fails with
impl From<EndReason> for RequestError {
    fn from(reason: EndReason) -> Self {
        match reason {
            EndReason::Shutdown => RequestErrorDetail::Shutdown,
            EndReason::Io(fault) => RequestErrorDetail::Io(fault),
            EndReason::Fault(Fault(FaultDetail::BadFrame(err))) => {
                RequestErrorDetail::BadFrame(err)
            }
            EndReason::Disconnected
            | EndReason::Disabled
            | EndReason::Fault(Fault(FaultDetail::MaxTimeouts(_))) => {
                RequestErrorDetail::NoConnection
            }
        }
        .into()
    }
}
