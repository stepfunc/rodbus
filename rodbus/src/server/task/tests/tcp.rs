// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! Server sessions over TCP framing: what the handle sets, and replies that can't be written

use std::future::Future;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_test::{assert_pending, assert_ready, assert_ready_eq};

use super::harness::*;
use crate::common::clock::TokioClock;
use crate::common::core_test_support::{mbap, READ_REGISTER};
use crate::common::phys::PhysLayer;
use crate::common::test_support::{decode_every_layer, watchdog, Stop};
use crate::decode::DecodeLevel;
use crate::error::FrameParseError;
use crate::server::control::{pair, ServerObserver};
use crate::server::handler::{RequestHandler, ServerHandlerMap};
use crate::server::session::Server;
#[cfg(feature = "enable-tls")]
use crate::server::task::AuthorizationType;
use crate::server::task::{SessionEnd, SessionTask};
#[cfg(feature = "enable-tls")]
use crate::server::{Authorization, AuthorizationHandler, ServerHandlerType};
#[cfg(feature = "enable-tls")]
use crate::tcp::tls::server::RoleAuthorizer;
#[cfg(feature = "enable-tls")]
use crate::AddressRange;
use crate::UnitId;

/// A session serving nothing over TCP, which steps with what `control` says, over a port
/// that stays open and quiet
struct QuietSession {
    session: SessionTask<Values>,
    io: PhysLayer,
    core: Server,
    _peer: tokio::io::DuplexStream,
}

impl QuietSession {
    fn new(control: ServerObserver) -> Self {
        let (local, peer) = tokio::io::duplex(64);
        Self {
            session: unauthorized(ServerHandlerMap::new(), control),
            io: PhysLayer::new_duplex(local),
            core: Server::tcp(),
            _peer: peer,
        }
    }

    /// One step of the session, which waits for a request
    fn step(
        &mut self,
        clock: TokioClock,
    ) -> tokio_test::task::Spawn<impl Future<Output = Result<(), SessionEnd>> + '_> {
        tokio_test::task::spawn(self.session.step(&mut self.core, &mut self.io, clock))
    }
}

// catches a wait that only a stop ends, where a waiting session takes a new level only when a
// request arrives, and a session that reads the level without marking it seen, whose next
// step would end at once (what the step hands the core isn't observable here)
#[test]
fn a_new_level_ends_a_waiting_step_and_a_session_started_after_it_steps_with_it() {
    let (mut handle, control) = pair(DecodeLevel::nothing());
    let clock = TokioClock::new();
    let (_running_stop, running_control) = control.session();
    let mut running = QuietSession::new(running_control);
    let mut step = running.step(clock);
    assert_pending!(step.poll());

    assert_ready!(tokio_test::task::spawn(handle.set_decode_level(decode_every_layer())).poll())
        .unwrap();
    assert!(step.is_woken());
    assert_ready_eq!(step.poll(), Ok(()));
    drop(step);
    let mut running_step = running.step(clock);
    assert_pending!(running_step.poll());

    let (_started_stop, started_control) = control.session();
    let mut started = QuietSession::new(started_control);
    let mut started_step = started.step(clock);
    assert_pending!(started_step.poll());

    assert_ready!(tokio_test::task::spawn(handle.set_decode_level(DecodeLevel::nothing())).poll())
        .unwrap();
    assert_ready_eq!(running_step.poll(), Ok(()));
    assert_ready_eq!(started_step.poll(), Ok(()));
}

// catches a failed reply write that ends the session as anything but a write error, or that
// lets the next pipelined request run
#[tokio::test]
async fn a_reply_that_cant_be_written_ends_the_session_before_the_next_request_runs() {
    watchdog(async {
        let (handlers, writes) = recording(&[1]);
        let (mut peer, task) = run_session(|control| unauthorized(handlers, control));
        // two writes of the register at 0x10, then the peer is gone before any reply
        let write = [0x06, 0x00, 0x10, 0x00, 0x01];
        peer.write_all(&[mbap(1, 1, &write), mbap(2, 1, &write)].concat())
            .await
            .unwrap();
        drop(peer);

        assert_eq!(
            task.await.unwrap(),
            SessionEnd::Write(std::io::ErrorKind::BrokenPipe)
        );
        assert_eq!(*writes.lock().unwrap(), [(1, 1)]);
    })
    .await;
}

