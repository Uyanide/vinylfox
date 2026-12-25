//! Disposable source responses and durable per-track choices.

use crate::{refs, release};
use anyhow::{Result, ensure};
use provider::{LyricDocument, Segment, TrackRef};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::time::Duration;

const FOUND_TTL: i64 = 30 * 86400;
const NOT_FOUND_TTL: i64 = 7 * 86400;
const CACHE_MAX_BYTES: i64 = 32 * 1024 * 1024;
const CACHE_MAX_ROWS: i64 = 4096;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Pin {
    pub source: String,
    pub id: String,
    pub label: String,
    pub text: Option<Text>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Text {
    original: String,
    translation: Option<String>,
    segment: Option<(Duration, Option<Duration>)>,
}

impl From<LyricDocument> for Text {
    fn from(doc: LyricDocument) -> Self {
        Self {
            original: doc.original,
            translation: doc.translation,
            segment: doc.segment.map(|s| (s.start, s.end)),
        }
    }
}

impl Pin {
    pub fn document(&self) -> Option<LyricDocument> {
        let text = self.text.as_ref()?;
        Some(LyricDocument {
            id: self.id.clone(),
            original: text.original.clone(),
            translation: text.translation.clone(),
            segment: text.segment.map(|(start, end)| Segment { start, end }),
            ..Default::default()
        })
    }
}

/// Stored tagged: SQL NULL in the column is the automatic choice, so no choice may
/// serialize to JSON `null`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Choice {
    Pinned(Pin),
    Hidden,
}

#[derive(Default, Clone, Debug, PartialEq)]
pub struct Override {
    pub offset: i64,
    pub pin: Option<Choice>,
}

pub fn load(db: &Connection, track: &TrackRef) -> Result<Override> {
    let Some(id) = refs::find(db, track)? else { return Ok(Override::default()) };
    let row = db
        .query_row("SELECT offset_ms,pin FROM lyric_overrides WHERE ref_id=?1", [id], |r| {
            Ok((r.get(0)?, r.get::<_, Option<Vec<u8>>>(1)?))
        })
        .optional()?;
    let Some((offset, pin)) = row else { return Ok(Override::default()) };
    Ok(Override { offset, pin: pin.as_deref().map(serde_json::from_slice).transpose()? })
}

#[derive(Debug, Clone, PartialEq)]
pub enum Edit {
    Offset(i64),
    /// Clears the offset too, as it was tuned to the document before.
    Choose(Option<Choice>),
    Reset,
}

pub fn apply(db: &mut Connection, track: &TrackRef, edit: Edit) -> Result<Override> {
    let tx = db.transaction()?;
    let mut value = load(&tx, track)?;
    match edit {
        Edit::Offset(offset) => value.offset = offset,
        Edit::Choose(pin) if value.pin != pin => value = Override { pin, offset: 0 },
        Edit::Choose(_) => {}
        Edit::Reset => value = Override::default(),
    }
    if value == Override::default() {
        if let Some(id) = refs::find(&tx, track)? {
            tx.execute("DELETE FROM lyric_overrides WHERE ref_id=?1", [id])?;
            release(&tx)?;
        }
    } else {
        let id = refs::ensure(&tx, track, None)?
            .ok_or_else(|| anyhow::anyhow!("unknown lyric track"))?;
        let pin = value.pin.as_ref().map(serde_json::to_vec).transpose()?;
        tx.execute(
            "INSERT INTO lyric_overrides(ref_id,offset_ms,pin) VALUES(?1,?2,?3)
            ON CONFLICT(ref_id) DO UPDATE SET offset_ms=excluded.offset_ms,pin=excluded.pin",
            params![id, value.offset, pin],
        )?;
    }
    tx.commit()?;
    Ok(value)
}

#[derive(Debug, PartialEq)]
pub enum Cached {
    Miss,
    Found(Pin),
}

pub fn forget(db: &Connection, key: &[u8]) -> Result<()> {
    db.execute("DELETE FROM lyric_cache WHERE key=?1", [key])?;
    Ok(())
}

pub fn cached(db: &Connection, key: &[u8], now: i64) -> Result<Option<Cached>> {
    let row = db
        .query_row("SELECT expires,value FROM lyric_cache WHERE key=?1", [key], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, Vec<u8>>(1)?))
        })
        .optional()?;
    let Some((expires, bytes)) = row else { return Ok(None) };
    if expires > now
        && let Ok(value) = serde_json::from_slice::<Option<Pin>>(&bytes)
    {
        return Ok(Some(value.map_or(Cached::Miss, Cached::Found)));
    }
    forget(db, key)?;
    Ok(None)
}

