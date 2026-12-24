// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use std::future::Future;
use std::pin::Pin;

/// Told each new state of a client's connection or serial port
///
/// Implement [`update`](Self::update) as an `async fn`:
///
/// ```
/// use rodbus::client::{ClientState, Listener};
///
/// struct PrintState;
///
/// impl Listener<ClientState> for PrintState {
///     async fn update(&mut self, state: ClientState) {
///         println!("client state: {state:?}");
///     }
/// }
/// ```
pub trait Listener<T>: Send {
    /// Inform the listener that the value has changed
    ///
    /// The client's task waits for the update to complete, so one that never does stalls the client,
    /// even once it is asked to shut down. This includes the last update, of the shutdown itself.
    fn update(&mut self, value: T) -> impl Future<Output = ()> + Send;
}

/// A [`Listener`] as a trait object, so that a client's type doesn't name its listener's
///
/// Each update allocates its future, which is rare enough: a state changes when a connection does.
pub(crate) trait BoxedListener<T>: Send {
    fn update_boxed(&mut self, value: T) -> Pin<Box<dyn Future<Output = ()> + Send + '_>>;
}

impl<T: Send + 'static, L: Listener<T>> BoxedListener<T> for L {
    fn update_boxed(&mut self, value: T) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(self.update(value))
    }
}

/// Listener that does nothing
pub(crate) struct NullListener;

impl<T: Send> Listener<T> for NullListener {
    async fn update(&mut self, _value: T) {}
}

/// State of TCP/TLS client connection
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ClientState {
    /// Client is disabled
    Disabled,
    /// Client attempting to establish a connection
    Connecting,
    /// Client is connected
    ///
    /// With TLS 1.3, that is before the server has checked the client's certificate. If the server
    /// refuses it, the client disconnects right after.
    Connected,
    /// Client is waiting to retry after a failed attempt to connect
    WaitAfterFailedConnect(std::time::Duration),
    /// Client is waiting to retry after a disconnection
    WaitAfterDisconnect(std::time::Duration),
    /// Client has been shut down
    Shutdown,
}

/// State of the serial port
#[cfg(feature = "serial")]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum PortState {
    /// Disabled and idle until enabled
    Disabled,
    /// Waiting to perform an open retry
    Wait(std::time::Duration),
    /// Port is open
    Open,
    /// Port has been shut down
    Shutdown,
}
