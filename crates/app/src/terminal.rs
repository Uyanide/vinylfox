pub mod output;
pub mod probe;

use std::cell::RefCell;
use std::io::{self, Write};
use std::rc::Rc;
use std::sync::mpsc::Sender;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use crossterm::cursor::{Hide, MoveTo, Show};
use crossterm::event::{
    DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
};
use crossterm::terminal::{
    BeginSynchronizedUpdate, EndSynchronizedUpdate, EnterAlternateScreen, LeaveAlternateScreen,
    disable_raw_mode, enable_raw_mode,
};
use crossterm::{execute, queue};
use ratatui::backend::CrosstermBackend;
use ratatui::buffer::{Buffer, Cell, CellDiffOption, CellWidth};
use ratatui::layout::Position;
use ratatui::{Frame, Terminal};

use crate::consts::APP_NAME;
use crate::event::{AppEvent, FrontId};
use crate::terminal::output::Output;
use crate::worker::Worker;

/// How long the process waits for the terminal to take its normal state back. A slow one first
/// reads the frame being written; one that reads nothing is left as it is.
pub const RESTORE_TIMEOUT: Duration = Duration::from_secs(2);

/// Who the terminal belongs to.
#[derive(Clone, Copy, PartialEq)]
enum Owner {
    Shell,
    /// Raw mode and the alternate screen are on.
    App,
    /// On its way back to the shell.
    Restoring,
}

static OWNER: Mutex<Owner> = Mutex::new(Owner::Shell);
static RESTORED: Condvar = Condvar::new();

/// Never held while writing, so asking who owns the terminal does not wait for it.
fn owner() -> MutexGuard<'static, Owner> {
    OWNER.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Starts returning the terminal to its normal state; safe to call any number of times.
///
/// A thread of its own does it, as the terminal may not be reading; `await_restored` waits.
pub fn restore() {
    {
        let mut owner = owner();
        if *owner != Owner::App {
            return;
        }
        *owner = Owner::Restoring;
    }
    if let Err(err) = std::thread::Builder::new().name("restore".into()).spawn(write_restore) {
        tracing::warn!("cannot restore the terminal in the background: {err}");
        write_restore();
    }
}

/// Errors are ignored: after a hangup the terminal may already be gone.
///
/// Raw mode ends last: before, the terminal would echo mouse reports and translate newlines
/// in the frame still being written.
fn write_restore() {
    // Waits for the frame being written to end.
    let mut stdout = io::stdout().lock();
    let _ = execute!(
        stdout,
        EndSynchronizedUpdate,
        DisableMouseCapture,
        DisableBracketedPaste,
        LeaveAlternateScreen,
        Show
    );
    let _ = disable_raw_mode();
    drop(stdout);
    *owner() = Owner::Shell;
    RESTORED.notify_all();
}

/// Waits until a started `restore` is done, at most until `deadline`; returns whether it is.
///
/// Past the deadline it ends raw mode itself, which needs no reading terminal.
pub fn await_restored(deadline: Instant) -> bool {
    let timeout = deadline.saturating_duration_since(Instant::now());
    let (owner, _) = RESTORED
        .wait_timeout_while(owner(), timeout, |owner| *owner == Owner::Restoring)
        .unwrap_or_else(PoisonError::into_inner);
    let restored = *owner != Owner::Restoring;
    drop(owner);
    if !restored {
        let _ = disable_raw_mode();
    }
    restored
}

/// Takes over the terminal; marked so once raw mode is on, so a later failure is undone and a
/// failed start (no tty) writes nothing to stdout.
pub fn enter() -> Result<()> {
    enable_raw_mode().context("cannot set up the terminal")?;
    *owner() = Owner::App;
    // Without bracketed paste, pasted text arrives as keys and fires their actions.
    // Mouse capture reports motion too, which hover needs.
    execute!(io::stdout(), EnterAlternateScreen, Hide, EnableBracketedPaste, EnableMouseCapture)?;
    Ok(())
}

/// Writes a frame unless the terminal was handed back (a panic on another thread restores it
/// before the process ends).
fn write_frame(frame: &[u8]) -> io::Result<()> {
    // Held from the ownership check through the last write, so the restore cannot land
    // mid-frame.
    let mut stdout = io::stdout().lock();
    if *owner() != Owner::App {
        return Ok(());
    }
    stdout.write_all(frame)?;
    stdout.flush()
}

/// Collects a frame's bytes until it is complete.
#[derive(Clone, Default)]
struct Pending(Rc<RefCell<Vec<u8>>>);

impl Write for Pending {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.borrow_mut().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    /// The backend flushes several times a frame; `Screen::draw` sends the whole.
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Draws frames in memory and leaves writing them to the output thread.
pub struct Screen {
    tui: Terminal<CrosstermBackend<Pending>>,
    pending: Pending,
    /// The last frame, to compare the next one against.
    last: Option<Buffer>,
    output: Output,
}

impl Screen {
    /// After `enter`, and after everything else that writes to the terminal.
    pub fn start(front: FrontId, events: Sender<AppEvent>) -> Result<Self> {
        let pending = Pending::default();
        let tui = Terminal::new(CrosstermBackend::new(pending.clone()))?;
        Ok(Self { tui, pending, last: None, output: Output::spawn(front, write_frame, events)? })
    }

