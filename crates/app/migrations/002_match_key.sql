-- Duration and raw tags of a readable file; with an equal size, marks a moved file.
ALTER TABLE tracks ADD COLUMN match_key BLOB;
