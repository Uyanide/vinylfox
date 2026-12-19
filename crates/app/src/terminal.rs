pub mod probe;

use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};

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

pub type Tui = Terminal<CrosstermBackend<io::Stdout>>;

/// Set while the TUI owns the terminal (raw mode + alternate screen).
pub static ACTIVE: AtomicBool = AtomicBool::new(false);

/// Returns the terminal to its normal state; safe to call any number of times.
///
/// Errors are ignored: after a hangup the terminal may already be gone.
pub fn restore() {
    let mut stdout = io::stdout().lock();
    if ACTIVE.swap(false, Ordering::SeqCst) {
        let _ = disable_raw_mode();
        let _ = execute!(
            stdout,
            EndSynchronizedUpdate,
            DisableMouseCapture,
            DisableBracketedPaste,
            LeaveAlternateScreen,
            Show
        );
    }
}

/// Takes over the terminal; marked active once raw mode is on, so a later failure is
/// undone and a failed start (no tty) writes nothing to stdout.
pub fn enter() -> Result<Tui> {
    enable_raw_mode().context("cannot set up the terminal")?;
    ACTIVE.store(true, Ordering::SeqCst);
    // Without bracketed paste, pasted text arrives as keys and fires their actions.
    // Mouse capture reports motion too, which hover needs.
    execute!(io::stdout(), EnterAlternateScreen, Hide, EnableBracketedPaste, EnableMouseCapture)?;
    Ok(Terminal::new(CrosstermBackend::new(io::stdout()))?)
}

/// Draws a frame, then keeps it to compare the next one against; draws nothing once the
/// terminal was handed back (a panic on another thread restores it before the process ends).
///
/// A wide character drawn over the left half of another makes the terminal blank that one's
/// right half, which both buffers hold alike, so ratatui never repaints it.
///
/// [issue: ratatui/ratatui#2933, open; drop this once a release fixes it]
///
/// `render` returns the cell text is typed at, if any. Terminals open the IME window at their
/// cursor even while it is hidden, so every frame ends with the cursor there.
///
/// The synchronized update hides the places the cursor passes while drawing.
pub fn draw(
    tui: &mut Tui,
    last: &mut Option<Buffer>,
    repaint: bool,
    render: impl FnOnce(&mut Frame) -> Option<Position>,
) -> Result<()> {
    // Hold stdout from the ownership check through the last write so a panic on another
    // thread cannot restore the terminal mid-frame. The backend takes the same lock reentrantly.
    let mut stdout = io::stdout().lock();
    if !ACTIVE.load(Ordering::SeqCst) {
        return Ok(());
    }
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
            queue!(stdout, BeginSynchronizedUpdate)?;
        }
        Ok(())
    })?;
    if let Some(Position { x, y }) = caret {
        execute!(stdout, MoveTo(x, y), EndSynchronizedUpdate)?;
    }
    drop(stdout);
    *last = Some(completed.buffer.clone());
    Ok(())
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
