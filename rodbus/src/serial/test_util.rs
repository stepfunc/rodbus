// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! Test support shared by the serial client and the serial server

use std::time::Duration;

use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

use crate::serial::settings::{DataBits, FlowControl, Parity, SerialSettings, StopBits};
use crate::{Period, RetryStrategy};

/// Settings that all differ from their defaults
pub(crate) fn other_settings() -> SerialSettings {
    SerialSettings::default()
        .baud_rate(19200)
        .data_bits(DataBits::Seven)
        .flow_control(FlowControl::Hardware)
        .stop_bits(StopBits::Two)
        .parity(Parity::Even)
}

/// How late tokio may wake a timer: it rounds deadlines up to the next millisecond
pub(crate) const TIMER_RESOLUTION: Duration = Duration::from_millis(1);

/// t3.5 at 1200 baud, in whole nanoseconds
pub(crate) const T3_5_AT_1200: Duration = Duration::from_nanos(32_083_331);

/// Check that `elapsed` is `expected`, to the timer's resolution
pub(crate) fn assert_waited(elapsed: Duration, expected: Duration) {
    assert!(elapsed >= expected, "{elapsed:?} < {expected:?}");
    assert!(
        elapsed <= expected.checked_add(TIMER_RESOLUTION).unwrap(),
        "{elapsed:?} > {expected:?} + {TIMER_RESOLUTION:?}"
    );
}

/// A path that can't be opened, so every attempt to open the port fails
pub(crate) const UNOPENABLE: &str = "/dev/rodbus-does-not-exist";

/// What the peer at the other end of an in-memory port sees when it reads without waiting
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PeerView {
    /// the read waits for data: the port is still open
    Open,
    /// the read returns end of file: the port was dropped
    Closed,
}

impl PeerView {
    pub(crate) fn of(peer: &mut tokio::io::DuplexStream) -> Self {
        let mut byte = [0u8; 1];
        match tokio_test::task::spawn(tokio::io::AsyncReadExt::read(peer, &mut byte)).poll() {
            std::task::Poll::Pending => Self::Open,
            std::task::Poll::Ready(Ok(0)) => Self::Closed,
            other => panic!("the peer read {other:?}"),
        }
    }
}

/// The delay [`RecordingRetry`] returns for every retry, which no code would wait by itself
pub(crate) const DELAY: Duration = Duration::from_millis(123);

/// A call a task made on its [`RetryStrategy`]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RetryCall {
    Reset,
    AfterFailedConnect,
    AfterDisconnect,
}

/// Records each call and always returns [`DELAY`]
pub(crate) struct RecordingRetry {
    calls: UnboundedSender<RetryCall>,
}

impl RecordingRetry {
    /// A strategy that records the calls a task makes on it, and those calls
    pub(crate) fn boxed() -> (Box<dyn RetryStrategy>, UnboundedReceiver<RetryCall>) {
        let (calls, retry) = tokio::sync::mpsc::unbounded_channel();
        (Box::new(Self { calls }), retry)
    }

    fn record(&mut self, call: RetryCall) {
        self.calls.send(call).ok();
    }
}

impl RetryStrategy for RecordingRetry {
    fn reset(&mut self) {
        self.record(RetryCall::Reset);
    }

    fn after_failed_connect(&mut self) -> Period {
        self.record(RetryCall::AfterFailedConnect);
        Period::saturating(DELAY)
    }

    fn after_disconnect(&mut self) -> Period {
        self.record(RetryCall::AfterDisconnect);
        Period::saturating(DELAY)
    }
}
