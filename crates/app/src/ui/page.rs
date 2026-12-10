use crate::ui::keys::PAGE_KEYS;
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
    /// In tab and key order.
    pub const ALL: [Self; 5] =
        [Self::Play, Self::Queue, Self::Search, Self::Playlists, Self::Local];

    pub fn key(self) -> char {
        PAGE_KEYS[self as usize]
    }

    pub fn from_key(key: char) -> Option<Self> {
        Self::ALL.into_iter().find(|page| page.key() == key)
    }

    pub fn label(self) -> &'static str {
        strings::page_label(self)
    }
}
