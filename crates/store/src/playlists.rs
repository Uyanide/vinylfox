//! App-managed playlists: entries from any provider, the built-in Favorites and play history,
//! and smart playlists recomputed from a filter set.
//!
//! Changes run on the store's write connection; reads work on any connection.

use std::fmt;

use anyhow::Result;
use provider::TrackRef;
use rusqlite::{Connection, OptionalExtension, Transaction, params};

use crate::LOCAL_PROVIDER;
use crate::filter::{self, FilterSet};
use crate::history;
use crate::refs::{self, Total, TrackInfo};
use queue::EntryId;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PlaylistId(pub i64);

#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    Favorites,
    /// The tracks played, the latest first.
    History,
    Normal,
    /// The filter never changes once saved; another filter is another playlist.
    Smart(FilterSet),
    /// The stored filter cannot be decoded or evaluated. Its name and id still allow removal.
    Unavailable,
}

impl Kind {
    pub fn smart(&self) -> bool {
        matches!(self, Self::Smart(_) | Self::Unavailable)
    }

    /// Its entries are the user's to add, remove and move.
    pub fn editable(&self) -> bool {
        matches!(self, Self::Favorites | Self::Normal)
    }

    /// Always there: neither renamed nor deleted.
    pub fn builtin(&self) -> bool {
        matches!(self, Self::Favorites | Self::History)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Playlist {
    pub id: PlaylistId,
    /// `None` for a built-in one, whose name comes from the UI strings.
    pub name: Option<String>,
    pub kind: Kind,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    /// The entry's row id; a smart playlist's entries use the library track id, the history's
    /// the id of the play.
    pub id: EntryId,
    pub track: TrackRef,
    /// Snapshot of a track of another provider, or of any track in the history; other library
    /// tracks are read from the library.
    pub info: Option<TrackInfo>,
}

/// A change the playlists refuse; the caller tells the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    EmptyName,
    NameTaken,
    /// A built-in playlist cannot be renamed or deleted.
    Builtin,
    NoSuchPlaylist,
    /// Entries that come from a filter or from playing are not edited.
    WrongKind,
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = match self {
            Self::EmptyName => "empty playlist name",
            Self::NameTaken => "playlist name taken",
            Self::Builtin => "built-in playlist",
            Self::NoSuchPlaylist => "no such playlist",
            Self::WrongKind => "wrong kind of playlist",
        };
        f.write_str(text)
    }
}

impl std::error::Error for Refusal {}

/// Favorites first, then the history, then the others in creation order.
pub fn list(conn: &Connection) -> Result<Vec<Playlist>> {
    let mut stmt = conn.prepare(
        "SELECT id, name, favorites, history, filter FROM playlists \
         ORDER BY favorites DESC, history DESC, id",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok((PlaylistId(row.get(0)?), row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?))
    })?;
    let mut playlists = Vec::new();
    for row in rows {
        let (id, name, favorites, history, filter) = row?;
        playlists.push(Playlist { id, name, kind: kind(favorites, history, filter) });
    }
    Ok(playlists)
}

/// Every playlist as [`list`] orders them, with how many tracks it holds now.
pub fn summaries(conn: &Connection) -> Result<Vec<(Playlist, usize)>> {
    let mut counts = std::collections::HashMap::new();
    let mut stmt =
        conn.prepare("SELECT playlist_id, COUNT(*) FROM playlist_entries GROUP BY playlist_id")?;
    for row in stmt.query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)))? {
        let (id, count) = row?;
        counts.insert(id, usize::try_from(count).unwrap_or(0));
    }
    list(conn)?
        .into_iter()
        .map(|mut playlist| {
            let count = match &playlist.kind {
                Kind::Smart(filter) => match filter::measure(conn, filter) {
                    Ok((count, _)) => count,
                    Err(err) => {
                        tracing::warn!(?playlist.id, "cannot evaluate saved filter: {err:#}");
                        playlist.kind = Kind::Unavailable;
                        0
                    }
                },
                Kind::Unavailable => 0,
                Kind::History => history::measure(conn)?.0,
                Kind::Favorites | Kind::Normal => counts.get(&playlist.id.0).copied().unwrap_or(0),
            };
            Ok((playlist, count))
        })
        .collect()
}

/// The playlist's length now.
pub fn total(conn: &Connection, id: PlaylistId) -> Result<Total> {
    match kind_of(conn, id)? {
        Kind::Unavailable => Err(Refusal::WrongKind.into()),
        Kind::Smart(filter) => Ok(filter::measure(conn, &filter)?.1),
        Kind::History => Ok(history::measure(conn)?.1),
        Kind::Favorites | Kind::Normal => {
            refs::total(conn, "SELECT ref_id FROM playlist_entries WHERE playlist_id = ?1", [id.0])
        }
    }
}

