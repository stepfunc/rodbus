// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! The settings of a client

/// How a client logs its failed connection attempts
///
/// Changes of state are logged the same way in both modes: a new connection at the INFO level, and
/// a lost one at the WARN level.
#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
pub enum ChannelLoggingMode {
    /// Log each failed attempt at the WARN level, with its cause
    ///
    /// This is the default. It repeats for as long as the server can't be reached, as often as the
    /// retry strategy makes attempts.
    #[default]
    Verbose,
    /// Log each failed attempt at the DEBUG level
    ///
    /// This keeps a long outage out of the log, but the reason that a server can't be reached, such
    /// as a wrong host name or a bad certificate, is then logged only at the DEBUG level. The
    /// client's listener is told that an attempt failed, but not why.
    StateChanges,
}
