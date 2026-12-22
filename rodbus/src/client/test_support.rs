// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! Test helpers shared by the client's tests

use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::task::JoinHandle;

use crate::client::message::{Command, Promises, Request};
use crate::client::queue::{bounded, Receiver};
use crate::client::run_state::StopReason;
use crate::client::session::{Action, Client};
use crate::client::{Channel, RequestParam};
use crate::common::core_harness::fill;
use crate::common::core_test_support::mbap;
use crate::common::time::MonotonicTime;
use crate::common::token::{Read, Wait};
use crate::error::RequestErrorDetail;
use crate::{AddressRange, BitIterator, Indexed, RegisterIterator, RequestError, UnitId};

/// What a request without a response in time fails with
pub(crate) const TIMED_OUT: RequestError = RequestError(RequestErrorDetail::ResponseTimeout);

/// What a request without a connection fails with
pub(crate) const NO_CONNECTION: RequestError = RequestError(RequestErrorDetail::NoConnection);

/// Records every completion of the callbacks it hands out
pub(crate) struct Completions<T> {
    results: Arc<Mutex<Vec<Result<T, RequestError>>>>,
}

impl<T> Completions<T>
where
    T: Send + 'static,
{
    pub(crate) fn new() -> Self {
        Self {
            results: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// What the callbacks delivered since the last call
    pub(crate) fn take(&self) -> Vec<Result<T, RequestError>> {
        std::mem::take(&mut *self.results.lock().unwrap())
    }

    pub(crate) fn callback(&self) -> impl FnOnce(Result<T, RequestError>) + Send + Sync + 'static {
        let results = self.results.clone();
        move |result| results.lock().unwrap().push(result)
    }
}

impl Completions<Vec<Indexed<bool>>> {
    pub(crate) fn bits(
        &self,
    ) -> impl FnOnce(Result<BitIterator, RequestError>) + Send + Sync + 'static {
        let results = self.results.clone();
        move |result: Result<BitIterator, RequestError>| {
            results.lock().unwrap().push(result.map(|x| x.collect()))
        }
    }
}

impl Completions<Vec<Indexed<u16>>> {
    pub(crate) fn registers(
        &self,
    ) -> impl FnOnce(Result<RegisterIterator, RequestError>) + Send + Sync + 'static {
        let results = self.results.clone();
        move |result: Result<RegisterIterator, RequestError>| {
            results.lock().unwrap().push(result.map(|x| x.collect()))
        }
    }
}

/// A [`Channel`] with no task and a queue of `capacity`: the test is the receiving end
pub(crate) fn channel(capacity: usize) -> (Channel, Receiver<Command>) {
    let (tx, rx) = bounded(capacity);
    (Channel { tx }, rx)
}

/// Read coils 7 and 8 from unit 1 in the background, with a response timeout of `timeout`
pub(crate) fn read_coils(
    channel: &Channel,
    timeout: Duration,
) -> JoinHandle<Result<Vec<Indexed<bool>>, RequestError>> {
    let channel = channel.clone();
    tokio::spawn(async move {
        channel
            .read_coils(
                RequestParam::new(UnitId::new(1), timeout),
                AddressRange::try_from(7, 2).unwrap(),
            )
            .await
    })
}

/// Disable `channel` or shut it down, as `reason` says
pub(crate) fn stop(channel: &Channel, reason: StopReason) {
    match reason {
        StopReason::Disable => channel.disable(),
        StopReason::Shutdown => channel.shutdown(),
    }
}

/// Send `request` at the epoch on a new session over TCP: the session, which waits for the answer,
/// and the frame it wrote
fn send(request: Request) -> (Client<Promises>, Vec<u8>) {
    let mut client = Client::tcp(None);
    assert!(client.send(request).is_ok(), "a new session has room");
    let Action::Transmit { tx } = client.poll(MonotonicTime::default()) else {
        panic!("the session didn't write the request");
    };
    let frame = tx.chunk().to_vec();
    tx.written(MonotonicTime::default());
    (client, frame)
}

/// The read `client` waits with once it has done everything else at the epoch, and its deadline
fn wait(client: &mut Client<Promises>) -> (Read<'_, Client<Promises>>, Option<MonotonicTime>) {
    match client.poll(MonotonicTime::default()) {
        Action::Wait {
            wait: Wait::Read { read, deadline },
        } => (read, deadline),
        _ => panic!("the session didn't wait for more"),
    }
}

/// The PDU `request` is sent as: its function code, then its fields. The request is then dropped
/// unanswered
pub(crate) fn pdu(request: Request) -> Vec<u8> {
    let (_, frame) = send(request);
    // the MBAP header is 7 bytes
    frame[7..].to_vec()
}

/// The unit `request` is sent to, and how long a session waits for the answer. The request is then
/// dropped unanswered
pub(crate) fn unit_and_timeout(request: Request) -> (u8, Option<Duration>) {
    let (mut client, frame) = send(request);
    let (_, deadline) = wait(&mut client);
    // the unit id is the last byte of the MBAP header
    (frame[6], deadline.map(MonotonicTime::elapsed))
}

/// Answer `request` with the PDU `response`
pub(crate) fn answer(request: Request, response: &[u8]) {
    let (mut client, frame) = send(request);
    let (read, _) = wait(&mut client);
    let answer = mbap(u16::from_be_bytes([frame[0], frame[1]]), frame[6], response);
    assert_eq!(
        fill(read, &answer, MonotonicTime::default()),
        answer.len(),
        "a new session has space for a frame"
    );
    let (read, _) = wait(&mut client);
    assert!(read.has_room(), "the session took no answer");
}