    /// Draws a frame, or returns false when the terminal is still reading the last one;
    /// `FrontEvent::Output` tells when to try again.
    ///
    /// A wide character drawn over the left half of another makes the terminal blank that one's
    /// right half, which both buffers hold alike, so ratatui never repaints it.
    ///
    /// [issue: ratatui/ratatui#2933, open; drop this once a release fixes it]
    ///
    /// `render` returns the cell text is typed at, if any. Terminals open the IME window at
    /// their cursor even while it is hidden, so every frame ends with the cursor there.
    ///
    /// The synchronized update hides the places the cursor passes while drawing.
    pub fn draw(
        &mut self,
        repaint: bool,
        render: impl FnOnce(&mut Frame) -> Option<Position>,
    ) -> Result<bool> {
        if !self.output.ready() {
            return Ok(false);
        }
        let Self { tui, pending, last, output } = self;
        if repaint {
            // Fullscreen resize clears both the screen and the diff baseline. Terminal::clear
            // queries the cursor position, racing the input thread for the reply.
            let size = tui.size()?;
            tui.resize(ratatui::layout::Rect::new(0, 0, size.width, size.height))?;
            *last = None;
        }
        let mut caret = None;
        let completed = tui.try_draw(|frame| -> io::Result<()> {
            caret = render(frame);
            if let Some(last) = last.as_ref() {
                rewrite_orphans(last, frame.buffer_mut());
            }
            if caret.is_some() {
                queue!(pending, BeginSynchronizedUpdate)?;
            }
            Ok(())
        })?;
        if let Some(Position { x, y }) = caret {
            queue!(pending, MoveTo(x, y), EndSynchronizedUpdate)?;
        }
        *last = Some(completed.buffer.clone());
        output.send(pending.0.take());
        Ok(true)
    }

    /// Lets the output thread end after the frame it is writing.
    pub fn close(self) -> Worker {
        self.output.close()
    }
}

/// Marks for rewriting every cell where `prev` had the right half of a wide character whose
/// left half `next` covers with another wide character or with an image.
///
/// Under an image the left half is only erased (sixel and iTerm2 clear their area with ECH),
/// and Windows Terminal then keeps the right half's background.
fn rewrite_orphans(prev: &Buffer, next: &mut Buffer) {
    if prev.area != next.area {
        return;
    }
    let row = usize::from(next.area.width).max(1);
    for (prev, next) in prev.content.chunks(row).zip(next.content.chunks_mut(row)) {
        let mut i = 0;
        while i < next.len() {
            let covered = (i + usize::from(next[i].cell_width()).max(1)).min(next.len());
            // Where the old characters starting under the new cell's right half end; an image
            // cell prints no character, so one starting under it counts too.
            let from = if image(&next[i]) { i } else { i + 1 };
            let old_end = (from..covered)
                .zip(&prev[from..covered])
                .map(|(at, cell)| at + usize::from(cell.cell_width()))
                .max()
                .unwrap_or(covered)
                .min(next.len());
            for orphan in next.get_mut(covered..old_end).into_iter().flatten() {
                if !image(orphan) {
                    orphan.diff_option = CellDiffOption::AlwaysUpdate;
                }
            }
            i = covered;
        }
    }
}

/// A cell an over-grid image owns: ratatui-image writes its sequence into the first cell
/// (forced to width 1) and skips the rest.
fn image(cell: &Cell) -> bool {
    matches!(cell.diff_option, CellDiffOption::Skip | CellDiffOption::ForcedWidth(_))
}

/// Writes a line to stderr; never panics when the terminal is gone.
pub fn report(message: &str) {
    let _ = writeln!(io::stderr(), "{APP_NAME}: {message}");
}

#[cfg(test)]
mod tests {
    use ratatui::layout::Rect;
    use ratatui::style::Style;

    use super::*;

    #[test]
    fn rewrites_the_half_a_shifted_wide_character_leaves() {
        let area = Rect::new(0, 0, 4, 1);
        let mut prev = Buffer::empty(area);
        prev.set_string(1, 0, "队", Style::new().reversed());
        let mut next = Buffer::empty(area);
        next.set_string(0, 0, "地", Style::new());
        rewrite_orphans(&prev, &mut next);
        let marked: Vec<_> = next.content.iter().map(|cell| cell.diff_option).collect();
        let always = CellDiffOption::AlwaysUpdate;
        let none = CellDiffOption::None;
        assert_eq!(marked, [none, none, always, none]);
    }

    #[test]
    fn rewrites_the_half_an_image_edge_leaves() {
        let area = Rect::new(0, 0, 4, 1);
        let mut prev = Buffer::empty(area);
        prev.set_string(1, 0, "队", Style::new().reversed());
        let mut next = Buffer::empty(area);
        next[(0, 0)].set_diff_option(CellDiffOption::ForcedWidth(1.try_into().unwrap()));
        next[(1, 0)].set_diff_option(CellDiffOption::Skip);
        rewrite_orphans(&prev, &mut next);
        let marked: Vec<_> = next.content.iter().map(|cell| cell.diff_option).collect();
        assert_eq!(marked[2..], [CellDiffOption::AlwaysUpdate, CellDiffOption::None]);
    }
}
