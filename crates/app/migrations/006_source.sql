-- `source`: what the queue plays, as TOML: its kind, a name snapshot and, for a playlist,
-- the id that binds the queue to it.
ALTER TABLE playback_state RENAME COLUMN binding TO source;
