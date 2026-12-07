-- Local library index. Paths are BLOBs: raw OS bytes on unix, UTF-8 elsewhere.
--
-- Ids held outside the store (search index, track refs) are AUTOINCREMENT, so a deleted
-- row's id never comes back naming another one.

CREATE TABLE roots (
    id INTEGER PRIMARY KEY,
    path BLOB NOT NULL UNIQUE
);

-- `key` is the case-folded name; `name` keeps the first spelling seen.
CREATE TABLE artists (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL,
    key TEXT NOT NULL UNIQUE
);

-- `group_key` encodes title + album artists, or title + directory without album artist.
CREATE TABLE albums (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    title TEXT NOT NULL,
    group_key BLOB NOT NULL UNIQUE
);

CREATE TABLE album_artists (
    album_id INTEGER NOT NULL REFERENCES albums (id) ON DELETE CASCADE,
    position INTEGER NOT NULL,
    artist_id INTEGER NOT NULL REFERENCES artists (id),
    PRIMARY KEY (album_id, position)
);

-- `cue_track` is 0 for a whole file. `status`: 0 ok, 1 unsupported, 2 unreadable.
CREATE TABLE tracks (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    root_id INTEGER NOT NULL REFERENCES roots (id),
    path BLOB NOT NULL,
    cue_track INTEGER NOT NULL DEFAULT 0,
    size INTEGER NOT NULL,
    mtime_ns INTEGER NOT NULL,
    status INTEGER NOT NULL,
    title TEXT,
    album_id INTEGER REFERENCES albums (id),
    disc INTEGER,
    track_no INTEGER,
    duration_ms INTEGER,
    codec TEXT,
    lossless INTEGER,
    bitrate_kbps INTEGER,
    bits INTEGER,
    sample_rate INTEGER,
    rg_track_gain REAL,
    rg_track_peak REAL,
    rg_album_gain REAL,
    rg_album_peak REAL,
    UNIQUE (path, cue_track)
);

CREATE INDEX tracks_album ON tracks (album_id);
CREATE INDEX tracks_root ON tracks (root_id);

CREATE TABLE track_artists (
    track_id INTEGER NOT NULL REFERENCES tracks (id) ON DELETE CASCADE,
    position INTEGER NOT NULL,
    artist_id INTEGER NOT NULL REFERENCES artists (id),
    PRIMARY KEY (track_id, position)
);

CREATE INDEX track_artists_artist ON track_artists (artist_id);
CREATE INDEX album_artists_artist ON album_artists (artist_id);
