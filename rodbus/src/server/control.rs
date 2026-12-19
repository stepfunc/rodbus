// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! The handle of a server's task

use crate::common::cancellation::ShutdownHandle;
use crate::decode::DecodeLevel;
use crate::error::Shutdown;
use crate::server::task::ServerCommand;

/// Fine for this to be a constant since the corresponding channel is only used for commands
pub(crate) const SERVER_COMMAND_CHANNEL_CAPACITY: usize = 8;

/// Handle to the server async task. The associated task is shutdown when the handle is dropped or
/// [`ServerHandle::shutdown`] is called.
#[derive(Debug)]
pub struct ServerHandle {
    tx: tokio::sync::mpsc::Sender<ServerCommand>,
    shutdown: ShutdownHandle,
}

impl ServerHandle {
    pub(crate) fn new(
        tx: tokio::sync::mpsc::Sender<ServerCommand>,
        shutdown: ShutdownHandle,
    ) -> Self {
        ServerHandle { tx, shutdown }
    }

    /// Change the decoding level for future sessions and the active ones
    ///
    /// Active TCP sessions get the change on a best-effort basis: one whose queue of commands is
    /// full keeps its current level.
    pub async fn set_decode_level(&mut self, level: DecodeLevel) -> Result<(), Shutdown> {
        self.tx.send(ServerCommand::ChangeDecoding(level)).await?;
        Ok(())
    }

    /// Begin shutting down the server task, even while the [`ServerHandle`] is still alive
    ///
    /// The listener stops accepting connections, and each active session is cancelled at its next
    /// suspension point. A response that is partially written is abandoned.
    ///
    /// Calling this more than once, or after the task has already terminated, has no effect.
    pub fn shutdown(&self) {
        self.shutdown.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::Shutdown;

    #[tokio::test]
    async fn set_decode_level_sends_the_change_until_the_task_has_ended() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let (shutdown, _signal) = crate::common::cancellation::pair();
        let mut handle = ServerHandle::new(tx, shutdown);
        let level = DecodeLevel::nothing().application(crate::decode::AppDecodeLevel::DataValues);

        assert_eq!(handle.set_decode_level(level).await, Ok(()));
        let Ok(ServerCommand::ChangeDecoding(received)) = rx.try_recv() else {
            panic!("expected a command");
        };
        assert_eq!(received, level);

        // the task owns the receiver
        drop(rx);
        assert_eq!(handle.set_decode_level(level).await, Err(Shutdown));
    }
}
