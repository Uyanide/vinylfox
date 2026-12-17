-- Tracks of any provider that something points at; a row lives only while referenced.
--
-- A local `track_id` is the decimal `tracks.id`. The snapshot columns describe tracks of
-- other providers as they were when referenced; `artists` joins names with U+001F.
CREATE TABLE track_refs (
    id INTEGER PRIMARY KEY,
    provider TEXT NOT NULL,
    track_id TEXT NOT NULL,
    title TEXT,
    artists TEXT,
    album TEXT,
    duration_ms INTEGER,
    UNIQUE (provider, track_id)
);

-- Playlist and entry ids are held outside the store (the queue's binding and entries), so
-- they are AUTOINCREMENT: a deleted row's id never comes back naming another one.
--
-- `favorites` marks the one built-in playlist, whose name comes from the UI strings.
-- `filter` is a smart playlist's filter set as TOML; NULL for a list of entries.
CREATE TABLE playlists (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT UNIQUE,
    favorites INTEGER NOT NULL DEFAULT 0,
    filter TEXT
);

INSERT INTO playlists (favorites) VALUES (1);

CREATE TABLE playlist_entries (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    playlist_id INTEGER NOT NULL REFERENCES playlists (id) ON DELETE CASCADE,
    position INTEGER NOT NULL,
    ref_id INTEGER NOT NULL REFERENCES track_refs (id)
);

CREATE INDEX playlist_entries_playlist ON playlist_entries (playlist_id, position);
CREATE INDEX playlist_entries_ref ON playlist_entries (ref_id);

-- A vanished track kept for its references: 1 missing, 2 broken; NULL while present.
ALTER TABLE tracks ADD COLUMN lost INTEGER;
