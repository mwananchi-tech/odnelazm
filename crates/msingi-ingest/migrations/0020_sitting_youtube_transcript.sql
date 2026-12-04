-- Auto-generated transcript of the sitting's archived YouTube live stream,
-- fetched by the youtube enrichment target. The stream link itself lives in
-- sittings.youtube_url (0011); the transcript is a separate column so a link
-- can land even when captions are missing or temporarily unavailable, and
-- the fetched_at timestamp distinguishes "no captions yet" from "not tried".
ALTER TABLE sittings
    ADD COLUMN IF NOT EXISTS youtube_transcript TEXT,
    ADD COLUMN IF NOT EXISTS youtube_transcript_fetched_at TIMESTAMPTZ;
