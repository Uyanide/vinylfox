use ratatui::style::{Color, Modifier, Style};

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

    pub fn border(self) -> Style {
        Style::new().fg(Color::DarkGray)
    }

    pub fn dim(self) -> Style {
        Style::new().fg(Color::DarkGray)
    }
}
