// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! The settings of a client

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
