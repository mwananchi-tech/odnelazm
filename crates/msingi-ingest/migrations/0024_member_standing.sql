-- How each member's service in the current Parliament stands.
--
-- The profile's Status fact records the entry route (Elected or Nominated).
-- Exits live in the profile's "Not currently serving" banner, which names a
-- reason and a date and usually links an official notice. Mzalendo leaves the
-- Status chip at the entry value, so standing_end is the only record that a
-- member died, resigned, was recalled, or otherwise left mid-term.
ALTER TABLE members
    ADD COLUMN IF NOT EXISTS status TEXT,
    ADD COLUMN IF NOT EXISTS standing_end TEXT,
    ADD COLUMN IF NOT EXISTS standing_ended_on DATE,
    ADD COLUMN IF NOT EXISTS standing_note TEXT,
    ADD COLUMN IF NOT EXISTS standing_source_url TEXT;
