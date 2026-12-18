//! Visual tokens shared by every view: colors, spacing and text styles, named by role.

#![allow(clippy::disallowed_types, reason = "the module that defines the visual tokens")]

use ratatui::style::{Color, Modifier, Style};

/// Cells between a box's border and its content.
pub const CONTENT_INSET: u16 = 2;
/// Cells between a box corner and the labels in its border (tabs, hints, counts).
pub const LABEL_INSET: u16 = 2;
/// Blanks on each side of a border label, between its text and the border line.
pub const LABEL_PADDING: u16 = 1;
/// Cells between neighboring labels: tabs in a border, controls in a row.
pub const LABEL_GAP: u16 = 1;
/// Cells between groups of labels in one row, such as the transport and mode controls.
pub const GROUP_GAP: u16 = 3;
/// Cells between side-by-side items: key hints, a title and what backs it up.
pub const GAP: u16 = 2;
/// Blank rows between the stacked parts of a view, and around them where it keeps a margin.
pub const SPACING: u16 = 1;
/// Cells between a popup's border and its text, on each side.
pub const POPUP_PADDING: u16 = 1;

/// Terminal foreground: the one color of text, whatever its identity.
const TEXT: Color = Color::Reset;
/// Non-text structure only: terminal themes may make it too dim to read text in.
const STRUCTURE: Color = Color::DarkGray;
/// What may need the user; a palette color, so it follows the terminal's theme.
///
/// Yellow rather than red: nothing it marks stops the app. Never for text, which yellow
/// makes hard to read on light themes.
const ATTENTION: Color = Color::Yellow;

/// One style per identity of what is drawn; every element takes one, so none inherits the
/// cell under it.
#[derive(Debug, Clone, Copy)]
pub struct Theme {
    accent: Color,
}

/// An accent taken from outside the palette index the config names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Accent {
    Rgb(u8, u8, u8),
    /// An entry of the terminal's 256-color palette.
    Indexed(u8),
}

impl Theme {
    /// The cover's accent while `ui.cover_accent` is on and the cover has one, else `ui.accent`
    /// for a background `dark` or light.
    pub fn for_frame(ui: &config::UiConfig, cover: Option<Accent>, dark: bool) -> Self {
        let accent = match cover.filter(|_| ui.cover_accent) {
            Some(Accent::Rgb(r, g, b)) => Color::Rgb(r, g, b),
            Some(Accent::Indexed(index)) => Color::Indexed(index),
            None => Color::Indexed(ui.accent(dark)),
        };
        Self { accent }
    }

    /// `accent` is a palette index.
    pub fn new(accent: u8) -> Self {
        Self { accent: Color::Indexed(accent) }
    }

    /// Anything read: content, labels, messages.
    pub fn text(self) -> Style {
        Style::new().fg(TEXT)
    }

    /// A list entry playing now.
    pub fn current(self) -> Style {
        Style::new().fg(self.accent).add_modifier(Modifier::BOLD)
    }

    /// The sign of a track row marked for a command on several rows, such as adding to a
    /// playlist; the row keeps its own style, which says whether it plays or is queued.
    pub fn marked(self) -> Style {
        Style::new().fg(self.accent)
    }

    /// The gutter mark of a list entry queued to play next, ahead of the play order.
    pub fn queued(self) -> Style {
        Style::new().fg(TEXT)
    }

    /// What backs up the text next to it.
    pub fn detail(self) -> Style {
        Style::new().fg(TEXT).add_modifier(Modifier::DIM)
    }

    /// What may need the user: the signs around a track row's mark, the border of a notice
    /// that reports a refusal or a problem.
    pub fn attention(self) -> Style {
        Style::new().fg(ATTENTION)
    }

    /// A key spelling, wherever it is shown.
    pub fn key(self) -> Style {
        Style::new().fg(self.accent)
    }

    pub fn setting_value(self) -> Style {
        Style::new().fg(self.accent)
    }

    /// The title of the current track: the one line in its details the eye lands on first.
    pub fn title(self) -> Style {
        Style::new().fg(self.accent).add_modifier(Modifier::BOLD)
    }

    /// The measured part of a meter: the played part of the progress bar, the volume bar's
    /// level, spectrum bars.
    pub fn meter(self) -> Style {
        Style::new().fg(self.accent)
    }

    /// The rest of a meter: what a bar has yet to fill, the floor of a silent band.
    pub fn meter_track(self) -> Style {
        Style::new().fg(STRUCTURE)
    }

    /// The marker a spectrum band's recent peak leaves above its bar.
    pub fn meter_peak(self) -> Style {
        Style::new().fg(TEXT)
    }

    /// Titles of overlays and of sections within them, and a page's list sections.
    pub fn heading(self) -> Style {
        Style::new().fg(self.accent).add_modifier(Modifier::BOLD)
    }

    /// Borders of the page box and the card.
    pub fn border(self) -> Style {
        Style::new().fg(STRUCTURE)
    }

    /// Border of an input box while it holds keyboard focus.
    pub fn focused_border(self) -> Style {
        Style::new().fg(self.accent)
    }

    /// The line between two table columns.
    pub fn divider(self) -> Style {
        Style::new().fg(STRUCTURE)
    }

    /// A table's column names, on a band that sets them apart from the rows below.
    pub fn table_header(self) -> Style {
        Style::new().fg(TEXT).bg(STRUCTURE)
    }

    /// The line between two column names, on the header band.
    pub fn header_divider(self) -> Style {
        self.table_header().add_modifier(Modifier::DIM)
    }

    /// Borders of a window drawn over the page: overlays, notices.
    pub fn popup_border(self) -> Style {
        Style::new().fg(self.accent)
    }

    /// Where the user is, or what is on: the active tab, the current page's help section, a
    /// control that is on (play, shuffle, repeat, favorite).
    ///
    /// Reversed rather than a fixed foreground, so the text takes the terminal's background.
    pub fn selected(self) -> Style {
        Style::new().fg(self.accent).add_modifier(Modifier::BOLD | Modifier::REVERSED)
    }

    /// A clickable element under the pointer.
    pub fn hover(self) -> Style {
        Style::new().fg(TEXT).add_modifier(Modifier::REVERSED)
    }

    /// A control that is on, under the pointer: hovered, and bold as `selected` is.
    pub fn selected_hover(self) -> Style {
        self.hover().add_modifier(Modifier::BOLD)
    }

    /// The cell under a text input's cursor; the terminal's own cursor stays hidden.
    pub fn cursor(self) -> Style {
        Style::new().fg(TEXT).add_modifier(Modifier::REVERSED)
    }
}
