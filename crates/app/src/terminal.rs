use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result};
use crossterm::cursor::{Hide, Show};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;

use crate::consts::APP_NAME;

pub type Tui = Terminal<CrosstermBackend<io::Stdout>>;

/// Set while the TUI owns the terminal (raw mode + alternate screen).
pub static ACTIVE: AtomicBool = AtomicBool::new(false);

/// Returns the terminal to its normal state; safe to call any number of times.
///
/// Errors are ignored: after a hangup the terminal may already be gone.
pub fn restore() {
    if ACTIVE.swap(false, Ordering::SeqCst) {
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), LeaveAlternateScreen, Show);
    }
}

/// Takes over the terminal; marked active once raw mode is on, so a later failure is
/// undone and a failed start (no tty) writes nothing to stdout.
pub fn enter() -> Result<Tui> {
    enable_raw_mode().context("cannot set up the terminal")?;
    ACTIVE.store(true, Ordering::SeqCst);
    execute!(io::stdout(), EnterAlternateScreen, Hide)?;
    Ok(Terminal::new(CrosstermBackend::new(io::stdout()))?)
}

/// Drops the TUI without letting ratatui print to a possibly closed stderr.
///
/// `Terminal::drop` retries showing the cursor and `eprintln!`s on failure, which panics
/// once the terminal is gone [code: ratatui-core-0.1.2/src/terminal.rs:479-483].
pub fn release(mut tui: Tui) {
    if tui.show_cursor().is_err() {
        std::mem::forget(tui);
    }
}

/// Writes a line to stderr; never panics when the terminal is gone.
pub fn report(message: &str) {
    let _ = writeln!(io::stderr(), "{APP_NAME}: {message}");
}
