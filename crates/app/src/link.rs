//! What the two halves of the app tell each other: the terminal half, which reads and writes a
//! terminal, and the core, which plays and draws.

use std::time::Duration;

use ratatui::layout::Size;
use ratatui_image::{FontSize, picker::ProtocolType};
use ui::{TerminalColors, colors::ColorDepth};

/// What the terminal half found out about its terminal, before any setting applies.
#[derive(Debug, Clone)]
pub struct TerminalInfo {
    pub graphics: ProtocolType,
    pub cell: FontSize,
    pub tmux: bool,
    pub colors: TerminalColors,
    pub depth: ColorDepth,
    pub size: Size,
    pub probe: Probe,
}

/// How the terminal was asked, for the log.
#[derive(Debug, Clone, Default)]
pub struct Probe {
    pub elapsed: Duration,
    pub retried: bool,
    /// The terminal did not tell its cell size.
    pub fallback: bool,
}

#[derive(Debug)]
pub enum ToCore {
    Input(ui::Input),
    /// The terminal resized, or its font changed; `cell` where its size is known.
    Resize {
        size: Size,
        cell: Option<FontSize>,
    },
    /// The terminal took the last frame. Only then may the next one follow: a queue of them
    /// would show the past on a slow terminal.
    Drawn,
    /// The terminal can no longer be read or written.
    Closed,
}
