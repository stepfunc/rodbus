// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! Any client session against a model of it: which frame it writes and when, how long it waits, when
//! it has room for a request, what every request completes with, and why the session closes
//!
//! - `cases`: what is generated, a list of requests and how the peer and the I/O loop behave
//! - `requests`: the requests of every kind, and the events their sinks get
//! - `messages`: the PDUs of requests and answers, and what a request gets from one
//! - `model`: the session as its contract says it is
//! - `peer`: what is on its way to the client, and when it arrives
//! - `session`: the I/O loop, which runs a client next to the model and compares each step

mod cases;
mod messages;
mod model;
mod peer;
mod requests;
mod session;
mod tests;
