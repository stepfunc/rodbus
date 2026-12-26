// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! What binding classes hold.
//!
//! A [`Slot`] holds a value that is configured in place, until the call that starts something on it
//! takes it. What's left is a shell: its methods fail with [`ParamError::Consumed`], and its
//! destructor frees it.
//!
//! A [`Config`] holds a value that is only ever copied into what it configures, so it can be used any
//! number of times.

use crate::ffi::ParamError;

pub struct Slot<T>(Option<T>);

impl<T> Slot<T> {
    /// A class instance holding `value`
    pub(crate) fn create(value: T) -> *mut Self {
        Box::into_raw(Box::new(Self(Some(value))))
    }

    /// Free an instance, or its shell
    pub(crate) unsafe fn destroy(instance: *mut Self) {
        if !instance.is_null() {
            drop(unsafe { Box::from_raw(instance) });
        }
    }

    /// Apply `change` to the value, and return what it returns
    ///
    /// `change` must not call foreign code, which could use the instance.
    pub(crate) unsafe fn with<R, F: FnOnce(&mut T) -> R>(
        instance: *mut Self,
        change: F,
    ) -> Result<R, ParamError> {
        let slot = unsafe { instance.as_mut() }.ok_or(ParamError::NullParameter)?;
        slot.0.as_mut().map(change).ok_or(ParamError::Consumed)
    }

    /// Take the value, leaving a shell
    pub(crate) unsafe fn take(instance: *mut Self) -> Result<T, ParamError> {
        let slot = unsafe { instance.as_mut() }.ok_or(ParamError::NullParameter)?;
        slot.0.take().ok_or(ParamError::Consumed)
    }
}

pub struct Config<T>(T);

impl<T> Config<T> {
    /// A class instance holding `value`
    pub(crate) fn create(value: T) -> *mut Self {
        Box::into_raw(Box::new(Self(value)))
    }

    /// Free an instance
    pub(crate) unsafe fn destroy(instance: *mut Self) {
        if !instance.is_null() {
            drop(unsafe { Box::from_raw(instance) });
        }
    }

    /// Apply `change` to the value, or do nothing if the instance is null
    pub(crate) unsafe fn update<F: FnOnce(&mut T)>(instance: *mut Self, change: F) {
        if let Some(config) = unsafe { instance.as_mut() } {
            change(&mut config.0);
        }
    }

    /// A copy of the value, for whatever it configures
    pub(crate) unsafe fn copy(instance: *const Self) -> Result<T, ParamError>
    where
        T: Clone,
    {
        let config = unsafe { instance.as_ref() }.ok_or(ParamError::NullParameter)?;
        Ok(config.0.clone())
    }
}
