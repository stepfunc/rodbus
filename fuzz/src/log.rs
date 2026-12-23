// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! A subscriber that formats everything a session logs, and discards it, so the fuzzer runs the code
//! that turns what a peer sent into text

use std::fmt::{self, Debug, Write};
use std::sync::Once;

use arbitrary::Arbitrary;
use rodbus_core::decode::{AppDecodeLevel, DecodeLevel, FrameDecodeLevel, PhysDecodeLevel};
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::subscriber::set_global_default;
use tracing::{Event, Metadata, Subscriber};

/// What a session logs: everything, or as much as the fuzzer says
#[derive(Arbitrary, Debug)]
pub(crate) enum Level {
    Everything,
    Some {
        application: u8,
        frame: u8,
        physical: u8,
    },
}

/// Format what is logged from now on, and return the session's decode level
pub(crate) fn install(level: &Level) -> DecodeLevel {
    static INSTALL: Once = Once::new();
    INSTALL.call_once(|| set_global_default(Discard).expect("no other subscriber"));
    let (application, frame, physical) = match level {
        Level::Everything => (2, 2, 2),
        Level::Some {
            application,
            frame,
            physical,
        } => (*application, *frame, *physical),
    };
    use {AppDecodeLevel as App, FrameDecodeLevel as Frame, PhysDecodeLevel as Phys};
    DecodeLevel::new(
        [App::Nothing, App::Header, App::Values][usize::from(application % 3)],
        [Frame::Nothing, Frame::Header, Frame::Payload][usize::from(frame % 3)],
        [Phys::Nothing, Phys::Length, Phys::Data][usize::from(physical % 3)],
    )
}

struct Discard;

/// Formats each field into nothing
struct Sink;

impl Write for Sink {
    fn write_str(&mut self, _: &str) -> fmt::Result {
        Ok(())
    }
}

impl Visit for Sink {
    fn record_debug(&mut self, _: &Field, value: &dyn Debug) {
        write!(self, "{value:?}").expect("a value failed to format");
    }
}

impl Subscriber for Discard {
    fn enabled(&self, _: &Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, span: &Attributes<'_>) -> Id {
        span.record(&mut Sink);
        Id::from_u64(1)
    }

    fn record(&self, _: &Id, values: &Record<'_>) {
        values.record(&mut Sink);
    }

    fn record_follows_from(&self, _: &Id, _: &Id) {}

    fn event(&self, event: &Event<'_>) {
        event.record(&mut Sink);
    }

    fn enter(&self, _: &Id) {}

    fn exit(&self, _: &Id) {}
}