pub fn cache(db: &mut Connection, key: &[u8], answer: Option<&Pin>, now: i64) -> Result<()> {
    let bytes = serde_json::to_vec(&answer)?;
    ensure!(bytes.len() <= CACHE_MAX_BYTES as usize, "oversized lyric cache entry");
    let expires = now.saturating_add(if answer.is_some() { FOUND_TTL } else { NOT_FOUND_TTL });
    let tx = db.transaction()?;
    tx.execute("DELETE FROM lyric_cache WHERE expires<=?1", [now])?;
    tx.execute(
        "INSERT OR REPLACE INTO lyric_cache(key,written,expires,value) VALUES(?1,?2,?3,?4)",
        params![key, now, expires, bytes],
    )?;
    tx.execute(
        "DELETE FROM lyric_cache WHERE rowid IN (
        SELECT id FROM (SELECT rowid AS id, row_number() OVER newest AS n,
            sum(length(value)) OVER newest AS bytes FROM lyric_cache
            WINDOW newest AS (ORDER BY written DESC,rowid DESC))
        WHERE n>?1 OR bytes>?2)",
        [CACHE_MAX_ROWS, CACHE_MAX_BYTES],
    )?;
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn release_and_retarget_keep_the_target_choice() {
        let mut db = crate::fixture::library(&[]);
        let a = refs::local(1);
        let b = refs::local(2);
        apply(&mut db, &a, Edit::Offset(10)).unwrap();
        apply(&mut db, &b, Edit::Offset(20)).unwrap();
        let tx = db.transaction().unwrap();
        refs::retarget(&tx, &a, &b).unwrap();
        release(&tx).unwrap();
        tx.commit().unwrap();
        assert_eq!(load(&db, &b).unwrap().offset, 20);
        assert!(refs::find(&db, &a).unwrap().is_none());
        let tx = db.transaction().unwrap();
        refs::ensure(&tx, &a, None).unwrap();
        refs::retarget(&tx, &b, &a).unwrap();
        tx.commit().unwrap();
        assert_eq!(load(&db, &a).unwrap().offset, 20);
        apply(&mut db, &a, Edit::Reset).unwrap();
        assert!(refs::find(&db, &a).unwrap().is_none());
    }

    #[test]
    fn migrate_and_rollback_failed_adjustment() {
        let mut db = Connection::open_in_memory().unwrap();
        let migrations = crate::MIGRATIONS;
        crate::migrate(&mut db, &migrations[..9]).unwrap();
        crate::migrate(&mut db, migrations).unwrap();
        let track = TrackRef { provider: "remote".into(), id: "a".into() };
        apply(&mut db, &track, Edit::Offset(-100)).unwrap();
        db.execute_batch("CREATE TRIGGER fail BEFORE UPDATE ON lyric_overrides BEGIN SELECT RAISE(ABORT,'full'); END;").unwrap();
        assert!(apply(&mut db, &track, Edit::Offset(-200)).is_err());
        assert_eq!(load(&db, &track).unwrap().offset, -100);
    }

    #[test]
    fn expiry_and_pin_survival_across_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cache.db");
        let mut db = crate::open(&path).unwrap();
        let track = TrackRef { provider: "remote".into(), id: "1".into() };
        let pin = Pin {
            source: "s".into(),
            id: "x".into(),
            label: "song".into(),
            text: Some(LyricDocument { original: "[0:00]a".into(), ..Default::default() }.into()),
        };
        cache(&mut db, b"k", Some(&pin), 0).unwrap();
        apply(&mut db, &track, Edit::Offset(100)).unwrap();
        assert_eq!(
            apply(&mut db, &track, Edit::Choose(Some(Choice::Pinned(pin.clone())))).unwrap().offset,
            0
        );
        drop(db);
        let mut db = crate::open(&path).unwrap();
        assert_eq!(cached(&db, b"k", FOUND_TTL - 1).unwrap(), Some(Cached::Found(pin.clone())));
        assert_eq!(cached(&db, b"k", FOUND_TTL).unwrap(), None);
        assert_eq!(load(&db, &track).unwrap().pin, Some(Choice::Pinned(pin)));
        apply(&mut db, &track, Edit::Choose(Some(Choice::Hidden))).unwrap();
        assert_eq!(load(&db, &track).unwrap().pin, Some(Choice::Hidden));
        cache(&mut db, b"k", None, 0).unwrap();
        assert_eq!(cached(&db, b"k", NOT_FOUND_TTL).unwrap(), None);
    }
}
