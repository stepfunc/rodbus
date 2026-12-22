// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! The settings of a client: how it logs its connection, and the options of the functions that
//! `TcpClient` replaces

use std::num::NonZeroUsize;

use rodbus_core::decode::DecodeLevel;

use crate::client::channel::DEFAULT_MAX_QUEUED_REQUESTS;

/// How verbose to make the event logging of the communication channel itself
#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
pub enum ChannelLoggingMode {
    /// Log every event at the INFO level, e.g. even failed connections when the client is
    /// already disconnected.
    ///
    /// This is the default, but can get noisy if connection attempts are repeatedly failing
    /// depending on how the backoff is configured.
    #[default]
    Verbose,
    /// Non-state transitions events that are normally at the INFO level are instead logged at the
    /// DEBUG level
    ///
    /// State transitions (e.g. CONNECTED -> DISCONNECTED) are still logged at INFO level. This can
    /// greatly reduce verbosity of logging during disrupted communication, but comes with a loss
    /// of visibility
    StateChanges,
}

/// The options of a TCP or TLS client, as the functions that `TcpClient` replaces take them
#[doc(hidden)]
#[derive(Copy, Clone, Debug)]
pub struct ClientOptions {
    pub(crate) channel_logging: ChannelLoggingMode,
    pub(crate) max_queued_requests: usize,
    pub(crate) decode_level: DecodeLevel,
    pub(crate) max_timeouts: Option<NonZeroUsize>,
}

impl ClientOptions {
    /// Set the channel logging type
    ///
    /// Note: defaults to [`ChannelLoggingMode::Verbose`]
    pub fn channel_logging(self, channel_logging: ChannelLoggingMode) -> Self {
        Self {
            channel_logging,
            ..self
        }
    }

    /// Set the maximum number of queued requests
    ///
    /// Note: defaults to 16. A value of 0 is treated as 1, and values above what the runtime
    /// supports (`tokio::sync::Semaphore::MAX_PERMITS`) as that maximum.
    pub fn max_queued_requests(self, max_queued_requests: usize) -> Self {
        Self {
            max_queued_requests,
            ..self
        }
    }

    /// Set the decode level
    ///
    /// Note: defaults to [`DecodeLevel::default()`]
    pub fn decode_level(self, decode_level: DecodeLevel) -> Self {
        Self {
            decode_level,
            ..self
        }
    }

    /// Set the maximum number of consecutive response timeouts before forcing a reconnect
    ///
    /// Useful for detecting dead TCP connections where the remote device stops responding
    /// but doesn't send a proper FIN/RST (e.g., due to network issues or third-party interference).
    /// The count starts at zero on each new connection, and resets whenever a request ends other
    /// than by a response timeout, including with an exception or a malformed response.
    ///
    /// Defaults to `None` (no limit)
    pub fn max_response_timeouts(self, max_timeouts: Option<NonZeroUsize>) -> Self {
        Self {
            max_timeouts,
            ..self
        }
    }
}

impl Default for ClientOptions {
    fn default() -> Self {
        Self {
            channel_logging: ChannelLoggingMode::default(),
            max_queued_requests: DEFAULT_MAX_QUEUED_REQUESTS,
            decode_level: DecodeLevel::default(),
            max_timeouts: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use rodbus_core::decode::AppDecodeLevel;

    use super::*;

    #[test]
    fn each_client_option_setter_changes_only_its_own_value() {
        type Fields = (ChannelLoggingMode, usize, DecodeLevel, Option<NonZeroUsize>);
        fn fields(options: ClientOptions) -> Fields {
            (
                options.channel_logging,
                options.max_queued_requests,
                options.decode_level,
                options.max_timeouts,
            )
        }

        // no field has its default, so a setter that resets another one is seen
        let logging = ChannelLoggingMode::StateChanges;
        let decode = AppDecodeLevel::DataValues.into();
        let timeouts = NonZeroUsize::new(2);
        let options = ClientOptions {
            channel_logging: logging,
            max_queued_requests: 3,
            decode_level: decode,
            max_timeouts: timeouts,
        };
        assert_eq!(
            fields(options.channel_logging(ChannelLoggingMode::Verbose)),
            (ChannelLoggingMode::Verbose, 3, decode, timeouts)
        );
        assert_eq!(
            fields(options.max_queued_requests(4)),
            (logging, 4, decode, timeouts)
        );
        assert_eq!(
            fields(options.decode_level(DecodeLevel::nothing())),
            (logging, 3, DecodeLevel::nothing(), timeouts)
        );
        assert_eq!(
            fields(options.max_response_timeouts(None)),
            (logging, 3, decode, None)
        );
    }
}
