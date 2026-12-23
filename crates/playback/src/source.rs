use store::playlists::PlaylistId;
/// What the queue plays, as its header names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// A list (Favorites included) the queue is bound to: its edits reach the queue.
    /// `name` is `None` for Favorites, whose name comes from the UI strings.
    Playlist {
        id: PlaylistId,
        name: Option<String>,
    },
    /// A smart playlist's result when it was played; nothing keeps it in step.
    Smart {
        id: PlaylistId,
        name: String,
    },
    /// The play history as it was when played; later plays do not reach the queue.
    History,
    /// A list deleted while the queue played it; its entries play on.
    Deleted {
        name: String,
    },
    /// Library tracks a filter set matched when played, named by the filter as the UI wrote
    /// it then; nothing keeps them in step.
    Filter {
        name: String,
    },
    /// A search's track hits when played, in ranked order, named by the query; nothing keeps
    /// them in step.
    Search {
        name: String,
    },
    /// The tracks of another provider's album, artist (their hot tracks) or playlist when
    /// played, named by it. Snapshots: the queue is not bound to the remote list.
    Album {
        name: String,
    },
    ArtistHotTracks {
        name: String,
    },
    RemotePlaylist {
        name: String,
    },
    /// Written by a version that knows more kinds; kept and written back as stored.
    Unknown(String),
    Station {
        provider: String,
        id: String,
        name: String,
        shuffle: bool,
        /// Last delivery when it differs from the queue tail.
        seed: Option<provider::TrackRef>,
    },
    Collection {
        name: String,
    },
}

impl Source {
    /// The playlist the queue is bound to.
    pub fn bound(&self) -> Option<PlaylistId> {
        match self {
            Self::Playlist { id, .. } => Some(*id),
            _ => None,
        }
    }
}
