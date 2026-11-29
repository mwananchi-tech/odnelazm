-- Timestamped caption segments from the sitting's archived YouTube stream,
-- one row per caption event (typically a 2-5 second word group). This is
-- the canonical form of the transcript: `sittings.youtube_transcript` is
-- the flattened reading text derived from these rows, and Bunge Hub uses
-- start_ms to seek the embedded stream to any moment.
--
-- A re-fetch replaces the sitting's segments wholesale within the same
-- transaction as the link/text write: segments are a source-fetched cache,
-- not derived projections, so fresh-is-truth applies.
CREATE TABLE IF NOT EXISTS sitting_transcript_segments (
    sitting_id UUID   NOT NULL REFERENCES sittings(id) ON DELETE CASCADE,
    start_ms  BIGINT  NOT NULL,
    text      TEXT    NOT NULL,
    PRIMARY KEY (sitting_id, start_ms)
);

CREATE INDEX IF NOT EXISTS sitting_transcript_segments_sitting_idx
    ON sitting_transcript_segments (sitting_id);
