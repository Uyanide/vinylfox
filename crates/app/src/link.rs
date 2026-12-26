//! What the two halves of the app tell each other: the terminal half, which reads and writes a
//! terminal, and the core, which plays and draws.

use std::time::Duration;

use ratatui::layout::Size;
use ratatui_image::{FontSize, picker::ProtocolType};
use serde::{Deserialize, Serialize};
use ui::{TerminalColors, colors::ColorDepth};

/// What the terminal half found out about its terminal, before any setting applies.
#[derive(Debug, Clone, Deserialize, Serialize)]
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
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct Probe {
    pub elapsed: Duration,
    pub retried: bool,
    /// The terminal did not tell its cell size.
    pub fallback: bool,
}

#[derive(Debug, Deserialize, Serialize)]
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

#[derive(Debug, Deserialize, Serialize)]
pub enum ToTerminal {
    /// A whole frame, acknowledged with `Drawn`. Sent as it is, not serialized.
    #[serde(skip)]
    Frame(Vec<u8>),
    /// The core starts anew and takes the terminal back; until then it stays as it is.
    Restarting,
    /// Hand the terminal back to the shell; the core still has things to save.
    Restore,
    /// The core let go of the terminal or ended, with what to tell the user of a failure.
    Done(Option<String>),
}
