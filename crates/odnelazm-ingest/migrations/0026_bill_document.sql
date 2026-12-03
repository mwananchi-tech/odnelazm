-- The parliament.go.ke file mzalendo read a bill's record from.
--
-- The tracker page names its source document. For most bills that is the
-- bill's own text; for the rest it is the Bills Tracker, which lists progress
-- rather than the text. document_kind says which, so the app never labels a
-- tracker PDF as the bill.
ALTER TABLE bills
    ADD COLUMN IF NOT EXISTS document_url TEXT,
    ADD COLUMN IF NOT EXISTS document_kind TEXT,
    ADD COLUMN IF NOT EXISTS document_checked_at TIMESTAMPTZ;
