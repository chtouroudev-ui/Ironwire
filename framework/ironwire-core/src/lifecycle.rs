//! What a connection does next.

use crate::{impossible, raw};

/// Where a connection is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Reading requests and answering them, in order.
    Open,
    /// The last answer is queued: send it, read and answer nothing more.
    Closing,
    /// Writing has stopped: drop what the client sends until it hangs up.
    Draining,
    /// Closed.
    Done,
}

/// What the server saw.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// The buffer starts with a complete request.
    Complete { close: bool },
    /// Only part of a request.
    Partial { full: bool },
    /// A request that cannot be read.
    Invalid,
    /// The client sent its last byte.
    Eof,
    /// Everything queued was sent.
    Flushed,
    /// The time limit passed.
    Idle,
}

/// What to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Answer the request at the start of the buffer, and maybe close after.
    Answer { close: bool },
    /// Read more bytes.
    Read,
    /// Answer 413 and close.
    TooLarge,
    /// Answer 400 and close.
    BadRequest,
    /// Nothing until the next event.
    Wait,
    /// Stop writing (half close).
    Shutdown,
    /// Read and drop what the client sends.
    Drain,
    /// Close the connection.
    Close,
}

/// The state of one connection: its phase, and how many requests it carried.
///
/// The rules of the machine are theorems (`crates/lifecycle/proofs`): an
/// answer only for a complete request on an open connection, nothing read or
/// answered once the last answer is queued, the time limit always ends it,
/// and at most 1,000 requests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lifecycle {
    phase: Phase,
    served: usize,
}

impl Default for Lifecycle {
    fn default() -> Lifecycle {
        Lifecycle::new()
    }
}

impl Lifecycle {
    /// A connection that was just accepted.
    pub fn new() -> Lifecycle {
        Lifecycle { phase: Phase::Open, served: 0 }
    }

    pub fn phase(&self) -> Phase {
        self.phase
    }

    /// How many requests it was told to answer.
    pub fn served(&self) -> usize {
        self.served
    }

    /// Moves on, and says what to do about `event`.
    pub fn on(&mut self, event: Event) -> Action {
        let phase = match self.phase {
            Phase::Open => 0,
            Phase::Closing => 1,
            Phase::Draining => 2,
            Phase::Done => 3,
        };
        let (kind, flag) = match event {
            Event::Complete { close } => (0, close),
            Event::Partial { full } => (1, full),
            Event::Invalid => (2, false),
            Event::Eof => (3, false),
            Event::Flushed => (4, false),
            Event::Idle => (5, false),
        };
        crate::checked();
        // SAFETY: it only takes numbers.
        let answer = unsafe { raw::ironwire_lifecycle(phase, self.served, kind, flag) };
        let action = match answer.status {
            0 => Action::Answer { close: answer.a == 1 },
            1 => Action::Read,
            2 => Action::TooLarge,
            3 => Action::BadRequest,
            4 => Action::Wait,
            5 => Action::Shutdown,
            6 => Action::Drain,
            7 => Action::Close,
            _ => impossible("lifecycle", &answer),
        };
        self.phase = match answer.b {
            0 => Phase::Open,
            1 => Phase::Closing,
            2 => Phase::Draining,
            3 => Phase::Done,
            _ => impossible("lifecycle", &answer),
        };
        self.served = answer.c;
        action
    }
}
