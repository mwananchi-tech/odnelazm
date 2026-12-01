-- The member's county. For constituency MPs it comes from the profile
-- page's County fact (parsed by the profile import); for senators and
-- women reps it is derived from the listing constituency string at member
-- import ("Senator for Nairobi county" → "Nairobi"). Search matches on it
-- so that "Nairobi" finds every representative of the county.
ALTER TABLE members
    ADD COLUMN IF NOT EXISTS county TEXT;

-- Trigram index for ILIKE search on the county, mirroring the name index.
CREATE INDEX IF NOT EXISTS members_county_trgm_idx
    ON members USING gin (county gin_trgm_ops);
