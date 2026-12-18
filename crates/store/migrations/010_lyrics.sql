CREATE TABLE lyric_cache (
    key BLOB PRIMARY KEY NOT NULL,
    written INTEGER NOT NULL,
    expires INTEGER NOT NULL,
    value BLOB NOT NULL
);

CREATE TABLE lyric_overrides (
    ref_id INTEGER PRIMARY KEY REFERENCES track_refs(id),
    offset_ms INTEGER NOT NULL,
    pin BLOB
);

