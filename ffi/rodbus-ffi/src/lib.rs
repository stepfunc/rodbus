// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

#![allow(clippy::missing_safety_doc)]
#![deny(clippy::unwrap_used, clippy::expect_used)]

mod client;
mod database;
mod error;
mod iterator;
mod list;
#[cfg(not(feature = "serial"))]
mod no_serial;
#[cfg(not(feature = "tls"))]
mod no_tls;
mod runtime;
#[cfg(feature = "serial")]
mod serial;
mod server;
mod slot;
#[cfg(feature = "tls")]
mod tls;
mod tracing;

pub(crate) mod helpers {
    // From<T> implementations for FFI types
    mod conversions;
    // Additional impl for FFI types
    mod ext;
}

pub(crate) use crate::tracing::*;
pub use client::*;
pub use database::*;
pub use iterator::*;
pub use list::*;
pub use runtime::*;
pub use server::*;

#[cfg(not(feature = "serial"))]
pub(crate) use no_serial::*;
#[cfg(not(feature = "tls"))]
pub use no_tls::*;
#[cfg(feature = "serial")]
pub(crate) use serial::*;
#[cfg(feature = "tls")]
pub use tls::*;

use std::ffi::CString;
use std::str::Utf8Error;
use std::sync::LazyLock;

#[allow(dead_code)]
pub mod ffi;

static VERSION: LazyLock<CString> = LazyLock::new(version_c_string);

#[expect(clippy::expect_used, reason = "the crate version is a constant")]
fn version_c_string() -> CString {
    CString::new(rodbus::VERSION).expect("version contains no NUL")
}

/// The handle of `runtime`, or the error of a null runtime or one that was shut down
pub(crate) unsafe fn runtime_handle(
    runtime: *mut Runtime,
) -> Result<RuntimeHandle, ffi::ParamError> {
    let runtime = unsafe { runtime.as_ref() }.ok_or(ffi::ParamError::NullParameter)?;
    Ok(runtime.handle()?)
}

fn version() -> &'static std::ffi::CStr {
    &VERSION
}

// the From<> impls below are needed to map tracing and tokio ffi stuff to the actual errors used in this crate

impl From<crate::TracingInitError> for std::os::raw::c_int {
    fn from(_: crate::TracingInitError) -> Self {
        crate::ffi::ParamError::LoggingAlreadyConfigured.into()
    }
}

impl From<crate::runtime::RuntimeError> for crate::ffi::ParamError {
    fn from(err: crate::runtime::RuntimeError) -> Self {
        match err {
            crate::runtime::RuntimeError::RuntimeDestroyed => {
                crate::ffi::ParamError::RuntimeDestroyed
            }
            crate::runtime::RuntimeError::CannotBlockWithinAsync => {
                crate::ffi::ParamError::RuntimeCannotBlockWithinAsync
            }
            crate::runtime::RuntimeError::FailedToCreateRuntime => {
                crate::ffi::ParamError::RuntimeCreationFailure
            }
        }
    }
}

impl From<crate::runtime::RuntimeError> for std::os::raw::c_int {
    fn from(err: crate::runtime::RuntimeError) -> Self {
        let err: crate::ffi::ParamError = err.into();
        err.into()
    }
}

impl From<Utf8Error> for crate::ffi::ParamError {
    fn from(_: Utf8Error) -> Self {
        Self::InvalidUtf8
    }
}
