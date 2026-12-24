// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! Completions that record the results of requests, for the tests of the core

use alloc::rc::Rc;
use core::cell::Cell;

use crate::app::error::RequestError;
use crate::app::types::{BitIterator, Indexed, RegisterIterator};
use crate::client::{Complete, Completions};

/// The completions of a client whose requests record their results
pub(crate) enum Recorded {}

impl Completions for Recorded {
    type Sink<T: 'static> = Results<T>;
    type Bits = Results<Vec<Indexed<bool>>>;
    type Registers = Results<Vec<Indexed<u16>>>;
}

/// The results of the requests that completed its sinks, in order. A request dropped without being
/// completed records nothing
pub(crate) struct Results<T>(Rc<Cell<Vec<Result<T, RequestError>>>>, Rc<Cell<bool>>);

impl<T> Results<T> {
    pub(crate) fn new() -> Self {
        Self(Rc::new(Cell::new(Vec::new())), Rc::new(Cell::new(false)))
    }

    /// A sink for one request, which records its result here
    pub(crate) fn sink(&self) -> Self {
        Self(self.0.clone(), self.1.clone())
    }

    /// Stop waiting for the results of the sinks handed out
    pub(crate) fn abandon(&self) {
        self.1.set(true);
    }

    fn record(&self, result: Result<T, RequestError>) {
        let mut results = self.0.take();
        results.push(result);
        self.0.set(results);
    }

    /// What was recorded since the last call
    pub(crate) fn take(&self) -> Vec<Result<T, RequestError>> {
        self.0.take()
    }
}

impl<T> Complete<Result<T, RequestError>> for Results<T> {
    fn complete(self, result: Result<T, RequestError>) {
        self.record(result);
    }

    fn is_abandoned(&self) -> bool {
        self.1.get()
    }
}

impl<'a> Complete<Result<BitIterator<'a>, RequestError>> for Results<Vec<Indexed<bool>>> {
    fn complete(self, result: Result<BitIterator<'a>, RequestError>) {
        self.record(result.map(Iterator::collect));
    }
}

impl<'a> Complete<Result<RegisterIterator<'a>, RequestError>> for Results<Vec<Indexed<u16>>> {
    fn complete(self, result: Result<RegisterIterator<'a>, RequestError>) {
        self.record(result.map(Iterator::collect));
    }
}
