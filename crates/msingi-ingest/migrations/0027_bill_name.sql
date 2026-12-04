-- Where a bill's name came from, and when the tracker page was last read for
-- it. Ingestion derives names from Hansard headings, which say "Message
-- Passage Of The Finance Bill"; the bill-names target rewrites those and
-- records that it did.
ALTER TABLE bills
    ADD COLUMN IF NOT EXISTS name_source TEXT,
    ADD COLUMN IF NOT EXISTS name_checked_at TIMESTAMPTZ;
