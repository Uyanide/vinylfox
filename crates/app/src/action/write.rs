//! Work executed on the store thread. A successful edit and a failed reread can coexist.

use super::*;

pub(super) enum Job {
    Play(PlaylistId, Option<EntryId>),
    Create(String, Option<SmartFilter>),
    Rename(PlaylistId, String),
    Delete(PlaylistId, String),
    Add(PlaylistId, String, PlaylistTracks),
    Remove(PlaylistId, EntryId),
    Move(PlaylistId, EntryId, usize),
    Toggle(TrackRef),
    Lyrics(TrackRef, store::lyrics::Edit),
    Relink(i64, i64),
    Record(TrackRef, SystemTime),
    ClearHistory,
    Refresh(PlaylistId),
}

pub(super) type Refresh = Option<(PlaylistId, Result<Vec<Entry>>)>;

#[derive(Debug)]
pub(crate) enum Reply {
    Done(Feedback),
    Start(Playlist, Vec<Entry>, Option<EntryId>),
    Renamed(PlaylistId, String),
    Deleted(PlaylistId, String),
    Edited(Effects, Refresh),
    Relinked(Option<(i64, i64)>, Refresh),
}

impl Job {
    pub(super) fn editing(&self) -> Option<PlaylistId> {
        match self {
            Self::Move(id, ..) | Self::Remove(id, ..) => Some(*id),
            _ => None,
        }
    }

    pub(super) fn retarget(&mut self, from: &TrackRef, to: &TrackRef) {
        match self {
            Self::Lyrics(track, _) | Self::Toggle(track) | Self::Record(track, _) => {
                if track == from {
                    *track = to.clone()
                }
            }
            Self::Add(_, _, tracks) if tracks.iter().any(|(t, _)| t == from) => {
                for (track, info) in Arc::make_mut(tracks) {
                    if track == from {
                        *track = to.clone();
                        *info = None;
                    }
                }
            }
            Self::Add(..)
            | Self::Play(..)
            | Self::Create(..)
            | Self::Rename(..)
            | Self::Delete(..)
            | Self::Remove(..)
            | Self::Move(..)
            | Self::Relink(..)
            | Self::ClearHistory
            | Self::Refresh(..) => {}
        }
    }

    pub(super) fn run(self, db: &mut Connection, bound: Option<PlaylistId>) -> Result<Reply> {
        let (effects, affected) = match self {
            Self::Lyrics(track, edit) => {
                let value = store::lyrics::apply(db, &track, edit)?;
                return Ok(Reply::Edited(
                    Effects { lyrics: Some((track, value)), ..Default::default() },
                    None,
                ));
            }
            Self::Play(id, start) => {
                let entries = playlists::playable(db, id)?;
                // The queue would take the entries and stop, having nowhere to start.
                if start.is_some_and(|start| entries.iter().all(|entry| entry.id != start)) {
                    return Ok(Reply::Done(Feedback::StartGone));
                }
                return Ok(Reply::Start(playlists::get(db, id)?, entries, start));
            }
            Self::Create(name, filter) => {
                let id = playlists::create(db, &name, filter.as_ref().map(|f| f.0.as_ref()))?;
                let name = name.trim().to_owned();
                return Ok(Reply::Done(if filter.is_some() {
                    Feedback::SmartSaved(name)
                } else {
                    Feedback::Created { id, name }
                }));
            }
            Self::Rename(id, name) => {
                return Ok(Reply::Renamed(id, playlists::rename(db, id, &name)?));
            }
            Self::Delete(id, name) => {
                playlists::delete(db, id)?;
                return Ok(Reply::Deleted(id, name));
            }
            Self::Add(id, name, tracks) => {
                let favorites = playlists::favorites(db)? == id;
                let added = playlists::add(db, id, &tracks)?;
                (
                    Effects {
                        feedback: Some(Feedback::Added { name, added }),
                        ..Effects::membership(added.added > 0, favorites)
                    },
                    Some(id),
                )
            }
            Self::Remove(id, entry) => {
                let favorites = playlists::favorites(db)? == id;
                (Effects::membership(playlists::remove(db, id, &[entry])?, favorites), Some(id))
            }
            Self::Move(id, entry, to) => {
                (Effects::membership(playlists::move_entry(db, id, entry, to)?, false), Some(id))
            }
            Self::Toggle(track) => {
                let id = playlists::favorites(db)?;
                let on = !playlists::is_favorite(db, &track)?;
                playlists::set_favorite(db, &track, None, on)?;
                (Effects::membership(true, true), Some(id))
            }
            Self::Relink(from, to) => {
                let moved = lost::relink(db, from, to)?;
                let refresh = bound.filter(|_| moved).map(|id| (id, playlists::entries(db, id)));
                return Ok(Reply::Relinked(moved.then_some((from, to)), refresh));
            }
            Self::Record(track, at) => {
                (Effects::membership(history::record(db, &track, at)?, false), None)
            }
            Self::ClearHistory => {
                history::clear(db)?;
                return Ok(Reply::Done(Feedback::HistoryCleared));
            }
            Self::Refresh(id) => {
                return Ok(Reply::Edited(
                    Effects::default(),
                    Some((id, playlists::entries(db, id))),
                ));
            }
        };
        // The mutation committed. A failed read can be retried independently.
        let refresh = bound
            .filter(|_| effects.playlists_changed && bound == affected)
            .map(|id| (id, playlists::entries(db, id)));
        Ok(Reply::Edited(effects, refresh))
    }
}
