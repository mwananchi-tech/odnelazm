-- Per-section video timestamps for a sitting's archived stream, derived by
-- aligning the official transcript's section boundaries against the
-- auto-generated caption timeline (sitting_transcript_segments). Bunge Hub
-- renders these as tap-to-seek chips on section and subsection headers.
--
-- Rows exist only for confidently aligned boundaries: a section without a
-- row simply shows no chip ("timestamp pending"), never a wrong jump.
-- A re-alignment replaces the sitting's rows wholesale — fresh is truth,
-- matching the segments cache.
CREATE TABLE IF NOT EXISTS sitting_section_timestamps (
    id               UUID   PRIMARY KEY DEFAULT uuid_generate_v4(),
    sitting_id       UUID   NOT NULL REFERENCES sittings(id) ON DELETE CASCADE,
    section_type     TEXT   NOT NULL,
    subsection_title TEXT,
    start_ms         BIGINT NOT NULL,
    created_at       TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE UNIQUE INDEX IF NOT EXISTS sitting_section_timestamps_identity_unique
    ON sitting_section_timestamps (sitting_id, section_type, subsection_title)
    NULLS NOT DISTINCT;

CREATE INDEX IF NOT EXISTS sitting_section_timestamps_sitting_idx
    ON sitting_section_timestamps (sitting_id);
