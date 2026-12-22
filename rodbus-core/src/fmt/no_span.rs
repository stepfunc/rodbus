// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! No spans: what stands in for the span of `tracing` when the crate logs another way, or not at
//! all.
//!
//! `info_span!` still checks its field values as expressions, in a branch that never runs. So a
//! value that is only a span's field doesn't become unused, and nothing is evaluated.

/// Takes a name and fields as `key = %value`, and returns a [`Span`]
macro_rules! info_span {
    ($name:literal $(, $key:ident = %$value:expr)*) => {{
        if false {
            $( _ = &$value; )*
        }
        $crate::fmt::Span::none()
    }};
}

/// Stands in for the span of `tracing`: it holds nothing, and running code in it only runs the code
pub(crate) struct Span;

impl Span {
    pub(crate) const fn none() -> Self {
        Self
    }

    pub(crate) fn in_scope<F: FnOnce() -> T, T>(&self, f: F) -> T {
        f()
    }
}
