-- Lossy bitrates and lengths come from the engine's measure: an impossible mtime makes the
-- next sync read those files again.
UPDATE tracks SET mtime_ns = -1 WHERE lossless = 0;
