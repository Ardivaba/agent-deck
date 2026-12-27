//! A pane's console, read until nothing is left.
//!
//! alacritty_terminal 0.26 reads at most 64 KB of a program's output before it lets go of the terminal, and then waits to
//! be woken. On Windows the wake-up is only set by a read that finds nothing. So when more than 64 KB lay ready at once (an
//! agent drawing its whole conversation anew), nothing ever woke it again: the output piled up behind it, the program hung
//! in writing to its screen, using no time and answering nobody, until something was written to it. A click into the pane
//! did that, by telling it that it has the focus. On 27 December 2026 five agents stood still like this for hours.
//!
//! Here every read that brought something asks for one more turn. The turn after the last bytes finds nothing, and that is
//! the read that sets the wake-up. `tests/flood.rs` shows both.

use std::io::{self, Read};
use std::sync::Arc;

use alacritty_terminal::event::{OnResize, WindowSize};
use alacritty_terminal::tty::{ChildEvent, EventedPty, EventedReadWrite, PTY_READ_WRITE_TOKEN, Pty};
use polling::os::iocp::{CompletionPacket, PollerIocpExt};
use polling::{Event, PollMode, Poller};

pub struct Flowing {
    pty: Pty,
    /// Whom to ask for the next turn, and what for.
    turn: Option<(Arc<Poller>, Event)>,
}

impl Flowing {
    pub fn new(pty: Pty) -> Self {
        Self { pty, turn: None }
    }

    fn keep(&mut self, poll: &Arc<Poller>, interest: Event) {
        self.turn = interest.readable.then(|| (poll.clone(), Event::readable(PTY_READ_WRITE_TOKEN)));
    }
}

impl Read for Flowing {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let got = self.pty.reader().read(buf)?;
        if got > 0
            && let Some((poll, event)) = &self.turn
        {
            poll.post(CompletionPacket::new(*event))?;
        }
        Ok(got)
    }
}

impl EventedReadWrite for Flowing {
    type Reader = Self;
    type Writer = <Pty as EventedReadWrite>::Writer;

    unsafe fn register(&mut self, poll: &Arc<Poller>, interest: Event, mode: PollMode) -> io::Result<()> {
        self.keep(poll, interest);
        // SAFETY: the same promise, passed on: whoever registers this keeps it for as long as the poller has it.
        unsafe { self.pty.register(poll, interest, mode) }
    }

    fn reregister(&mut self, poll: &Arc<Poller>, interest: Event, mode: PollMode) -> io::Result<()> {
        self.keep(poll, interest);
        self.pty.reregister(poll, interest, mode)
    }

    fn deregister(&mut self, poll: &Arc<Poller>) -> io::Result<()> {
        self.turn = None;
        self.pty.deregister(poll)
    }

    fn reader(&mut self) -> &mut Self {
        self
    }

    fn writer(&mut self) -> &mut Self::Writer {
        self.pty.writer()
    }
}

impl EventedPty for Flowing {
    fn next_child_event(&mut self) -> Option<ChildEvent> {
        self.pty.next_child_event()
    }
}

impl OnResize for Flowing {
    fn on_resize(&mut self, size: WindowSize) {
        self.pty.on_resize(size);
    }
}
