// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! What the server hears of the turns and when, and what it must do

use core::mem;
use core::time::Duration;

use super::turns::{write_register, Other, Request, Turn, OURS};
use crate::app::types::Indexed;
use crate::server::{Harness, Registers, Server, UnitOne};
use crate::test_support::{rtu, CHAR_TIME_AT_9600, READ_REGISTER, T3_5_AT_9600};

/// The shortest silence that ends a frame which broke off
pub(super) const SILENCE: Duration = Duration::from_millis(50);

/// How long the master waits for a device that's gone
pub(super) const TIMEOUT: Duration = Duration::from_millis(200);

/// How the line's bytes reach the server
#[derive(Clone, Copy, Debug)]
pub(super) enum Reads {
    /// a frame at a time
    Frames,
    /// a byte at a time, as fast as they are sent
    Bytes,
    /// up to this many bytes at the end of a frame, or all of it, one gap later: with the start of the
    /// next frame, unless the server has to reply first
    Torn(usize),
}

/// Bytes on the line, which end with a frame's end or break off
struct Heard {
    bytes: Vec<u8>,
    /// what the server replies, one after the other
    replies: Vec<Vec<u8>>,
    /// they hold two requests that the server reads together. It reads nothing while a reply waits
    together: bool,
    /// how long the line is quiet after them, if it isn't the usual gap
    quiet: Option<Duration>,
}

/// What the server hears, and what it must write to its registers
#[derive(Default)]
struct Script {
    heard: Vec<Heard>,
    written: Vec<Indexed<u16>>,
}

impl Script {
    fn turn(&mut self, turn: &Turn) {
        match turn {
            Turn::Ours(requests) => self.ours(requests),
            Turn::BrokenOff(length) => {
                let request = write_register(OURS, 0x10, 0xDEAD);
                self.others(&request[..*length], Some(SILENCE));
            }
            Turn::Other(other) => self.other(other),
        }
    }

    fn ours(&mut self, requests: &[Request]) {
        let (mut bytes, mut replies) = (vec![], vec![]);
        for request in requests {
            match request {
                Request::Write(x) => {
                    let write = write_register(OURS, x.index, x.value);
                    bytes.extend(&write);
                    replies.push(write);
                    self.written.push(*x);
                }
                Request::Broadcast(x) => {
                    bytes.extend(write_register(0, x.index, x.value));
                    self.written.push(*x);
                }
                Request::Refused => {
                    bytes.extend(rtu(OURS, &READ_REGISTER));
                    replies.push(rtu(OURS, &[0x83, 0x01]));
                }
            }
        }
        self.heard.push(Heard {
            bytes,
            replies,
            together: requests.len() > 1,
            quiet: None,
        });
    }

    fn other(&mut self, other: &Other) {
        if other.again {
            self.others(&other.request, None);
        }
        self.others(&other.request, other.moves_on.map(|_| TIMEOUT));
        if let Some(request) = other.moves_on {
            self.ours(&[request]);
        }
        if let Some(answer) = &other.answer {
            if let Some(length) = other.breaks_off {
                let length = length.min(answer.len().saturating_sub(1));
                self.others(&answer[..length], Some(SILENCE));
            }
            self.others(answer, None);
        }
    }

    /// Bytes that the server has nothing to do with
    fn others(&mut self, bytes: &[u8], quiet: Option<Duration>) {
        self.heard.push(Heard {
            bytes: bytes.to_vec(),
            replies: vec![],
            together: false,
            quiet,
        });
    }
}

/// Run a server on the line that `turns` make, whose frames are `gap` apart, and check that it does
/// what the master asked of it, and nothing else
pub(super) fn check(turns: &[Turn], reads: Reads, gap: Duration) {
    let mut script = Script::default();
    turns.iter().for_each(|turn| script.turn(turn));
    let mut registers = Registers::default();
    let mut harness = Harness::new(Server::rtu(9600), UnitOne(&mut registers));
    // the end of a frame that arrives with the next
    let mut late = Vec::new();
    for heard in script.heard {
        let before = mem::take(&mut late);
        match reads {
            // both fit in one read once the server read the frame before them
            _ if heard.together => {
                harness.send(&before);
                harness.send(&heard.bytes);
            }
            Reads::Bytes => {
                for byte in &heard.bytes {
                    harness.advance(CHAR_TIME_AT_9600);
                    harness.send(&[*byte]);
                }
            }
            Reads::Torn(at) if heard.quiet.is_none() => {
                let first = heard.bytes.len().saturating_sub(at);
                harness.send(&[&before, &heard.bytes[..first]].concat());
                late = heard.bytes[first..].to_vec();
                if !heard.replies.is_empty() {
                    harness.advance(gap);
                    harness.send(&mem::take(&mut late));
                }
            }
            Reads::Frames | Reads::Torn(_) => harness.send(&[before, heard.bytes].concat()),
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
    assert_eq!(registers.written, script.written);
}

/// The server writes `reply` once the line was quiet for t3.5, and then it's on the line
fn check_reply(harness: &mut Harness<UnitOne<'_>>, reply: &[u8]) {
    const INSTANT: Duration = Duration::from_nanos(1);
    harness.advance(T3_5_AT_9600.saturating_sub(INSTANT));
    // it's polled too early as well
    harness.send(&[]);
    assert_eq!(harness.take_written(), []);
    harness.advance(INSTANT);
    assert_eq!(harness.take_written(), reply);
    harness.advance(CHAR_TIME_AT_9600.saturating_mul(reply.len().try_into().unwrap()));
}
