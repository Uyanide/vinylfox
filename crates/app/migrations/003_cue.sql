-- CUE virtual tracks: the sheet they come from and their part of the audio file at `path`.
-- `end_ms` is NULL when the track runs to the end of the file.
ALTER TABLE tracks ADD COLUMN cue_path BLOB;
ALTER TABLE tracks ADD COLUMN cue_size INTEGER;
ALTER TABLE tracks ADD COLUMN cue_mtime_ns INTEGER;
ALTER TABLE tracks ADD COLUMN start_ms INTEGER;
ALTER TABLE tracks ADD COLUMN end_ms INTEGER;
