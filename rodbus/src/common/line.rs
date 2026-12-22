// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

#[cfg(feature = "serial")]
use crate::common::frame::FrameDestination;
use crate::common::frame::{FrameHeader, TxId};
use crate::common::time::MonotonicTime;
#[cfg(feature = "serial")]
use crate::common::timing::InterFrameGap;
use crate::types::UnitId;

/// The line a session's frames go out on, which decides when one may be written and how a request
/// is addressed
pub(crate) enum Line {
    /// TCP or TLS: at once
    Tcp,
    /// once the serial line has been quiet for t3.5
    #[cfg(feature = "serial")]
    Rtu(InterFrameGap),
}

impl Line {
    /// When the next frame may be written, if not at once
    pub(crate) fn ready_at(&self) -> Option<MonotonicTime> {
        match self {
            Self::Tcp => None,
            #[cfg(feature = "serial")]
            Self::Rtu(gap) => Some(gap.ready_at()),
        }
    }

    /// `count` bytes were received at `now`
    pub(crate) fn received(&mut self, count: usize, now: MonotonicTime) {
        match (self, count, now) {
            (Self::Tcp, _, _) => {}
            #[cfg(feature = "serial")]
            (Self::Rtu(gap), count, now) => gap.after_read(count, now),
        }
    }

    /// A frame of `length` bytes was written at `now`; returns when its last byte is sent, which on
    /// a serial line is an estimate, since the driver may still be sending
    pub(crate) fn written(&mut self, length: usize, now: MonotonicTime) -> MonotonicTime {
        match (self, length) {
            (Self::Tcp, _) => now,
            #[cfg(feature = "serial")]
            (Self::Rtu(gap), length) => gap.after_write(length, now),
        }
    }

    /// The header of a request to `unit_id`
    pub(crate) fn request_header(&self, unit_id: UnitId, tx_id: TxId) -> FrameHeader {
        match self {
            Self::Tcp => FrameHeader::new_tcp_header(unit_id, tx_id),
            // a request to address 0 is a broadcast, which nothing answers
            #[cfg(feature = "serial")]
            Self::Rtu(_) => FrameHeader::new_rtu_header(FrameDestination::UnitId(unit_id)),
        }
    }

    /// Whether a request to `unit_id` is a broadcast, which nothing answers: address 0 on a serial
    /// line. TCP has no broadcast
    pub(crate) fn is_broadcast(&self, unit_id: UnitId) -> bool {
        unit_id == UnitId::broadcast() && !matches!(self, Self::Tcp)
    }
}