// catches a session that takes a write to unit 0 as a broadcast, which TCP doesn't have, or that
// takes a request to another unit's handler
#[tokio::test]
async fn units_0_and_255_are_units_like_any_other_over_tcp() {
    watchdog(async {
        let (handlers, writes) = recording(&[0, 1, 0x7F, 0xFF]);
        let (mut peer, _task) = run_session(|control| unauthorized(handlers, control));

        for (unit, value) in [(0, 5), (0xFF, 6)] {
            // the reply echoes the write
            let write = mbap(1, unit, &[0x06, 0x00, 0x10, 0x00, value]);
            peer.write_all(&write).await.unwrap();
            let mut reply = [0u8; 12];
            peer.read_exact(&mut reply).await.unwrap();
            assert_eq!(reply.to_vec(), write);
        }
        assert_eq!(*writes.lock().unwrap(), [(0, 5), (0xFF, 6)]);
    })
    .await;
}

/// A session serving [`Values`] as unit 1 over a pipe too small for its reply to
/// [`READ_REGISTER`], and the peer, which has sent that read and doesn't read the reply
/// yet; returns once the session is stuck writing the reply
async fn session_writing_a_reply(
    control: ServerObserver,
) -> (tokio::io::DuplexStream, tokio::task::JoinHandle<SessionEnd>) {
    let handlers = ServerHandlerMap::single(UnitId::new(1), Values.wrap());
    let mut session = unauthorized(handlers, control);
    // the reply's 11 bytes don't fit
    let (local, mut peer) = tokio::io::duplex(8);
    let task = tokio::spawn(async move { session.run(&mut PhysLayer::new_duplex(local)).await });
    peer.write_all(&mbap(1, 1, &READ_REGISTER)).await.unwrap();
    // the paused clock only moves once the session is stuck writing
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    (peer, task)
}

// catches a reply's write that isn't raced against the stop, or whose race doesn't wake for it,
// which a peer that stops reading would hold up forever
#[tokio::test(start_paused = true)]
async fn a_stop_ends_a_session_whose_reply_cant_be_written() {
    watchdog(async {
        for stop in Stop::ALL {
            let (handle, control) = pair(DecodeLevel::nothing());
            let (_peer, task) = session_writing_a_reply(control).await;

            let _handle = stop.apply(handle);
            let ended = tokio::time::timeout(std::time::Duration::from_secs(1), task).await;
            assert_eq!(ended.unwrap().unwrap(), SessionEnd::Shutdown, "{stop:?}");
        }
    })
    .await;
}

// catches a reply written without the write timeout, so a client that stops reading holds its
// session for as long as the connection lasts
#[tokio::test(start_paused = true)]
async fn a_reply_the_peer_never_reads_ends_the_session_at_the_write_timeout() {
    watchdog(async {
        let (_handle, control) = pair(DecodeLevel::nothing());
        let started = tokio::time::Instant::now();
        let (_peer, task) = session_writing_a_reply(control).await;

        assert_eq!(
            task.await.unwrap(),
            SessionEnd::Write(std::io::ErrorKind::TimedOut)
        );
        assert_eq!(started.elapsed(), std::time::Duration::from_secs(30));
    })
    .await;
}

