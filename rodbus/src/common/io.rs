// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! The I/O both roles' loops run for their cores: the writes of what a core offers, and the reads
//! into the space it lends

use std::future::{poll_fn, Future};
use std::io::ErrorKind;
use std::pin::pin;
use std::task::Poll;

use tokio::task::coop::consume_budget;

use rodbus_core::decode::PhysDecodeLevel;
use rodbus_core::driver::{Core, Read, Transmit};

use crate::common::clock::TokioClock;
use crate::common::phys::PhysLayer;

/// Write the bytes `tx` offers, and tell the core when they were written
///
/// Dropped before it completes, it may have sent part of a frame, so the session ends then.
pub(crate) async fn write_from<C: Core>(
    io: &mut PhysLayer,
    level: PhysDecodeLevel,
    clock: TokioClock,
    tx: Transmit<'_, C>,
) -> std::io::Result<()> {
    io.write(tx.chunk(), level).await?;
    tx.written(clock.now());
    Ok(())
}

/// Read into the space `read` lends, and tell the core what was read and when the read completed
///
/// The end of the stream is an error. Dropped before it completes, it loses nothing.
///
/// A read spends the task's budget even if a TLS stream had the bytes ready, which its socket would
/// have spent. A session only goes on for as long as it reads, so a busy one yields before its next
/// wait. It doesn't yield here, where a stop could drop what was read, nor before the read, where a
/// deadline could overtake bytes that are ready.
pub(crate) async fn read_into<C: Core>(
    io: &mut PhysLayer,
    level: PhysDecodeLevel,
    clock: TokioClock,
    mut read: Read<'_, C>,
) -> std::io::Result<()> {
    let count = io.read(read.space(), level).await?;
    if count == 0 {
        return Err(ErrorKind::UnexpectedEof.into());
    }
    read.received(count, clock.now());
    let mut spend = pin!(consume_budget());
    poll_fn(|cx| {
        let _: Poll<()> = spend.as_mut().poll(cx);
        Poll::Ready(())
    })
    .await;
    Ok(())
}
