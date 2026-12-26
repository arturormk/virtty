//! Receiving mouse events from the terminal.

use std::io::{self, Write};

/// Clicks and the wheel (1000), in the format without a size limit (1006). Crossterm's own
/// `EnableMouseCapture` also asks for every movement, and such a flood can hold up key
/// presses that come after it.
const ON: &str = "\x1b[?1000h\x1b[?1006h";
const OFF: &str = "\x1b[?1006l\x1b[?1000l";

pub fn on() -> io::Result<()> {
    send(ON)
}

pub fn off() -> io::Result<()> {
    send(OFF)
}

fn send(sequence: &str) -> io::Result<()> {
    let mut stdout = io::stdout();
    stdout.write_all(sequence.as_bytes())?;
    stdout.flush()
}

/// Receives mouse events for as long as it exists, and lets go also when virtty panics.
pub struct Mouse;

impl Mouse {
    pub fn capture() -> io::Result<Self> {
        on()?;
        Ok(Self)
    }
}

impl Drop for Mouse {
    fn drop(&mut self) {
        let _ = off();
    }
}
