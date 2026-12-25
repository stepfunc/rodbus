// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! What the server hears of the turns and when, and what it must do

use core::mem;
use core::time::Duration;

use super::turns::{write_register, Other, Turn, Write, OURS};
use crate::app::types::Indexed;
use crate::server::{Harness, Registers, Server, UnitOne};
use crate::test_support::{CHAR_TIME_AT_9600, T3_5_AT_9600};

/// The shortest silence that ends a frame which broke off
const SILENCE: Duration = Duration::from_millis(50);

/// How long the master waits for a device that's gone
pub(super) const TIMEOUT: Duration = Duration::from_millis(200);

/// How the line's bytes reach the server
#[derive(Clone, Copy, Debug)]
pub(super) enum Reads {
    /// a frame at a time
    Frames,
    /// a byte at a time, as fast as they are sent
    Bytes,
    /// up to this many bytes at the end of a frame, or all of it, with the start of the next, if the
    /// server has nothing to write in between
    Torn(usize),
}

/// Bytes on the line, which end with a frame's end or break off
struct Heard {
    bytes: Vec<u8>,
    /// what the server replies, one after the other
    replies: Vec<Vec<u8>>,
    /// how long the line is quiet after them, if it isn't the usual gap
    quiet: Option<Duration>,
}

/// What the server hears, and the values it must write
#[derive(Default)]
struct Script {
    heard: Vec<Heard>,
    written: Vec<u16>,
}

impl Script {
    fn new(turns: &[Turn]) -> Self {
        let mut script = Self::default();
        for turn in turns {
            script.turn(turn);
        }
        script
    }

    fn turn(&mut self, turn: &Turn) {
        match turn {
            Turn::Write(write) => self.write(*write),
            Turn::Together(first, second) => {
                self.write(*first);
                self.write(Write::Ours(*second));
                let second = self.heard.pop().unwrap();
                let first = self.heard.last_mut().unwrap();
                first.bytes.extend(second.bytes);
                first.replies.extend(second.replies);
            }
            Turn::BrokenOff(length) => {
                let request = write_register(OURS, 0x10, 0xDEAD);
                self.hear(&request[..*length], Some(SILENCE));
            }
            Turn::Other(other) => self.other(other),
        }
    }

    fn write(&mut self, write: Write) {
        let (unit, value) = match write {
            Write::Ours(value) => (OURS, value),
            Write::Broadcast(value) => (0, value),
        };
        let request = write_register(unit, 0x10, value);
        self.hear(&request, None);
        self.written.push(value);
        if unit == OURS {
            self.heard.last_mut().unwrap().replies.push(request);
        }
    }

    fn other(&mut self, other: &Other) {
        if other.again {
            self.hear(&other.request, None);
        }
        self.hear(&other.request, other.moves_on.map(|_| TIMEOUT));
        if let Some(write) = other.moves_on {
            self.write(write);
        }
        if let Some(answer) = &other.answer {
            if other.stutters {
                self.hear(&answer[..1], Some(SILENCE));
            }
            self.hear(answer, None);
        }
    }

    fn hear(&mut self, bytes: &[u8], quiet: Option<Duration>) {
        self.heard.push(Heard {
            bytes: bytes.to_vec(),
            replies: vec![],
            quiet,
        });
    }
}

/// Run a server on the line that `turns` make, whose frames are `gap` apart, and check that it does
/// what the master asked of it, and nothing else
pub(super) fn check(turns: &[Turn], reads: Reads, gap: Duration) {
    let script = Script::new(turns);
    let mut registers = Registers::default();
    let mut harness = Harness::new(Server::rtu(9600), UnitOne(&mut registers));
    // the end of a frame that arrives with the next
    let mut late = Vec::new();
    for heard in script.heard {
        let mut before = mem::take(&mut late);
        match reads {
            Reads::Torn(at) if heard.replies.is_empty() && heard.quiet.is_none() => {
                let whole = heard.bytes.len().saturating_sub(at);
                before.extend(&heard.bytes[..whole]);
                harness.send(&before);
                late = heard.bytes[whole..].to_vec();
            }
            Reads::Bytes if heard.replies.len() < 2 => {
                for byte in &heard.bytes {
                    harness.advance(CHAR_TIME_AT_9600);
                    harness.send(&[*byte]);
                }
            }
            // the server reads nothing while the first reply waits, so both requests have to fit in one
            // read, which they do once it read the frame before them
            _ if heard.replies.len() > 1 => {
                harness.send(&before);
                harness.send(&heard.bytes);
            }
            _ => {
                before.extend(heard.bytes);
                harness.send(&before);
            }
        }
        for reply in heard.replies {
            check_reply(&mut harness, &reply);
        }
        harness.advance(heard.quiet.unwrap_or(gap));
    }
    harness.send(&late);
    harness.advance(TIMEOUT);
    assert_eq!(harness.take_written(), []);
    drop(harness);
    let written = script.written.into_iter().map(|x| Indexed::new(0x10, x));
    assert_eq!(registers.written, written.collect::<Vec<_>>());
}

/// The server writes `reply` once the line was quiet for t3.5, and then it's on the line
fn check_reply(harness: &mut Harness<UnitOne<'_>>, reply: &[u8]) {
    const INSTANT: Duration = Duration::from_nanos(1);
    harness.advance(T3_5_AT_9600.saturating_sub(INSTANT));
    assert_eq!(harness.take_written(), []);
    harness.advance(INSTANT);
    assert_eq!(harness.take_written(), reply);
    harness.advance(CHAR_TIME_AT_9600.saturating_mul(reply.len().try_into().unwrap()));
}
