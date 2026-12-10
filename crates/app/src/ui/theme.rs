//! Visual tokens shared by every view: colors, spacing and text styles, named by role.

use ratatui::style::{Color, Modifier, Style};

/// Cells between a box's border and its content.
pub const CONTENT_INSET: u16 = 2;
/// Cells between a box corner and the labels in its border (tabs, hints, counts).
pub const LABEL_INSET: u16 = 2;
/// Blanks on each side of a border label, between its text and the border line.
pub const LABEL_PADDING: u16 = 1;
/// Cells of border line between neighboring labels.
pub const LABEL_GAP: u16 = 1;
/// Cells between side-by-side items: table columns, key hints.
pub const GAP: u16 = 2;
/// Cells between a popup's border and its text, on each side.
pub const POPUP_PADDING: u16 = 1;

/// Colors come from the terminal palette, so the terminal's theme decides how they look.
#[derive(Debug, Clone, Copy)]
pub struct Theme {
    accent: Color,
}

impl Theme {
    /// `accent` is a palette index.
    pub fn new(accent: u8) -> Self {
        Self { accent: Color::Indexed(accent) }
    }

    pub fn accent(self) -> Style {
        Style::new().fg(self.accent)
    }

    /// The active tab and other selected labels: the accent as background.
    ///
    /// Reversed rather than a fixed foreground, so the text takes the terminal's background.
    pub fn highlight(self) -> Style {
        Style::new().fg(self.accent).add_modifier(Modifier::BOLD | Modifier::REVERSED)
    }

    /// The cell under a text input's cursor; the terminal's own cursor stays hidden.
    pub fn cursor(self) -> Style {
        Style::new().add_modifier(Modifier::REVERSED)
    }

    pub fn border(self) -> Style {
        Style::new().fg(Color::DarkGray)
    }

    pub fn dim(self) -> Style {
        Style::new().fg(Color::DarkGray)
    }
}
