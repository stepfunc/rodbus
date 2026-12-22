// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use crate::common::time::MonotonicTime;
#[cfg(feature = "serial")]
use crate::serial::timing::InterFrameGap;

/// The line a session's frames go out on, which decides when one may be written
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

    /// A frame of `length` bytes was written at `now`
    pub(crate) fn written(&mut self, length: usize, now: MonotonicTime) {
        match (self, length, now) {
            (Self::Tcp, _, _) => {}
            #[cfg(feature = "serial")]
            (Self::Rtu(gap), length, now) => gap.after_write(length, now),
        }
    }
}
