-- `skipped`: source entries left out of the current pass, as little-endian entry ids.
ALTER TABLE playback_state ADD COLUMN skipped BLOB;