// catches a write that wins when the stop and the room to write come together, as under
// tokio-util's own `run_until_cancelled`, which polls the operation first
#[tokio::test(start_paused = true)]
async fn a_stop_wins_over_room_to_write_the_rest_of_a_reply() {
    watchdog(async {
        for stop in Stop::ALL {
            let (handle, control) = pair(DecodeLevel::nothing());
            let (mut peer, task) = session_writing_a_reply(control).await;

            let _handle = stop.apply(handle);
            // reading makes room for the rest of the reply before the session runs again
            let mut written = Vec::new();
            peer.read_to_end(&mut written).await.unwrap();
            assert_eq!(written, mbap(1, 1, &REGISTER_0X10)[..8], "{stop:?}");
            assert_eq!(task.await.unwrap(), SessionEnd::Shutdown, "{stop:?}");
        }
    })
    .await;
}

// catches a write that a new level cuts short like a stop, which the next step would start
// over, sending the start of the reply twice
#[tokio::test(start_paused = true)]
async fn a_new_level_leaves_a_reply_being_written_whole() {
    watchdog(async {
        let (mut handle, control) = pair(DecodeLevel::nothing());
        let (mut peer, task) = session_writing_a_reply(control).await;

        handle.set_decode_level(decode_every_layer()).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        assert!(!task.is_finished());

        peer.shutdown().await.unwrap();
        let mut written = Vec::new();
        peer.read_to_end(&mut written).await.unwrap();
        assert_eq!(written, mbap(1, 1, &REGISTER_0X10));
    })
    .await;
}

#[tokio::test]
async fn a_request_read_with_a_bad_header_after_it_is_answered_before_the_session_ends() {
    watchdog(async {
        let handlers = ServerHandlerMap::single(UnitId::new(1), Values.wrap());
        let (mut peer, task) = run_session(|control| unauthorized(handlers, control));

        // protocol id 1 isn't Modbus
        let bad_header = [0x00, 0x02, 0x00, 0x01, 0x00, 0x06, 0x01];
        let request = mbap(1, 1, &READ_REGISTER);
        // one write, so the session reads both before it answers
        peer.write_all(&[request.as_slice(), &bad_header].concat())
            .await
            .unwrap();

        let mut written = Vec::new();
        peer.read_to_end(&mut written).await.unwrap();
        assert_eq!(written, mbap(1, 1, &REGISTER_0X10));
        assert_eq!(
            task.await.unwrap(),
            SessionEnd::Fault(FrameParseError::UnknownProtocolId(1).into())
        );
    })
    .await;
}

/// Allows a read of holding registers only from unit 2, and only while its handler isn't locked
#[cfg(feature = "enable-tls")]
struct AllowsWhileUnlocked(ServerHandlerType<Values>);

#[cfg(feature = "enable-tls")]
impl AuthorizationHandler for AllowsWhileUnlocked {
    fn read_holding_registers(
        &self,
        unit_id: UnitId,
        _range: AddressRange,
        _role: &str,
    ) -> Authorization {
        match self.0.try_lock() {
            Ok(_) if unit_id == UnitId::new(2) => Authorization::Allow,
            _ => Authorization::Deny,
        }
    }
}

/// An authorization handler that reaches the same handler, as an FFI callback updating the
/// unit's values does, would deadlock if it were asked while the session holds the lock
#[cfg(feature = "enable-tls")]
#[tokio::test]
async fn a_request_is_authorized_before_its_handler_is_locked() {
    watchdog(async {
        let handler = Values.wrap();
        let authorizer = AllowsWhileUnlocked(handler.clone());
        let auth = AuthorizationType::Handler(RoleAuthorizer::new(
            std::sync::Arc::new(authorizer),
            "operator".to_string(),
        ));
        let handlers = ServerHandlerMap::single(UnitId::new(2), handler);
        let (mut peer, _) =
            run_session(|control| SessionTask::tcp(std::sync::Arc::new(handlers), auth, control));

        peer.write_all(&mbap(1, 2, &READ_REGISTER)).await.unwrap();
        // the session ends once it has answered what it read
        peer.shutdown().await.unwrap();
        let mut written = Vec::new();
        peer.read_to_end(&mut written).await.unwrap();
        assert_eq!(written, mbap(1, 2, &REGISTER_0X10));
    })
    .await;
}
