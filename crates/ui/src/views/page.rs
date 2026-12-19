use super::{Outcome, Overlay};
use crate::views::strings;
use config::keys::{Action, Scope};

/// The views, each switched to by its own key; Play has no frame and no card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Play,
    Queue,
    Search,
    Playlists,
    Local,
    Discover,
}

impl Page {
    /// In tab order.
    pub const ALL: [Self; 6] =
        [Self::Play, Self::Queue, Self::Search, Self::Playlists, Self::Local, Self::Discover];

    pub fn label(self) -> &'static str {
        strings::page_label(self)
    }

    pub fn scope(self) -> Option<Scope> {
        match self {
            Page::Queue => Some(Scope::Queue),
            Page::Playlists => Some(Scope::Playlists),
            Page::Local => Some(Scope::Local),
            Page::Search => Some(Scope::Search),
            Page::Discover => Some(Scope::Discover),
            Page::Play => None,
        }
    }

    pub fn action(self) -> Action {
        match self {
            Page::Play => Action::PagePlay,
            Page::Queue => Action::PageQueue,
            Page::Discover => Action::PageDiscover,
            Page::Search => Action::PageSearch,
            Page::Playlists => Action::PagePlaylists,
            Page::Local => Action::PageLocal,
        }
    }
}

/// What a key did on the page: as any page's, or an overlay to open.
pub(super) enum Done {
    Page(Outcome),
    Local(store::filter::Value),
    Playlist(store::playlists::PlaylistId),
    Open(Box<Overlay>),
    /// Tells why the key did nothing.
    Refuse(&'static str),
}
