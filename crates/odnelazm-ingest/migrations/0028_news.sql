-- News coverage of bills and topics.
--
-- Articles come from the GDELT DOC API and are linked only when the model
-- judged them to be about that bill or topic. We keep the headline, outlet
-- and link, never the article text.
CREATE TABLE IF NOT EXISTS news_articles (
    id            UUID        PRIMARY KEY DEFAULT uuid_generate_v4(),
    url           TEXT        NOT NULL UNIQUE,
    title         TEXT        NOT NULL,
    domain        TEXT        NOT NULL,
    published_at  TIMESTAMPTZ,
    image_url     TEXT,
    language      TEXT,
    source        TEXT        NOT NULL DEFAULT 'gdelt',
    first_seen_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX IF NOT EXISTS news_articles_published_idx ON news_articles (published_at DESC);

CREATE TABLE IF NOT EXISTS bill_news (
    bill_id    UUID        NOT NULL REFERENCES bills(id) ON DELETE CASCADE,
    article_id UUID        NOT NULL REFERENCES news_articles(id) ON DELETE CASCADE,
    model      TEXT        NOT NULL,
    linked_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (bill_id, article_id)
);

CREATE INDEX IF NOT EXISTS bill_news_article_idx ON bill_news (article_id);

CREATE TABLE IF NOT EXISTS topic_news (
    topic_id   UUID        NOT NULL REFERENCES topics(id) ON DELETE CASCADE,
    article_id UUID        NOT NULL REFERENCES news_articles(id) ON DELETE CASCADE,
    model      TEXT        NOT NULL,
    linked_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (topic_id, article_id)
);

CREATE INDEX IF NOT EXISTS topic_news_article_idx ON topic_news (article_id);

-- When the search last ran, found or not, so a quiet bill is not searched
-- again every night.
ALTER TABLE bills ADD COLUMN IF NOT EXISTS news_checked_at TIMESTAMPTZ;
ALTER TABLE topics ADD COLUMN IF NOT EXISTS news_checked_at TIMESTAMPTZ;
