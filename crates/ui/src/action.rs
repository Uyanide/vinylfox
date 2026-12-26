//! What the user asks of playback and the library, whichever control asked.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use provider::TrackRef;

use ::queue::{EntryId, ItemId, SourceId, StackId};
use store::filter::{Dimension, FilterSet};
use store::playlists::{Added, PlaylistId, Refusal};

#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    Playback(Playback),
    SeekTo(ItemId, Duration),
    Rescan,
    ToggleFavorite(TrackRef),
    Lyrics(TrackRef, store::lyrics::Edit),
    Queue(QueueEdit),
    /// Plays library tracks a filter matched, from `start`; `name` words the filter.
    PlayFilter {
        tracks: Tracks<Arc<[i64]>>,
        start: Option<i64>,
        name: String,
    },
    Station {
        provider: String,
        id: String,
        name: String,
    },
    LeaveStation(SourceId),
    PlaySearch {
        tracks: Tracks<Vec<provider::SearchTrack>>,
        start: usize,
        source: playback::state::Source,
    },
    /// Queues a track to play next.
    PushTrack(TrackRef, Option<Snapshot>),
    SaveSmart {
        name: String,
        filter: SmartFilter,
    },
    /// Plays a playlist from `start`, one of its entries, or from its beginning.
    PlayPlaylist {
        id: PlaylistId,
        start: Option<EntryId>,
    },
    CreatePlaylist {
        name: String,
    },
    RenamePlaylist {
        id: PlaylistId,
        name: String,
    },
    /// `name` is how the UI names it, for telling it is gone.
    DeletePlaylist {
        id: PlaylistId,
        name: String,
    },
    /// Appends tracks to a list; `name` is how the UI names it.
    AddToPlaylist {
        id: PlaylistId,
        name: String,
        tracks: Tracks<PlaylistTracks>,
    },
    RemoveEntry {
        id: PlaylistId,
        entry: EntryId,
    },
    /// Moves an entry to index `to` of its list.
    MoveEntry {
        id: PlaylistId,
        entry: EntryId,
        to: usize,
    },
    ClearHistory,
    /// Moves every reference of lost track `lost` to present track `to`.
    Relink {
        lost: i64,
        to: i64,
    },
}

#[derive(Clone, PartialEq)]
pub struct Snapshot(pub provider::TrackInfo);

impl fmt::Debug for Snapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Snapshot")
            .field("title", &self.0.title)
            .field("artists", &self.0.artists.len())
            .finish()
    }
}

pub type PlaylistTracks = Arc<[(TrackRef, Option<provider::TrackInfo>)]>;

#[derive(Clone, PartialEq)]
pub struct SmartFilter(pub Arc<FilterSet>);

impl fmt::Debug for SmartFilter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut summary = f.debug_map();
        for dimension in Dimension::ALL {
            summary.entry(&dimension, &self.0.count(dimension));
        }
        summary.entry(&"excluded", &self.0.excluded.len()).finish()
    }
}

#[derive(Clone, PartialEq)]
pub struct Tracks<T>(pub T);

impl<T: std::ops::Deref<Target = [Item]>, Item> fmt::Debug for Tracks<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} tracks", self.0.len())
    }
}

/// What a command did that the user is told about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Feedback {
    SmartSaved(String),
    Created {
        id: PlaylistId,
        name: String,
    },
    Renamed(String),
    Deleted(String),
    HistoryCleared,
    /// The entry to start a playlist from cannot be played any more; what plays goes on.
    StartGone,
    /// What adding to the list named `name` did.
    Added {
        name: String,
        added: Added,
    },
    Refused(Refusal),
    Relinked,
    /// The lost track was relinked or removed meanwhile, or the target went.
    RelinkRefused,
}

/// A change made on the queue's own entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueEdit {
    /// Plays a source entry.
    Pick(SourceId, EntryId),
    /// Plays a stack entry now.
    PlayNow(StackId),
    /// Queues a source entry to play next.
    Push(SourceId, EntryId),
    Remove(StackId),
    /// Leaves a source entry out of this pass.
    Skip(SourceId, EntryId),
    /// Empties the queue and stops.
    Clear(SourceId),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Playback {
    Play,
    Pause,
    Stop,
    SetRepeat(queue::Repeat),
    SetShuffle(bool),
    PlayPause,
    ReloadAudio,
    Next,
    Previous,
    SeekBackward,
    SeekForward,
    VolumeDown,
    VolumeUp,
    SetVolume(f32),
    ToggleShuffle,
    /// Off, all, one, then off again.
    CycleRepeat,
}
