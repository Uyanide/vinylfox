//! Writes scan results into the library tables; runs on the store thread.

use std::collections::HashMap;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Result;
use provider::{AudioQuality, Codec};
use rusqlite::types::ToSql;
use rusqlite::{Connection, OptionalExtension, Transaction, params, params_from_iter};

use super::meta::TrackMeta;
use super::names::{fold, split_artists};
use super::scan::{FileClass, FoundFile, SheetFile};
use crate::refs;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Ok = 0,
    Unsupported = 1,
    /// Decodable by extension, but tags and properties could not be read.
    Unreadable = 2,
}

/// Why a vanished track's row is kept: something references it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lost {
    /// No new file matched it.
    Missing = 1,
    /// Several files could be it; the user picks.
    Broken = 2,
    /// Its path lies below no library root, as after the root holding it is dropped; the
    /// file may still be there.
    Outside = 3,
}

impl Lost {
    pub fn from_sql(value: Option<i64>) -> Option<Self> {
        match value? {
            1 => Some(Self::Missing),
            3 => Some(Self::Outside),
            _ => Some(Self::Broken),
        }
    }
}

/// What sets a library track apart from one that plays from the library.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    /// Its file vanished and nothing matched it.
    Missing,
    /// Its file vanished and several files could be it.
    Broken,
    /// It lies below no library root; it plays while its file is there.
    Outside,
    /// Its format is known but not decoded.
    Unsupported,
}

impl Mark {
    /// The mark of a track by its `lost` and `status` columns; a lost state comes first.
    pub fn of(lost: Option<i64>, status: i64) -> Option<Self> {
        match Lost::from_sql(lost) {
            Some(Lost::Missing) => Some(Self::Missing),
            Some(Lost::Broken) => Some(Self::Broken),
            Some(Lost::Outside) => Some(Self::Outside),
            None if status == Status::Unsupported as i64 => Some(Self::Unsupported),
            None => None,
        }
    }
}

/// Index key of a track: path blob and CUE track number (0 for a whole file).
pub type TrackKey = (Vec<u8>, u32);

/// What the index holds for a track, enough to skip unchanged files.
#[derive(Debug, Clone)]
pub struct Known {
    pub id: i64,
    /// Path blob of the owning root; differs from the walked one after a roots change.
    pub root: Vec<u8>,
    pub size: u64,
    pub mtime_ns: i64,
    /// See [`match_key`]; `None` for an unreadable file.
    pub match_key: Option<Vec<u8>>,
    /// Path blob, size and mtime of the CUE sheet of a virtual track.
    pub sheet: Option<(Vec<u8>, u64, i64)>,
    pub lost: Option<Lost>,
}

impl Known {
    /// Whether neither the audio file nor the sheet splitting it changed.
    ///
    /// Never for a lost track: its file returning unchanged must still clear the state.
    pub fn matches(&self, file: &FoundFile, root: &[u8], sheet: Option<&SheetFile>) -> bool {
        let sheet_matches = match (&self.sheet, sheet) {
            (None, None) => true,
            (Some((path, size, mtime)), Some(sheet)) => {
                *size == sheet.size
                    && *mtime == mtime_ns(sheet.mtime)
                    && path_blob(&sheet.path).is_ok_and(|blob| blob == *path)
            }
            _ => false,
        };
        self.lost.is_none()
            && sheet_matches
            && self.root == root
            && self.size == file.size
            && self.mtime_ns == mtime_ns(file.mtime)
    }
}

/// Where a virtual track lies within its audio file.
#[derive(Debug, Clone)]
pub struct CueTrack {
    pub number: u32,
    pub sheet: SheetFile,
    pub start_ms: u64,
    /// `None` runs to the end of the file.
    pub end_ms: Option<u64>,
}

/// A file whose tags were (re)read, ready to be written.
#[derive(Debug)]
pub struct Scanned {
    pub root: std::path::PathBuf,
    pub file: FoundFile,
    pub meta: Result<TrackMeta, String>,
    /// Row to update in place; `None` inserts.
    pub existing: Option<i64>,
    /// Set for a virtual track; `file` is then the audio file it lies in.
    pub cue: Option<CueTrack>,
}

