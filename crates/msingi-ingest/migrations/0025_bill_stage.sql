-- Where a bill stands, from the mzalendo bill tracker.
--
-- Our bills are discovered from Hansard, which only ever shows debate
-- stages. The tracker is the only source that says a bill was withdrawn,
-- passed both Houses, or signed into law, so its verdict is stored here.
ALTER TABLE bills
    ADD COLUMN IF NOT EXISTS tracker_url TEXT,
    ADD COLUMN IF NOT EXISTS stage TEXT,
    ADD COLUMN IF NOT EXISTS stage_kind TEXT,
    ADD COLUMN IF NOT EXISTS stage_date DATE,
    ADD COLUMN IF NOT EXISTS stage_history JSONB,
    ADD COLUMN IF NOT EXISTS stage_checked_at TIMESTAMPTZ;

-- The bills page filters on stage_kind, newest year first.
CREATE INDEX IF NOT EXISTS bills_stage_kind_idx
    ON bills (stage_kind, year DESC);
