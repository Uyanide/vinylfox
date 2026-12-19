//! Windows over the page: the help, the filter dialog and the small dialogs. While one is
//! open, only its own keys, list keys and `Esc` act, and only what it draws takes the pointer.

mod add_to;
mod confirm;
mod lyrics;
pub use lyrics::Picker;
mod prompt;
mod relink;
mod window;

pub use add_to::AddTo;
pub use confirm::Confirm;
pub use prompt::{Naming, Prompt};
pub use relink::Relink;
#[cfg(test)]
pub use window::OVERLAY_MARGIN;
pub use window::{
    PANE_GAP, body_limit, content_window, footer_at, hinted_window, page_window, right_pane,
    top_line, window,
};

use crate::action::Command;
use crate::views::filter::FilterDialog;
use crate::views::help::Help;

pub enum Overlay {
    Lyrics(Box<Picker>),
    Settings(super::settings::Settings),
    Help(Help),
    Filter(FilterDialog),
    Prompt(Prompt),
    Confirm(Confirm),
    Relink(Relink),
    AddTo(AddTo),
}

/// What a key did while an overlay is open.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Save(config::Setting, config::Value),
    ListDevices,
    ReloadLyrics,
    Close,
    Redraw,
    Ignored,
    /// Closes the overlay and runs the command.
    Run(Command),
    /// Runs the command and leaves the overlay open: what the command did decides.
    Submit(Command),
    /// Closes the overlay; the page takes the relink target of lost track `lost` from its
    /// cursor.
    PickTarget(i64),
}
