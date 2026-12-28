// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! How the client core reports the result of a request to whoever made it, without knowing how
//! they wait for it

use crate::app::error::RequestError;
use crate::app::types::{Bits, Registers};
use crate::client::ReadSetResponse;

/// Where the result of one request goes
///
/// Completing consumes the sink, so a result is reported at most once. A sink can also be dropped
/// without being completed: what its waiter sees then is up to the family.
pub trait Complete<T> {
    /// Report the request's result
    fn complete(self, result: T);
}

/// Where a run of a [`ReadSet`](crate::client::ReadSet) goes: the values as they arrive, then
/// whether the whole run succeeded
///
/// The sink gets each response in the order of the set's requests. It is then completed, with the
/// error of the request that failed if one did. A run may be dropped without that once its sink is
/// abandoned.
///
/// A [`ReadSetValues`](crate::client::ReadSetValues) can keep the values. A sink that uses them at
/// once, as one that prints them does, needs no storage.
pub trait ReadSetSink: Complete<Result<(), RequestError>> {
    /// Take the values of the next response, which are borrowed until this returns
    fn response(&mut self, response: ReadSetResponse<'_>);

    /// Whether nobody wants the rest of the run any more
    ///
    /// A run can be many requests, and other requests wait until it ends. This lets a caller that
    /// gave up, such as an async one that dropped its future, stop a run that is under way.
    ///
    /// The client calls it whenever it has room to send a request of the run, the first one too. On
    /// `true` it sends no more of them and drops the sink without completing it. A run whose
    /// requests are all sent may still complete.
    ///
    /// The default is `false`, for a sink that always wants the whole run.
    fn is_abandoned(&self) -> bool {
        false
    }
}

/// A family of sinks, so that a single type parameter of the client covers the results of every
/// kind of request
///
/// A read's values are lent to its sink from the frame that holds them, so a sink that keeps them
/// decides how.
///
/// The sink is how the caller waits. An async runtime can use the sender of a one-shot channel, as the
/// rodbus crate does on Tokio. A loop that polls the session itself can share a cell with the sink, and
/// check it after each poll:
///
/// ```
/// use std::cell::{Cell, RefCell};
/// use std::rc::Rc;
///
/// use rodbus_core::app::{Bits, Registers, RequestError};
/// use rodbus_core::client::{
///     Complete, Completions, ReadSetResponse, ReadSetSink, ReadSetValues,
/// };
///
/// /// Each result lands in a cell that the caller keeps a clone of
/// struct Cells;
///
/// impl Completions for Cells {
///     type Sink<T: 'static> = Slot<T>;
///     type Bits = Slot<Vec<bool>>;
///     type Registers = Slot<Vec<u16>>;
///     type ReadSet = SetSlot;
/// }
///
/// struct Slot<T>(Rc<Cell<Option<Result<T, RequestError>>>>);
///
/// impl<T> Complete<Result<T, RequestError>> for Slot<T> {
///     fn complete(self, result: Result<T, RequestError>) {
///         self.0.set(Some(result));
///     }
/// }
///
/// // the values are borrowed, so these two copy them
/// impl Complete<Result<Bits<'_>, RequestError>> for Slot<Vec<bool>> {
///     fn complete(self, result: Result<Bits<'_>, RequestError>) {
///         let values = result.map(|bits| bits.iter().map(|bit| bit.value).collect());
///         self.0.set(Some(values));
///     }
/// }
///
/// impl Complete<Result<Registers<'_>, RequestError>> for Slot<Vec<u16>> {
///     fn complete(self, result: Result<Registers<'_>, RequestError>) {
///         let values = result.map(|registers| registers.iter().map(|x| x.value).collect());
///         self.0.set(Some(values));
///     }
/// }
///
/// /// The values of a read set, and whether the whole run succeeded
/// struct SetSlot {
///     values: Rc<RefCell<ReadSetValues>>,
///     done: Slot<()>,
/// }
///
/// impl ReadSetSink for SetSlot {
///     fn response(&mut self, response: ReadSetResponse<'_>) {
///         self.values.borrow_mut().update(response);
///     }
/// }
///
/// impl Complete<Result<(), RequestError>> for SetSlot {
///     fn complete(self, result: Result<(), RequestError>) {
///         self.done.complete(result);
///     }
/// }
///
/// // the caller keeps one end, and gives the other to the request
/// let result = Rc::new(Cell::new(None));
/// let sink = Slot(result.clone());
///
/// // the client completes the sink when the request ends
/// sink.complete(Ok(()));
/// assert!(matches!(result.take(), Some(Ok(()))));
/// ```
pub trait Completions {
    /// The sink of a write's result
    type Sink<T: 'static>: Complete<Result<T, RequestError>>;
    /// The sink of a read of coils or discrete inputs
    type Bits: for<'a> Complete<Result<Bits<'a>, RequestError>>;
    /// The sink of a read of holding or input registers
    type Registers: for<'a> Complete<Result<Registers<'a>, RequestError>>;
    /// The sink of a run of a read set
    type ReadSet: ReadSetSink;
}
