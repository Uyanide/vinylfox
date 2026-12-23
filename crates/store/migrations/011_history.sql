-- Plays, oldest first. The snapshot columns are as in `track_refs`, but filled for library
-- tracks too: a play is not a reference, so it outlives the track it names.
--
-- Entry ids are held outside the store (the queue's entries), hence AUTOINCREMENT.
CREATE TABLE history (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    played_at INTEGER NOT NULL,
    provider TEXT NOT NULL,
    track_id TEXT NOT NULL,
    title TEXT,
    artists TEXT,
    album TEXT,
    duration_ms INTEGER
);

CREATE INDEX history_track ON history (provider, track_id);

-- `history` marks the built-in playlist whose entries come from the table above; its name
-- comes from the UI strings.
ALTER TABLE playlists ADD COLUMN history INTEGER NOT NULL DEFAULT 0;

INSERT INTO playlists (history) VALUES (1);
