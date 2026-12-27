// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use core::num::NonZeroUsize;

/// The options of a [`Client::tcp`](crate::client::Client::tcp) session
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TcpSessionOptions {
    pub(crate) max_response_timeouts: Option<NonZeroUsize>,
    pub(crate) max_in_flight: NonZeroUsize,
}

impl Default for TcpSessionOptions {
    /// No limit on response timeouts, and one request in flight
    fn default() -> Self {
        Self {
            max_response_timeouts: None,
            max_in_flight: NonZeroUsize::MIN,
        }
    }
}

impl TcpSessionOptions {
    /// How many consecutive response timeouts end the session
    #[must_use]
    pub fn max_response_timeouts(self, max: NonZeroUsize) -> Self {
        Self {
            max_response_timeouts: Some(max),
            ..self
        }
    }

    /// How many requests of a read set may wait for a response at once
    ///
    /// Set more than one only for a server that answers in the order of the requests. Values above
    /// 128 are treated as 128.
    #[must_use]
    pub fn max_in_flight(self, max: NonZeroUsize) -> Self {
        Self {
            max_in_flight: max,
            ..self
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // catches another default than documented, which every session without the option would get
    #[test]
    fn a_session_has_the_documented_defaults() {
        let expected = TcpSessionOptions {
            max_response_timeouts: None,
            max_in_flight: NonZeroUsize::MIN,
        };
        assert_eq!(TcpSessionOptions::default(), expected);
    }
}
