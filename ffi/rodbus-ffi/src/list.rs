// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use rodbus::constants::limits::{MAX_WRITE_COILS_COUNT, MAX_WRITE_REGISTERS_COUNT};

/// An empty list with room for `size_hint` values, or for the `limit` a write carries if that's less
fn with_room<T>(size_hint: u32, limit: u16) -> Vec<T> {
    let room = u16::try_from(size_hint).unwrap_or(limit).min(limit);
    Vec::with_capacity(room.into())
}

pub struct BitList {
    pub(crate) inner: Vec<bool>,
}

pub(crate) unsafe fn bit_list_create(size_hint: u32) -> *mut crate::BitList {
    Box::into_raw(Box::new(BitList {
        inner: with_room(size_hint, MAX_WRITE_COILS_COUNT),
    }))
}

pub(crate) unsafe fn bit_list_destroy(list: *mut crate::BitList) {
    if !list.is_null() {
        drop(unsafe { Box::from_raw(list) });
    };
}

pub(crate) unsafe fn bit_list_add(list: *mut crate::BitList, item: bool) {
    if let Some(list) = unsafe { list.as_mut() } {
        list.inner.push(item)
    }
}

pub struct RegisterList {
    pub(crate) inner: Vec<u16>,
}

pub(crate) unsafe fn register_list_create(size_hint: u32) -> *mut crate::RegisterList {
    Box::into_raw(Box::new(RegisterList {
        inner: with_room(size_hint, MAX_WRITE_REGISTERS_COUNT),
    }))
}

pub(crate) unsafe fn register_list_destroy(list: *mut crate::RegisterList) {
    if !list.is_null() {
        drop(unsafe { Box::from_raw(list) });
    };
}

pub(crate) unsafe fn register_list_add(list: *mut crate::RegisterList, item: u16) {
    if let Some(list) = unsafe { list.as_mut() } {
        list.inner.push(item)
    }
}
