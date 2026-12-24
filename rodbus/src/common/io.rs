// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! The I/O both roles' loops run for their cores: the writes of what a core offers, and the reads
//! into the space it lends

use std::io::ErrorKind;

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
/// It spends the task's budget, since a TLS stream may have bytes ready without a read from its
/// socket, which would. A session only goes on for as long as it reads, so this keeps a busy one from
/// holding its thread, and it never yields between a read and what follows.
pub(crate) async fn read_into<C: Core>(
    io: &mut PhysLayer,
    level: PhysDecodeLevel,
    clock: TokioClock,
    mut read: Read<'_, C>,
) -> std::io::Result<()> {
    consume_budget().await;
    let count = io.read(read.space(), level).await?;
    if count == 0 {
        return Err(ErrorKind::UnexpectedEof.into());
    }
    read.received(count, clock.now());
    Ok(())
}