pub fn get(conn: &Connection, id: PlaylistId) -> Result<Playlist> {
    let row = conn
        .query_row(
            "SELECT name, favorites, history, filter FROM playlists WHERE id = ?1",
            [id.0],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    let (name, favorites, history, filter) = row.ok_or(Refusal::NoSuchPlaylist)?;
    Ok(Playlist { id, name, kind: kind(favorites, history, filter) })
}

pub fn favorites(conn: &Connection) -> Result<PlaylistId> {
    let id =
        conn.query_row("SELECT id FROM playlists WHERE favorites = 1", [], |row| row.get(0))?;
    Ok(PlaylistId(id))
}

/// Creates a list of entries, or a smart playlist when `filter` is given.
pub fn create(conn: &mut Connection, name: &str, filter: Option<&FilterSet>) -> Result<PlaylistId> {
    let tx = conn.transaction()?;
    let name = free_name(&tx, name, None)?;
    if let Some(filter) = filter {
        filter::validate(&tx, filter)?;
    }
    let filter = filter.map(toml::to_string).transpose()?;
    tx.execute("INSERT INTO playlists (name, filter) VALUES (?1, ?2)", params![name, filter])?;
    let id = PlaylistId(tx.last_insert_rowid());
    tx.commit()?;
    Ok(id)
}

/// Returns the name as stored.
pub fn rename(conn: &mut Connection, id: PlaylistId, name: &str) -> Result<String> {
    let tx = conn.transaction()?;
    if kind_of(&tx, id)?.builtin() {
        return Err(Refusal::Builtin.into());
    }
    let name = free_name(&tx, name, Some(id))?;
    tx.execute("UPDATE playlists SET name = ?2 WHERE id = ?1", params![id.0, name])?;
    tx.commit()?;
    Ok(name)
}

/// Deletes the playlist with its entries, and the lost tracks only they kept.
pub fn delete(conn: &mut Connection, id: PlaylistId) -> Result<()> {
    let tx = conn.transaction()?;
    if kind_of(&tx, id)?.builtin() {
        return Err(Refusal::Builtin.into());
    }
    tx.execute("DELETE FROM playlists WHERE id = ?1", [id.0])?;
    crate::release(&tx)?;
    tx.commit()?;
    Ok(())
}

/// The playlist's tracks in order; a smart playlist runs its filter over the library now.
pub fn entries(conn: &Connection, id: PlaylistId) -> Result<Vec<Entry>> {
    match kind_of(conn, id)? {
        Kind::Unavailable => return Err(Refusal::WrongKind.into()),
        Kind::Smart(filter) => {
            let ids = filter::query(conn, &filter)?;
            let entry =
                |track| Entry { id: EntryId(row_id(track)), track: refs::local(track), info: None };
            return Ok(ids.into_iter().map(entry).collect());
        }
        Kind::History => return history::entries(conn),
        Kind::Favorites | Kind::Normal => {}
    }
    let mut stmt = conn.prepare(
        "SELECT e.id, r.provider, r.track_id, r.title, r.artists, r.album, r.duration_ms \
         FROM playlist_entries e JOIN track_refs r ON r.id = e.ref_id \
         WHERE e.playlist_id = ?1 ORDER BY e.position",
    )?;
    let rows = stmt.query_map([id.0], |row| {
        let track = TrackRef { provider: row.get(1)?, id: row.get(2)? };
        let info = (track.provider != LOCAL_PROVIDER)
            .then(|| -> rusqlite::Result<TrackInfo> {
                Ok(refs::info(row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?))
            })
            .transpose()?;
        Ok(Entry { id: EntryId(row_id(row.get(0)?)), track, info })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// The entries to play: those of [`entries`], less the history's tracks that are gone.
///
/// The saved queue cannot hold a track gone from the library, so its cursor would shift.
pub fn playable(conn: &Connection, id: PlaylistId) -> Result<Vec<Entry>> {
    match kind_of(conn, id)? {
        Kind::History => history::playable(conn),
        _ => entries(conn, id),
    }
}

/// What an addition did with the tracks it was given.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Added {
    pub added: usize,
    /// Already in the playlist, so skipped.
    pub present: usize,
    /// Library tracks gone from the library meanwhile.
    pub gone: usize,
}

/// Appends `tracks` with their snapshots; tracks already in the playlist are skipped.
pub fn add(
    conn: &mut Connection,
    id: PlaylistId,
    tracks: &[(TrackRef, Option<TrackInfo>)],
) -> Result<Added> {
    let tx = conn.transaction()?;
    if !kind_of(&tx, id)?.editable() {
        return Err(Refusal::WrongKind.into());
    }
    let mut added = Added::default();
    for (track, info) in tracks {
        let Some(ref_id) = refs::ensure(&tx, track, info.as_ref())? else {
            added.gone += 1;
            continue;
        };
        let present = tx
            .query_row(
                "SELECT 1 FROM playlist_entries WHERE playlist_id = ?1 AND ref_id = ?2",
                [id.0, ref_id],
                |_| Ok(()),
            )
            .optional()?;
        if present.is_some() {
            added.present += 1;
            continue;
        }
        tx.execute(
            "INSERT INTO playlist_entries (playlist_id, position, ref_id) \
             SELECT ?1, coalesce(max(position) + 1, 0), ?2 FROM playlist_entries \
             WHERE playlist_id = ?1",
            [id.0, ref_id],
        )?;
        added.added += 1;
    }
    tx.commit()?;
    Ok(added)
}

/// Removes entries, and the lost tracks only they kept.
pub fn remove(conn: &mut Connection, id: PlaylistId, entries: &[EntryId]) -> Result<bool> {
    let tx = conn.transaction()?;
    if !kind_of(&tx, id)?.editable() {
        return Err(Refusal::WrongKind.into());
    }
    let mut removed = 0;
    for entry in entries {
        removed += tx.execute(
            "DELETE FROM playlist_entries WHERE id = ?1 AND playlist_id = ?2",
            [entry_row(*entry), id.0],
        )?;
    }
    crate::release(&tx)?;
    tx.commit()?;
    Ok(removed != 0)
}

/// Moves an entry to index `to` (clamped to the end); `true` if its position changed.
pub fn move_entry(
    conn: &mut Connection,
    id: PlaylistId,
    entry: EntryId,
    to: usize,
) -> Result<bool> {
    let tx = conn.transaction()?;
    if !kind_of(&tx, id)?.editable() {
        return Err(Refusal::WrongKind.into());
    }
    let order: Vec<(i64, i64)> = {
        let mut stmt = tx.prepare(
            "SELECT id, position FROM playlist_entries WHERE playlist_id = ?1 ORDER BY position",
        )?;
        let rows = stmt.query_map([id.0], |row| Ok((row.get(0)?, row.get(1)?)))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    let row = entry_row(entry);
    let Some(from) = order.iter().position(|&(id, _)| id == row) else { return Ok(false) };
    let to = to.min(order.len() - 1);
    if from == to {
        return Ok(false);
    }
    // Only the entries between the two places move; they keep the positions that span holds,
    // which may have gaps where entries were removed.
    let span = from.min(to)..=from.max(to);
    let mut moved: Vec<i64> = order[span.clone()].iter().map(|&(id, _)| id).collect();
    if from < to {
        moved.rotate_left(1);
    } else {
        moved.rotate_right(1);
    }
    let mut update = tx.prepare("UPDATE playlist_entries SET position = ?2 WHERE id = ?1")?;
    for (row, &(_, position)) in moved.iter().zip(&order[span]) {
        update.execute([*row, position])?;
    }
    drop(update);
    tx.commit()?;
    Ok(true)
}

pub fn is_favorite(conn: &Connection, track: &TrackRef) -> Result<bool> {
    let found = conn
        .query_row(
            "SELECT 1 FROM playlist_entries e JOIN playlists p ON p.id = e.playlist_id \
             JOIN track_refs r ON r.id = e.ref_id \
             WHERE p.favorites = 1 AND r.provider = ?1 AND r.track_id = ?2",
            [&track.provider, &track.id],
            |_| Ok(()),
        )
        .optional()?;
    Ok(found.is_some())
}

/// Likes or unlikes `track`: adds it to Favorites or removes all its entries there.
pub fn set_favorite(
    conn: &mut Connection,
    track: &TrackRef,
    info: Option<TrackInfo>,
    on: bool,
) -> Result<()> {
    let favorites = favorites(conn)?;
    if on {
        add(conn, favorites, &[(track.clone(), info)])?;
        return Ok(());
    }
    let tx = conn.transaction()?;
    if let Some(ref_id) = refs::find(&tx, track)? {
        tx.execute(
            "DELETE FROM playlist_entries WHERE playlist_id = ?1 AND ref_id = ?2",
            [favorites.0, ref_id],
        )?;
    }
    crate::release(&tx)?;
    tx.commit()?;
    Ok(())
}

fn kind(favorites: bool, history: bool, filter: Option<String>) -> Kind {
    match filter {
        _ if favorites => Kind::Favorites,
        _ if history => Kind::History,
        None => Kind::Normal,
        Some(text) => match toml::from_str(&text) {
            Ok(filter) => Kind::Smart(filter),
            Err(err) => {
                tracing::warn!("invalid saved playlist filter: {err}");
                Kind::Unavailable
            }
        },
    }
}

pub fn kind_of(conn: &Connection, id: PlaylistId) -> Result<Kind> {
    let row = conn
        .query_row(
            "SELECT favorites, history, filter FROM playlists WHERE id = ?1",
            [id.0],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let (favorites, history, filter) = row.ok_or(Refusal::NoSuchPlaylist)?;
    Ok(kind(favorites, history, filter))
}

/// `name` trimmed, unless empty or taken by a playlist other than `own`.
fn free_name(tx: &Transaction<'_>, name: &str, own: Option<PlaylistId>) -> Result<String> {
    let name = name.trim();
    if name.is_empty() {
        return Err(Refusal::EmptyName.into());
    }
    let holder: Option<i64> = tx
        .query_row("SELECT id FROM playlists WHERE name = ?1", [name], |row| row.get(0))
        .optional()?;
    if holder.is_some_and(|holder| Some(PlaylistId(holder)) != own) {
        return Err(Refusal::NameTaken.into());
    }
    Ok(name.to_owned())
}

fn row_id(id: i64) -> u64 {
    id.cast_unsigned()
}

fn entry_row(entry: EntryId) -> i64 {
    entry.0.cast_signed()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::{Duration, UNIX_EPOCH};

    use super::*;
    use crate::index::{Scanned, upsert};
    use crate::model::TrackMeta;
    use crate::model::{FileClass, FoundFile};
    use crate::path::path_blob;
    use crate::{MIGRATIONS, migrate};

    fn db() -> Connection {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        migrate(&mut conn, MIGRATIONS).unwrap();
        conn
    }

    fn remote(id: &str) -> (TrackRef, Option<TrackInfo>) {
        (TrackRef { provider: "remote".into(), id: id.into() }, None)
    }

    fn refusal(result: Result<impl fmt::Debug>) -> Refusal {
        *result.unwrap_err().downcast_ref::<Refusal>().unwrap()
    }

    fn tracks(conn: &Connection, id: PlaylistId) -> Vec<String> {
        entries(conn, id).unwrap().into_iter().map(|entry| entry.track.id).collect()
    }

    #[test]
    fn names_and_the_builtin_playlist() {
        let mut conn = db();
        let favorites = favorites(&conn).unwrap();
        let mix = create(&mut conn, "  Mix ", None).unwrap();
        let names: Vec<_> = list(&conn).unwrap().into_iter().map(|p| (p.name, p.kind)).collect();
        assert_eq!(
            names,
            [(None, Kind::Favorites), (None, Kind::History), (Some("Mix".into()), Kind::Normal)]
        );
        assert_eq!(refusal(create(&mut conn, "Mix", None)), Refusal::NameTaken);
        assert_eq!(refusal(create(&mut conn, " ", None)), Refusal::EmptyName);
        rename(&mut conn, mix, "Mix").unwrap();
        assert_eq!(refusal(rename(&mut conn, favorites, "X")), Refusal::Builtin);
        assert_eq!(refusal(delete(&mut conn, favorites)), Refusal::Builtin);
        add(&mut conn, mix, &[remote("1")]).unwrap();
        delete(&mut conn, mix).unwrap();
        assert_eq!(list(&conn).unwrap().len(), 2);
        let refs: i64 =
            conn.query_row("SELECT count(*) FROM track_refs", [], |row| row.get(0)).unwrap();
        assert_eq!(refs, 0, "entries go with their playlist");

        let smart = create(&mut conn, "S", Some(&FilterSet::default())).unwrap();
        assert_eq!(refusal(remove(&mut conn, smart, &[EntryId(1)])), Refusal::WrongKind);
        assert_eq!(refusal(move_entry(&mut conn, smart, EntryId(1), 0)), Refusal::WrongKind);
        assert_eq!(refusal(remove(&mut conn, PlaylistId(99), &[])), Refusal::NoSuchPlaylist);
    }

    #[test]
    fn entries_append_skip_present_and_keep_ids_through_moves() {
        let mut conn = db();
        let id = create(&mut conn, "P", None).unwrap();
        let added = add(&mut conn, id, &[remote("1"), remote("2"), remote("1"), remote("3")]);
        assert_eq!(added.unwrap(), Added { added: 3, present: 1, gone: 0 });
        let gone = (refs::local(99), None);
        let added = add(&mut conn, id, &[remote("2"), gone]).unwrap();
        assert_eq!(added, Added { added: 0, present: 1, gone: 1 });
        let before = entries(&conn, id).unwrap();
        assert!(move_entry(&mut conn, id, before[2].id, 0).unwrap());
        let after = entries(&conn, id).unwrap();
        assert_eq!(after, [before[2].clone(), before[0].clone(), before[1].clone()]);
        remove(&mut conn, id, &[before[0].id]).unwrap();
        assert_eq!(tracks(&conn, id), ["3", "2"]);
        // Across the hole the removal left, and down past the end.
        add(&mut conn, id, &[remote("5")]).unwrap();
        assert!(move_entry(&mut conn, id, before[2].id, 9).unwrap());
        assert_eq!(tracks(&conn, id), ["2", "5", "3"]);

        let newest = entries(&conn, id).unwrap()[0].id;
        remove(&mut conn, id, &[newest]).unwrap();
        add(&mut conn, id, &[remote("4")]).unwrap();
        assert!(
            entries(&conn, id).unwrap().iter().all(|entry| entry.id != newest),
            "ids not reused"
        );
    }

    #[test]
    fn a_remote_entry_keeps_its_snapshot_while_referenced() {
        let mut conn = db();
        let info = TrackInfo {
            title: Some("T".into()),
            artists: vec!["A".into(), "B".into()],
            album: Some("L".into()),
            duration: Some(Duration::from_millis(123_456)),
        };
        let (track, _) = remote("1");
        set_favorite(&mut conn, &track, Some(info.clone()), true).unwrap();
        assert!(is_favorite(&conn, &track).unwrap());
        let favorites = favorites(&conn).unwrap();
        assert_eq!(entries(&conn, favorites).unwrap()[0].info, Some(info));
        set_favorite(&mut conn, &track, None, false).unwrap();
        assert!(!is_favorite(&conn, &track).unwrap());
        let refs: i64 =
            conn.query_row("SELECT count(*) FROM track_refs", [], |row| row.get(0)).unwrap();
        assert_eq!(refs, 0);
    }

    #[test]
    fn smart_playlists_follow_the_library() {
        let mut conn = db();
        let track = |dir: &str, name: &str| {
            let path = PathBuf::from("/m").join(dir).join(name);
            let file = FoundFile {
                root: 0,
                path,
                size: 1,
                mtime: UNIX_EPOCH,
                class: FileClass::Decodable,
            };
            Scanned {
                root: "/m".into(),
                file,
                meta: Ok(TrackMeta::default()),
                existing: None,
                cue: None,
            }
        };
        upsert(&mut conn, &[track("a", "1"), track("b", "1")], &[]).unwrap();
        let dir = |name: &str| path_blob(&PathBuf::from("/m").join(name)).unwrap();
        let filter = FilterSet { directories: vec![dir("a")], ..FilterSet::default() };
        let id = create(&mut conn, "S", Some(&filter)).unwrap();
        assert_eq!(list(&conn).unwrap()[2].kind, Kind::Smart(filter));
        assert_eq!(tracks(&conn, id), ["1"]);
        upsert(&mut conn, &[track("a", "2")], &[]).unwrap();
        assert_eq!(tracks(&conn, id), ["1", "3"]);
        assert_eq!(summaries(&conn).unwrap()[2].1, 2);
        assert_eq!(refusal(add(&mut conn, id, &[remote("1")])), Refusal::WrongKind);
    }
    #[test]
    fn large_and_unreadable_filters_leave_the_list_manageable() {
        let mut conn = db();
        let filter = FilterSet {
            directories: (0..1100).map(|i| format!("/music/{i}").into_bytes()).collect(),
            ..Default::default()
        };
        let id = create(&mut conn, "large", Some(&filter)).unwrap();
        assert_eq!(summaries(&conn).unwrap()[2].0.kind, Kind::Smart(filter));
        assert!(entries(&conn, id).unwrap().is_empty());
        conn.execute("UPDATE playlists SET filter='[' WHERE id=?1", [id.0]).unwrap();
        let lists = summaries(&conn).unwrap();
        assert_eq!(lists[2].0.kind, Kind::Unavailable);
        delete(&mut conn, id).unwrap();
        assert_eq!(summaries(&conn).unwrap().len(), 2);
    }
}
