ALTER TABLE tracks ADD COLUMN raw_artists TEXT;
ALTER TABLE tracks ADD COLUMN raw_album_artists TEXT;

CREATE TABLE artist_index (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    fingerprint BLOB NOT NULL
);
