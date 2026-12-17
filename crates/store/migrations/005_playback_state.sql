-- The play queue as last saved. `entry_id` is the id the source gave the entry (a playlist
-- entry's row id, ...), stored as the bits of an unsigned 64-bit value.
CREATE TABLE queue_entries (
    position INTEGER PRIMARY KEY,
    entry_id INTEGER NOT NULL,
    ref_id INTEGER NOT NULL REFERENCES track_refs (id)
);

CREATE INDEX queue_entries_ref ON queue_entries (ref_id);

-- Next-Up, in play order: position 0 plays first.
CREATE TABLE queue_stack (
    position INTEGER PRIMARY KEY,
    ref_id INTEGER NOT NULL REFERENCES track_refs (id)
);

CREATE INDEX queue_stack_ref ON queue_stack (ref_id);

-- One row (id 1):
-- - `deck`: the shuffled entry ids as little-endian u64s, one value so a reshuffle
--   rewrites no rows; NULL with shuffle off.
-- - `current_entry`: NULL for a track that came from the stack.
-- - `repeat`: off, all or one.
-- - `binding`: the source the queue follows, as TOML.
CREATE TABLE playback_state (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    cursor INTEGER,
    detached INTEGER NOT NULL DEFAULT 0,
    deck BLOB,
    deck_cursor INTEGER,
    deck_detached INTEGER NOT NULL DEFAULT 0,
    current_ref INTEGER REFERENCES track_refs (id),
    current_entry INTEGER,
    position_ms INTEGER NOT NULL DEFAULT 0,
    volume REAL NOT NULL DEFAULT 1.0,
    repeat TEXT NOT NULL DEFAULT 'off',
    shuffle INTEGER NOT NULL DEFAULT 0,
    binding TEXT
);
