-- News coverage of bills and topics.
--
-- news_articles holds stories read from Kenyan outlets' RSS feeds: headline,
-- outlet, link, and a short plain-text snippet used only for matching. We
-- never store the article text. An article is linked to a bill or topic only
-- when the model judged it to be about that bill or topic.
CREATE TABLE IF NOT EXISTS news_articles (
    id            UUID        PRIMARY KEY DEFAULT uuid_generate_v4(),
    url           TEXT        NOT NULL UNIQUE,
    title         TEXT        NOT NULL,
    outlet        TEXT        NOT NULL,
    published_at  TIMESTAMPTZ,
    image_url     TEXT,
    snippet       TEXT,
    first_seen_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    search        TSVECTOR    GENERATED ALWAYS AS (
        to_tsvector('english', title || ' ' || COALESCE(snippet, ''))
    ) STORED
);

CREATE INDEX IF NOT EXISTS news_articles_search_idx ON news_articles USING gin (search);
CREATE INDEX IF NOT EXISTS news_articles_published_idx
    ON news_articles ((COALESCE(published_at, first_seen_at)));
CREATE INDEX IF NOT EXISTS news_articles_first_seen_idx ON news_articles (first_seen_at);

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

-- When the bill or topic was last matched. Articles collected after it are
-- the only new candidates, so nothing is judged twice.
ALTER TABLE bills ADD COLUMN IF NOT EXISTS news_checked_at TIMESTAMPTZ;
ALTER TABLE topics ADD COLUMN IF NOT EXISTS news_checked_at TIMESTAMPTZ;
