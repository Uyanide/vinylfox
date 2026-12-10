use crate::ui::strings;

/// The views, each switched to by its own key; Play has no frame and no card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Play,
    Queue,
    Search,
    Playlists,
    Local,
}

impl Page {
    /// In tab order.
    pub const ALL: [Self; 5] =
        [Self::Play, Self::Queue, Self::Search, Self::Playlists, Self::Local];

    pub fn label(self) -> &'static str {
        strings::page_label(self)
    }
}