/// Every indexed track by key.
pub fn known_files(conn: &Connection) -> Result<HashMap<TrackKey, Known>> {
    let mut stmt = conn.prepare(
        "SELECT t.path, t.cue_track, t.id, r.path, t.size, t.mtime_ns, t.match_key, \
         t.cue_path, t.cue_size, t.cue_mtime_ns, t.lost \
         FROM tracks t JOIN roots r ON r.id = t.root_id",
    )?;
    let rows = stmt.query_map([], |row| {
        let unsigned = |value: i64| u64::try_from(value).unwrap_or(0);
        let sheet = match (row.get(7)?, row.get(8)?, row.get(9)?) {
            (Some(path), Some(size), Some(mtime)) => Some((path, unsigned(size), mtime)),
            _ => None,
        };
        let known = Known {
            id: row.get(2)?,
            root: row.get(3)?,
            size: unsigned(row.get(4)?),
            mtime_ns: row.get(5)?,
            match_key: row.get(6)?,
            sheet,
            lost: Lost::from_sql(row.get(10)?),
        };
        Ok(((row.get::<_, Vec<u8>>(0)?, row.get(1)?), known))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Writes one batch in a single transaction.
pub fn upsert(conn: &mut Connection, batch: &[Scanned], separators: &[String]) -> Result<()> {
    let tx = conn.transaction()?;
    for scanned in batch {
        upsert_one(&tx, scanned, separators)?;
    }
    tx.commit()?;
    Ok(())
}

/// Duration and raw tags: what a moved file keeps while its path and mtime change.
///
/// Raw values keep the key independent of the configured artist separators.
pub fn match_key(meta: &TrackMeta) -> Vec<u8> {
    let mut key = Vec::new();
    let mut field = |bytes: &[u8]| {
        key.extend_from_slice(&u64::try_from(bytes.len()).unwrap_or(u64::MAX).to_le_bytes());
        key.extend_from_slice(bytes);
    };
    field(&u64::try_from(meta.duration.as_millis()).unwrap_or(u64::MAX).to_le_bytes());
    for number in [meta.disc, meta.track] {
        field(&number.map_or(Vec::new(), |n| n.to_le_bytes().to_vec()));
    }
    for text in [&meta.title, &meta.album] {
        field(text.as_deref().unwrap_or_default().as_bytes());
    }
    for list in [&meta.artists, &meta.album_artists] {
        field(&u64::try_from(list.len()).unwrap_or(u64::MAX).to_le_bytes());
        for value in list {
            field(value.as_bytes());
        }
    }
    key
}

/// Vanished tracks after relocation, by whether any new file could have been them.
#[derive(Debug, Default)]
pub struct Vanished {
    /// Below a library root.
    pub unmatched: Vec<i64>,
    /// Below no library root.
    pub outside: Vec<i64>,
    pub ambiguous: Vec<i64>,
}

/// Deletes vanished tracks nothing references and keeps the others as lost, then prunes.
///
/// Returns how many rows were deleted and how many became lost.
pub fn remove_and_prune(conn: &mut Connection, vanished: &Vanished) -> Result<(usize, usize)> {
    let tx = conn.transaction()?;
    // References are checked here, not when the sync chose these ids: one added since wins.
    refs::drop_dangling(&tx)?;
    let referenced = refs::local_referenced("id");
    let (mut removed, mut lost) = (0, 0);
    let cases = [
        (&vanished.unmatched, Lost::Missing),
        (&vanished.outside, Lost::Outside),
        (&vanished.ambiguous, Lost::Broken),
    ];
    let mut delete =
        tx.prepare(&format!("DELETE FROM tracks WHERE id = ?1 AND NOT {referenced}"))?;
    for (ids, state) in cases {
        // A broken track stays broken; any other turns broken when candidates appear. Only
        // a change counts, as a track stays vanished at every sync.
        let broken = Lost::Broken as i64;
        let from = match state {
            Lost::Broken => "lost IS NOT ?2".to_owned(),
            Lost::Missing | Lost::Outside => format!("lost IS NOT ?2 AND lost IS NOT {broken}"),
        };
        let mut mark =
            tx.prepare(&format!("UPDATE tracks SET lost = ?2 WHERE id = ?1 AND ({from})"))?;
        for id in ids {
            match delete.execute([id])? {
                0 => lost += mark.execute(params![id, state as i64])?,
                deleted => removed += deleted,
            }
        }
    }
    drop(delete);
    prune(&tx)?;
    tx.commit()?;
    Ok((removed, lost))
}

/// Deletes lost tracks nothing references any more, and what only they used.
pub fn drop_unreferenced(tx: &Transaction<'_>) -> Result<()> {
    if delete_unreferenced(tx)? > 0 {
        prune_unused(tx)?;
    }
    Ok(())
}

/// Deletes lost tracks nothing references any more, then the roots, albums and artists
/// no track refers to.
fn prune(tx: &Transaction<'_>) -> Result<()> {
    delete_unreferenced(tx)?;
    prune_unused(tx)
}

fn delete_unreferenced(tx: &Transaction<'_>) -> Result<usize> {
    let referenced = refs::local_referenced("id");
    let sql = format!("DELETE FROM tracks WHERE lost IS NOT NULL AND NOT {referenced}");
    Ok(tx.execute(&sql, [])?)
}

fn prune_unused(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch(
        "DELETE FROM roots WHERE id NOT IN (SELECT root_id FROM tracks);
         DELETE FROM albums WHERE id NOT IN (SELECT album_id FROM tracks WHERE album_id IS NOT NULL);
         DELETE FROM artists WHERE id NOT IN (SELECT artist_id FROM track_artists)
             AND id NOT IN (SELECT artist_id FROM album_artists);",
    )?;
    Ok(())
}

/// Keep the index and its rule fingerprint in the same commit so a failed rebuild retries.
pub fn resplit(conn: &mut Connection, separators: &[String]) -> Result<bool> {
    use std::hash::{DefaultHasher, Hash, Hasher};
    // A change of hash algorithm across compiler versions only costs a rebuild.
    let mut hash = DefaultHasher::new();
    separators.hash(&mut hash);
    let fingerprint = hash.finish().to_le_bytes();
    let tx = conn.transaction()?;
    if tx.prepare("SELECT 1 FROM artist_index WHERE fingerprint = ?1")?.exists([fingerprint])? {
        return Ok(false);
    }
    // Finish the read before changing tracks and albums on the same connection.
    let rows = tx
        .prepare(
            "SELECT t.id, t.path, a.title, t.raw_artists, t.raw_album_artists
         FROM tracks t LEFT JOIN albums a ON a.id = t.album_id
         WHERE t.raw_artists IS NOT NULL ORDER BY t.id",
        )?
        .query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (id, path, title, raw, album_raw) in rows {
        let artists = toml::from_str::<Tags<Vec<String>>>(&raw)?.values;
        tx.prepare_cached("DELETE FROM track_artists WHERE track_id = ?1")?.execute([id])?;
        link_artists(&tx, id, &artists, separators)?;
        if let Some(title) = title {
            let raw = toml::from_str::<Tags<Vec<String>>>(&album_raw)?.values;
            let artists = split_artists(raw.iter().map(String::as_str), separators);
            let path = blob_path(path);
            let album = album_id(&tx, &title, &artists, path.parent().unwrap_or(Path::new("")))?;
            tx.prepare_cached("UPDATE tracks SET album_id = ?1 WHERE id = ?2")?
                .execute([album, id])?;
        }
    }
    prune_unused(&tx)?;
    tx.execute("INSERT OR REPLACE INTO artist_index VALUES (1, ?1)", [fingerprint])?;
    tx.commit()?;
    Ok(true)
}

fn upsert_one(tx: &Transaction<'_>, scanned: &Scanned, separators: &[String]) -> Result<()> {
    let path = path_blob(&scanned.file.path)?;
    let root_id = root_id(tx, &path_blob(&scanned.root)?)?;
    let status = match (scanned.file.class, &scanned.meta) {
        (FileClass::Unsupported, _) => Status::Unsupported,
        (FileClass::Decodable, Ok(_)) => Status::Ok,
        (FileClass::Decodable, Err(_)) => Status::Unreadable,
    };
    let empty = TrackMeta::default();
    let meta = scanned.meta.as_ref().unwrap_or(&empty);
    let dir = scanned.file.path.parent().unwrap_or(Path::new(""));
    let album_id = match meta.album.as_deref() {
        Some(title) => {
            let artists = split_artists(meta.album_artists.iter().map(String::as_str), separators);
            Some(album_id(tx, title, &artists, dir)?)
        }
        None => None,
    };
    let (codec, lossless, bitrate, bits, sample_rate) = match meta.quality {
        Some(AudioQuality::Lossy { codec, bitrate_kbps }) => {
            (Some(codec_name(codec)), Some(false), bitrate_kbps, None, None)
        }
        Some(AudioQuality::Lossless { codec, bits, sample_rate }) => {
            (Some(codec_name(codec)), Some(true), None, bits, Some(sample_rate))
        }
        None => (None, None, None, None, None),
    };
    let duration_ms = i64::try_from(meta.duration.as_millis()).unwrap_or(i64::MAX);
    let (track_gain, album_gain) = (meta.gain.track, meta.gain.album);
    let cue = scanned.cue.as_ref();
    let to_i64 = |value: u64| i64::try_from(value).unwrap_or(i64::MAX);
    let cue_path = cue.map(|cue| path_blob(&cue.sheet.path)).transpose()?;
    let values: &[&dyn ToSql] = params![
        root_id,
        path,
        i64::try_from(scanned.file.size).unwrap_or(i64::MAX),
        mtime_ns(scanned.file.mtime),
        status as i64,
        meta.title,
        album_id,
        meta.disc,
        meta.track,
        scanned.meta.is_ok().then_some(duration_ms),
        codec,
        lossless,
        bitrate,
        bits,
        sample_rate,
        track_gain.map(|g| g.db),
        track_gain.and_then(|g| g.peak),
        album_gain.map(|g| g.db),
        album_gain.and_then(|g| g.peak),
        scanned.meta.as_ref().ok().map(match_key),
        cue.map_or(0, |cue| cue.number),
        cue_path,
        cue.map(|cue| to_i64(cue.sheet.size)),
        cue.map(|cue| mtime_ns(cue.sheet.mtime)),
        cue.map(|cue| to_i64(cue.start_ms)),
        cue.and_then(|cue| cue.end_ms).map(to_i64),
        toml::to_string(&Tags { values: &meta.artists })?,
        toml::to_string(&Tags { values: &meta.album_artists })?,
    ];
    let updated = match scanned.existing {
        Some(id) => {
            let id_param: &dyn ToSql = &id;
            let all = values.iter().chain(std::iter::once(&id_param));
            // A lost row may have lost its last reference, and been deleted, since the walk.
            let updated = tx.prepare_cached(UPDATE_TRACK)?.execute(params_from_iter(all))? > 0;
            tx.execute("DELETE FROM track_artists WHERE track_id = ?1", [id])?;
            updated.then_some(id)
        }
        None => None,
    };
    let track_id = match updated {
        Some(id) => id,
        None => {
            tx.prepare_cached(INSERT_TRACK)?.execute(values)?;
            tx.last_insert_rowid()
        }
    };
    link_artists(tx, track_id, &meta.artists, separators)
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Tags<T> {
    values: T,
}

fn link_artists(
    tx: &Transaction<'_>,
    track_id: i64,
    raw: &[String],
    separators: &[String],
) -> Result<()> {
    let artists = split_artists(raw.iter().map(String::as_str), separators);
    for (position, name) in artists.iter().enumerate() {
        tx.prepare_cached(
            "INSERT INTO track_artists (track_id, position, artist_id) VALUES (?1, ?2, ?3)",
        )?
        .execute(params![track_id, i64::try_from(position)?, artist_id(tx, name)?])?;
    }
    Ok(())
}

const INSERT_TRACK: &str = "INSERT INTO tracks (root_id, path, size, mtime_ns, status, title, \
    album_id, disc, track_no, duration_ms, codec, lossless, bitrate_kbps, bits, sample_rate, \
    rg_track_gain, rg_track_peak, rg_album_gain, rg_album_peak, match_key, cue_track, cue_path, \
    cue_size, cue_mtime_ns, start_ms, end_ms, raw_artists, raw_album_artists) \
    VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, \
    ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27, ?28)";

const UPDATE_TRACK: &str = "UPDATE tracks SET root_id = ?1, path = ?2, size = ?3, mtime_ns = ?4, \
    status = ?5, title = ?6, album_id = ?7, disc = ?8, track_no = ?9, duration_ms = ?10, \
    codec = ?11, lossless = ?12, bitrate_kbps = ?13, bits = ?14, sample_rate = ?15, \
    rg_track_gain = ?16, rg_track_peak = ?17, rg_album_gain = ?18, rg_album_peak = ?19, \
    match_key = ?20, cue_track = ?21, cue_path = ?22, cue_size = ?23, cue_mtime_ns = ?24, \
    start_ms = ?25, end_ms = ?26, raw_artists = ?27, raw_album_artists = ?28, lost = NULL WHERE id = ?29";

fn root_id(tx: &Transaction<'_>, path: &[u8]) -> Result<i64> {
    tx.execute("INSERT INTO roots (path) VALUES (?1) ON CONFLICT (path) DO NOTHING", [path])?;
    Ok(tx.query_row("SELECT id FROM roots WHERE path = ?1", [path], |row| row.get(0))?)
}

fn artist_id(tx: &Transaction<'_>, name: &str) -> Result<i64> {
    let key = fold(name);
    tx.prepare_cached(
        "INSERT INTO artists (name, key) VALUES (?1, ?2) ON CONFLICT (key) DO NOTHING",
    )?
    .execute([name, &key])?;
    Ok(tx
        .prepare_cached("SELECT id FROM artists WHERE key = ?1")?
        .query_row([&key], |row| row.get(0))?)
}

/// Groups by album artists when present, else by directory, so that unrelated
/// "Greatest Hits" never merge (reference: mygo-music `internal/local/catalog.go:87-95`).
fn album_id(tx: &Transaction<'_>, title: &str, artists: &[String], dir: &Path) -> Result<i64> {
    let mut key = fold(title).into_bytes();
    if artists.is_empty() {
        key.extend_from_slice(b"\0dir\0");
        key.extend_from_slice(&path_blob(dir)?);
    } else {
        key.extend_from_slice(b"\0artists\0");
        let folded: Vec<String> = artists.iter().map(|name| fold(name)).collect();
        key.extend_from_slice(folded.join("\0").as_bytes());
    }
    let found = tx
        .prepare_cached("SELECT id FROM albums WHERE group_key = ?1")?
        .query_row([&key], |row| row.get(0))
        .optional()?;
    if let Some(id) = found {
        return Ok(id);
    }
    tx.execute("INSERT INTO albums (title, group_key) VALUES (?1, ?2)", params![title, key])?;
    let id = tx.last_insert_rowid();
    for (position, name) in artists.iter().enumerate() {
        tx.execute(
            "INSERT INTO album_artists (album_id, position, artist_id) VALUES (?1, ?2, ?3)",
            params![id, i64::try_from(position)?, artist_id(tx, name)?],
        )?;
    }
    Ok(id)
}

pub fn mtime_ns(mtime: SystemTime) -> i64 {
    mtime
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| i64::try_from(since.as_nanos()).unwrap_or(i64::MAX))
}

#[cfg(unix)]
pub fn path_blob(path: &Path) -> Result<Vec<u8>> {
    use std::os::unix::ffi::OsStrExt;
    Ok(path.as_os_str().as_bytes().to_vec())
}

/// Encoded OS bytes are not stable across Rust versions off unix, so require UTF-8.
#[cfg(not(unix))]
pub fn path_blob(path: &Path) -> Result<Vec<u8>> {
    let text =
        path.to_str().ok_or_else(|| anyhow::anyhow!("non-Unicode path {}", path.display()))?;
    Ok(text.as_bytes().to_vec())
}

/// Inverse of [`path_blob`].
#[cfg(unix)]
pub fn blob_path(blob: Vec<u8>) -> std::path::PathBuf {
    use std::os::unix::ffi::OsStringExt;
    std::ffi::OsString::from_vec(blob).into()
}

#[cfg(not(unix))]
pub fn blob_path(blob: Vec<u8>) -> std::path::PathBuf {
    String::from_utf8_lossy(&blob).into_owned().into()
}

/// The file name of a stored path without its extension; stands in for a missing title.
pub fn file_stem(path: Vec<u8>) -> String {
    let path = blob_path(path);
    path.file_stem().map(|stem| stem.to_string_lossy().into_owned()).unwrap_or_default()
}

/// The codec stored as `name`; `None` for one this version does not name.
pub fn codec_by_name(name: &str) -> Option<Codec> {
    use Codec::*;
    [Mp1, Mp2, Mp3, Aac, Vorbis, Opus, Flac, Alac, Pcm, Ape, WavPack, Tta, Dsd, Wma, Musepack]
        .into_iter()
        .find(|&codec| codec_name(codec) == name)
}

fn codec_name(codec: Codec) -> &'static str {
    match codec {
        Codec::Mp1 => "mp1",
        Codec::Mp2 => "mp2",
        Codec::Mp3 => "mp3",
        Codec::Aac => "aac",
        Codec::Vorbis => "vorbis",
        Codec::Opus => "opus",
        Codec::Flac => "flac",
        Codec::Alac => "alac",
        Codec::Pcm => "pcm",
        Codec::Ape => "ape",
        Codec::WavPack => "wavpack",
        Codec::Tta => "tta",
        Codec::Dsd => "dsd",
        Codec::Wma => "wma",
        Codec::Musepack => "musepack",
        _ => "other",
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::config::DEFAULT_ARTIST_SEPARATORS;
    use crate::store::{MIGRATIONS, migrate};

    fn scanned(path: &str, album: &str, album_artist: Option<&str>) -> Scanned {
        let meta = TrackMeta {
            album: Some(album.into()),
            album_artists: album_artist.into_iter().map(str::to_owned).collect(),
            ..TrackMeta::default()
        };
        let file = FoundFile {
            root: 0,
            path: PathBuf::from(path),
            size: 1,
            mtime: UNIX_EPOCH,
            class: FileClass::Decodable,
        };
        Scanned { root: PathBuf::from("/r"), file, meta: Ok(meta), existing: None, cue: None }
    }

    /// Album ids in input order.
    fn albums(batch: &[Scanned]) -> Vec<i64> {
        let conn = library(batch);
        let mut stmt = conn.prepare("SELECT album_id FROM tracks ORDER BY id").unwrap();
        stmt.query_map([], |row| row.get(0)).unwrap().map(Result::unwrap).collect()
    }

    fn library(batch: &[Scanned]) -> Connection {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate(&mut conn, MIGRATIONS).unwrap();
        let separators: Vec<String> =
            DEFAULT_ARTIST_SEPARATORS.iter().map(|s| (*s).to_owned()).collect();
        upsert(&mut conn, batch, &separators).unwrap();
        conn
    }

    #[test]
    fn splitting_again_uses_original_tags_and_regroups_albums() {
        let mut first = scanned("/r/1", "A", Some("X;Y"));
        first.meta.as_mut().unwrap().artists = vec!["X;Y".into()];
        let mut conn = library(&[first, scanned("/r/2", "A", Some("X / Y"))]);
        let counts = |c: &Connection| {
            c.query_row("SELECT (SELECT count(*) FROM albums), (SELECT count(*) FROM track_artists WHERE track_id=1)",[], |r| Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?))).unwrap()
        };
        assert_eq!(counts(&conn), (1, 2));
        assert!(resplit(&mut conn, &[]).unwrap());
        assert_eq!(counts(&conn), (2, 1));
        assert!(!resplit(&mut conn, &[]).unwrap());
        resplit(&mut conn, &[";".into(), " / ".into()]).unwrap();
        assert_eq!(counts(&conn), (1, 2));
    }

    #[test]
    fn a_reference_added_after_removals_were_decided_wins() {
        let mut conn = library(&[scanned("/r/1", "A", None), scanned("/r/2", "A", None)]);
        crate::playlists::set_favorite(&mut conn, &refs::local(1), None, true).unwrap();
        let vanished = Vanished { unmatched: vec![1, 2], ..Vanished::default() };
        assert_eq!(remove_and_prune(&mut conn, &vanished).unwrap(), (1, 1));
        let rows: Vec<(i64, Option<i64>)> = conn
            .prepare("SELECT id, lost FROM tracks")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(rows, [(1, Some(Lost::Missing as i64))]);
    }

    #[test]
    fn a_row_deleted_since_the_walk_is_written_anew() {
        let mut gone = scanned("/r/1", "A", None);
        gone.existing = Some(7);
        let conn = library(&[gone]);
        let count: i64 =
            conn.query_row("SELECT count(*) FROM tracks", [], |row| row.get(0)).unwrap();
        assert_eq!(count, 1);
    }

    #[test]
    fn album_grouping() {
        // Same title, different album artists: two albums even in one folder.
        let ids =
            albums(&[scanned("/r/d/1", "Hits", Some("X")), scanned("/r/d/2", "Hits", Some("Y"))]);
        assert_ne!(ids[0], ids[1]);
        // No album artist: folders keep albums apart.
        let ids = albums(&[scanned("/r/a/1", "Hits", None), scanned("/r/b/1", "Hits", None)]);
        assert_ne!(ids[0], ids[1]);
        // One album artist across folders, title and artist differing only in case: one album.
        let ids = albums(&[
            scanned("/r/cd1/1", "Album", Some("Z / W")),
            scanned("/r/cd2/1", "album", Some("z / w")),
        ]);
        assert_eq!(ids[0], ids[1]);
    }
}
