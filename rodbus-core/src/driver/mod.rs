// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! Running a client or server session on your own I/O: the tokens for its reads and writes, the time,
//! and why a session ends
//!
//! A [`Client`] or a [`Server`] is one session, which lasts as long as its connection, or as long as
//! its serial port is open. It does no I/O, reads no clock and spawns nothing: your I/O code gives it
//! the time and the bytes it read, and writes the bytes it offers. This page is the guide to writing
//! that code, on a blocking thread, an async executor or bare metal.
//!
//! Two complete programs come with the crate. Each runs on a blocking TCP socket and uses only the
//! standard library: [`blocking_server.rs`] and [`blocking_client.rs`].
//!
//! # The loop
//!
//! Call `poll` with the time, in a loop. Each poll returns an action, the one thing to do before the
//! next poll. The loop keeps nothing between two polls. The [front page](crate#how-it-runs) shows a
//! server's whole loop. A client's also takes requests from your application where it waits. Here it is,
//! written against a small trait that stands for your platform:
//!
//! ```
//! use rodbus_core::client::{Action, Client, Completions, Request};
//! use rodbus_core::driver::{EndReason, MonotonicTime, Wait};
//!
//! /// What the loop needs from your platform. An error is the reason to end the session
//! trait Platform<S: Completions> {
//!     /// The time on a clock that never goes backwards
//!     fn now(&self) -> MonotonicTime;
//!
//!     /// Write all of `bytes`, and flush them if the connection buffers writes
//!     async fn write(&mut self, bytes: &[u8]) -> Result<(), EndReason>;
//!
//!     /// Read into `space` until bytes arrive, `deadline` passes or, if the client `has_room`, the
//!     /// application makes a request, whichever comes first
//!     async fn read(
//!         &mut self,
//!         space: &mut [u8],
//!         deadline: Option<MonotonicTime>,
//!         has_room: bool,
//!     ) -> Result<Woken<S>, EndReason>;
//!
//!     /// Wait until `deadline` without reading
//!     async fn sleep_until(&mut self, deadline: MonotonicTime) -> Result<(), EndReason>;
//!
//!     /// Close the connection or port
//!     fn close(&mut self);
//! }
//!
//! /// What ended a wait
//! enum Woken<S: Completions> {
//!     /// This many bytes were read
//!     Bytes(usize),
//!     /// The deadline passed
//!     Deadline,
//!     /// The application made a request
//!     Request(Request<S>),
//! }
//!
//! /// Run `client` until something ends the session
//! async fn run<S: Completions, P: Platform<S>>(mut client: Client<S>, io: &mut P) {
//!     loop {
//!         if let Err(reason) = step(&mut client, io).await {
//!             io.close();
//!             // fails the request that has no answer yet, if there is one
//!             return client.end(reason);
//!         }
//!     }
//! }
//!
//! /// Poll `client` and do the one thing it returns
//! async fn step<S, P>(client: &mut Client<S>, io: &mut P) -> Result<(), EndReason>
//! where
//!     S: Completions,
//!     P: Platform<S>,
//! {
//!     match client.poll(io.now()) {
//!         Action::Transmit { tx, .. } => {
//!             io.write(tx.chunk()).await?;
//!             tx.written(io.now());
//!         }
//!         Action::Wait { wait: Wait::Read { mut read, deadline, .. }, .. } => {
//!             let has_room = read.has_room();
//!             match io.read(read.space(), deadline, has_room).await? {
//!                 Woken::Bytes(count) => read.received(count, io.now()),
//!                 // the next poll does what is due, such as failing a request that timed out
//!                 Woken::Deadline => {}
//!                 Woken::Request(request) => {
//!                     // it comes back only without room for it
//!                     if let Err(refused) = client.send(request) {
//!                         refused.fail(EndReason::Disconnected);
//!                     }
//!                 }
//!             }
//!         }
//!         Action::Wait { wait: Wait::Until { deadline, .. }, .. } => {
//!             io.sleep_until(deadline).await?;
//!         }
//!         Action::Close { fault, .. } => return Err(EndReason::Fault(fault)),
//!     }
//!     Ok(())
//! }
//! ```
//!
//! # The actions
//!
//! The two roles have an action type each, [`client::Action`] and [`server::Action`]. Their tokens borrow
//! the session, so the compiler prevents another poll while you hold one. Dropping a token changes
//! nothing: the next poll offers the same bytes or request, and what was read stays buffered.
//!
//! ## Transmit: write the bytes
//!
//! Write all of [`Transmit::chunk`], then call [`Transmit::written`] with the time.
//!
//! - If the connection buffers writes, as TLS libraries often do, flush it before you call `written`.
//!   Otherwise the peer may never get the frame, and both ends wait.
//! - Race a write only against a request to stop. A write that fails or is cut short may leave part of
//!   a frame on the wire, so end the session after one.
//! - The session puts no limit on how long a write takes. A write timeout is yours to add, and covers
//!   the flush too.
//!
//! ## Input: handle a request
//!
//! Only a server has it. [`Input::handle`] checks the request, runs it on the [`RequestHandler`] that
//! your [`Units`] have for it, and prepares the reply, if it gets one. Nothing is read or written until
//! it returns, so keep handlers short.
//!
//! ## Wait: read until something happens
//!
//! [`Wait::Read`] lends space to read into. Read until the first of these, then poll again:
//!
//! - Bytes arrive. Report them with [`Read::received`]: how many, and the time the read completed.
//! - The deadline passes. If there is none, the session has nothing scheduled.
//! - Something of your own needs the session: a request to send, a new decode level, a request to stop.
//!
//! This is the one action to race freely. Dropping the [`Read`] loses nothing, but your own read must
//! be safe to cancel: bytes it took and didn't report are lost.
//!
//! On TCP, a read of no bytes means the peer closed the connection, so end the session.
//!
//! [`Wait::Until`] only happens on a serial line, which has to be quiet for a while before a frame is
//! sent. Read nothing until the deadline, then poll again.
//!
//! ## Close: end the session
//!
//! The [`Fault`] says why the session can't go on. Close the connection. A client's requests need an end
//! too: see [below](#a-clients-requests).
//!
//! # Serial lines
//!
//! On a serial line, the silence between frames is part of the protocol, and a session measures it
//! from the times you report.
//!
//! - Report bytes as soon as they arrive, with the time that read completed. If a UART driver holds back
//!   the rest of a frame for too long, the session drops the beginning.
//! - If the line echoes what you send, as some RS-485 adapters do, don't report the echo. The response
//!   to a write of one coil or register is the same as the request, so a client would take its own
//!   request for the response.
//!
//! # Time
//!
//! A session has no clock. A [`MonotonicTime`] is the time elapsed on a clock that never goes backwards,
//! counted from whenever you choose, such as power-up. Read the clock again for each call that takes
//! the time. Deadlines are on the same clock.
//!
//! # A client's requests
//!
//! Make a [`Request`] with the sink that its result goes to, from the [`Completions`] you choose.
//! Give it to [`Client::send`] when a wait [`has_room`](Read#method.has_room) for one, and keep the
//! others in a queue of your own.
//!
//! The sink is completed inside a call to `send`, `poll`, `end` or `fail`, so don't hold a lock that the
//! sink takes across one, and don't wait for the result inside the loop. When the session is over, call
//! [`Client::end`] with the reason, which fails the request that has no answer yet. A request that
//! was never sent is failed with [`Request::fail`].
//!
//! # What is left to your I/O code
//!
//! - **Connecting**: opening and closing the port or socket, listening, accepting, TLS.
//! - **Retrying**: when to connect again after a session ends. Make a new session for each connection.
//! - **Write timeouts**: how long a write may take before you give up the connection.
//! - **Queueing**: holding the requests that the client has no room for.
//! - **Waking the loop**: ending a wait when the application makes a request or asks to stop.
//!
//! [`Client`]: crate::client::Client
//! [`Client::send`]: crate::client::Client::send
//! [`Client::end`]: crate::client::Client::end
//! [`client::Action`]: crate::client::Action
//! [`Completions`]: crate::client::Completions
//! [`Request`]: crate::client::Request
//! [`Request::fail`]: crate::client::Request::fail
//! [`Server`]: crate::server::Server
//! [`server::Action`]: crate::server::Action
//! [`Input::handle`]: crate::server::Input::handle
//! [`Units`]: crate::server::Units
//! [`RequestHandler`]: crate::server::RequestHandler
// the examples as the published crate has them, in the release these docs are built from
#![doc = concat!(
    "[`blocking_server.rs`]: https://docs.rs/crate/rodbus-core/",
    env!("CARGO_PKG_VERSION"),
    "/source/examples/blocking_server.rs\n",
    "[`blocking_client.rs`]: https://docs.rs/crate/rodbus-core/",
    env!("CARGO_PKG_VERSION"),
    "/source/examples/blocking_client.rs",
)]

mod end;
mod time;
mod token;

pub use end::*;
pub use time::*;
pub use token::*;
