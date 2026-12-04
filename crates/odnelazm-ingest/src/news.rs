//! News coverage for bills and topics.
//!
//! Kenyan outlets publish RSS feeds of their latest stories. `news-feeds`
//! reads them and keeps each headline, link and a short plain-text snippet.
//! `news` then matches bills and topics against what has been collected and
//! asks a model which matches are really about that bill or topic, since
//! words alone pull in other years' bills and stories that only share terms.
//! Only the headline, outlet and link are shown; the snippet exists for
//! matching.

use std::sync::LazyLock;

use chrono::{DateTime, Duration, NaiveDate, Utc};
use quick_xml::events::Event;
use regex::Regex;
use uuid::Uuid;

/// Candidates shown to the model per subject.
pub const MAX_CANDIDATES: usize = 20;

/// Articles linked per subject per run.
pub const MAX_LINKED: usize = 8;

/// Paged feeds (WordPress holds ten stories a page) are read back until
/// this far.
pub const FEED_LOOKBACK_HOURS: i64 = 36;

/// Most pages read from one paged feed.
pub const MAX_FEED_PAGES: u32 = 10;

const SUMMARY_CHARS: usize = 1500;
const SNIPPET_CHARS: usize = 400;

/// An outlet and where its feeds are. Feeds the homepage advertises are
/// found by autodiscovery; `feeds` lists the ones it does not advertise.
#[derive(Debug, Clone, Copy)]
pub struct Outlet {
    pub name: &'static str,
    pub homepage: &'static str,
    pub feeds: &'static [&'static str],
}

/// Kenyan outlets with working RSS feeds.
pub const OUTLETS: &[Outlet] = &[
    Outlet {
        name: "Nation",
        homepage: "https://nation.africa/kenya",
        feeds: &["https://nation.africa/kenya/rss.xml"],
    },
    Outlet {
        name: "The Standard",
        homepage: "https://www.standardmedia.co.ke/",
        feeds: &[
            "https://www.standardmedia.co.ke/rss/headlines.php",
            "https://www.standardmedia.co.ke/rss/politics.php",
            "https://www.standardmedia.co.ke/rss/kenya.php",
        ],
    },
    Outlet {
        name: "Citizen Digital",
        homepage: "https://www.citizen.digital/",
        feeds: &[],
    },
    Outlet {
        name: "Capital FM",
        homepage: "https://www.capitalfm.co.ke/news/",
        feeds: &["https://www.capitalfm.co.ke/news/feed/"],
    },
    Outlet {
        name: "KBC",
        homepage: "https://www.kbc.co.ke/",
        feeds: &["https://www.kbc.co.ke/feed/"],
    },
    Outlet {
        name: "People Daily",
        homepage: "https://www.pd.co.ke/",
        feeds: &[],
    },
    Outlet {
        name: "Kenyans.co.ke",
        homepage: "https://www.kenyans.co.ke/",
        feeds: &[],
    },
    Outlet {
        name: "Tuko",
        homepage: "https://www.tuko.co.ke/",
        feeds: &[],
    },
];

static RE_NAME_YEAR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:,\s*(?:19|20)\d{2}\b.*|\s+(?:19|20)\d{2})$").expect("invalid name year regex")
});
static RE_WORD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[A-Za-z0-9]+").expect("invalid word regex"));
static RE_INDEX_LIST: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\[\s*(?:\d+\s*(?:,\s*\d+\s*)*)?\]").expect("invalid index list regex")
});
static RE_FEED_LINK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)<link\b[^>]*type\s*=\s*["']application/(?:rss|atom)\+xml["'][^>]*>"#)
        .expect("invalid feed link regex")
});
static RE_HREF: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)\bhref\s*=\s*["']([^"']+)["']"#).expect("invalid href regex")
});

/// Words that carry no search value in a topic title.
const STOPWORDS: &[&str] = &[
    "the",
    "and",
    "for",
    "from",
    "with",
    "into",
    "its",
    "their",
    "this",
    "that",
    "over",
    "under",
    "request",
    "requests",
    "statement",
    "statements",
    "question",
    "questions",
    "status",
    "need",
    "measures",
];

/// What a search is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NewsSubjectKind {
    Bill,
    Topic,
}

impl NewsSubjectKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Bill => "bill",
            Self::Topic => "topic",
        }
    }
}

/// A bill or topic to find coverage for.
#[derive(Debug, Clone)]
pub struct NewsSubject {
    pub kind: NewsSubjectKind,
    pub id: Uuid,
    /// Bill name or topic title.
    pub name: String,
    pub house: String,
    pub summary: Option<String>,
    /// First and last sitting it came up in. Equal for a topic.
    pub first_date: NaiveDate,
    pub last_date: NaiveDate,
    /// When it was last matched. Only articles collected since then are new.
    pub checked_at: Option<DateTime<Utc>>,
}

/// One story from a feed.
#[derive(Debug, Clone, PartialEq)]
pub struct NewsArticle {
    pub url: String,
    pub title: String,
    pub outlet: String,
    pub published_at: Option<DateTime<Utc>>,
    pub image_url: Option<String>,
    /// Plain-text start of the feed's description, used for matching only.
    pub snippet: Option<String>,
}

/// How a subject is matched against collected articles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MatchTerms {
    /// An exact phrase, for bill names.
    Phrase(String),
    /// Content words of a topic title; an article must contain at least two.
    Words(Vec<String>),
}

/// The match terms for a subject, or None when the name has nothing to
/// match on.
pub fn match_terms(subject: &NewsSubject) -> Option<MatchTerms> {
    match subject.kind {
        NewsSubjectKind::Bill => bill_phrase(&subject.name).map(MatchTerms::Phrase),
        NewsSubjectKind::Topic => topic_words(&subject.name).map(MatchTerms::Words),
    }
}

/// A bill's name as an exact phrase: no leading "The", no year or number
/// qualifier, punctuation dropped. "The Finance Bill, 2025" is "Finance Bill".
pub fn bill_phrase(name: &str) -> Option<String> {
    let name = RE_NAME_YEAR.replace(name.trim(), "");
    let mut words: Vec<&str> = RE_WORD.find_iter(&name).map(|m| m.as_str()).collect();
    if words
        .first()
        .is_some_and(|word| word.eq_ignore_ascii_case("the"))
    {
        words.remove(0);
    }
    (words.len() >= 2).then(|| words.join(" "))
}

/// Up to six content words of a topic title. Titles are descriptive
/// ("Delayed Issuance Of Passports") and headlines rarely repeat them, so
/// matching asks for any two of these words rather than the phrase.
pub fn topic_words(title: &str) -> Option<Vec<String>> {
    let mut words: Vec<String> = Vec::new();
    for word in RE_WORD.find_iter(title) {
        let word = word.as_str().to_lowercase();
        if word.len() < 3
            || word.chars().all(|c| c.is_ascii_digit())
            || STOPWORDS.contains(&word.as_str())
            || words.contains(&word)
        {
            continue;
        }
        words.push(word);
        if words.len() == 6 {
            break;
        }
    }
    (words.len() >= 2).then_some(words)
}

/// The publication dates to match within. A bill's coverage runs from shortly
/// before its first debate to a while after its last; a topic's clusters
/// around its one sitting. The end is exclusive.
pub fn match_window(subject: &NewsSubject) -> (NaiveDate, NaiveDate) {
    let (before, after) = match subject.kind {
        NewsSubjectKind::Bill => (30, 60),
        NewsSubjectKind::Topic => (3, 21),
    };
    (
        subject.first_date - Duration::days(before),
        subject.last_date + Duration::days(after),
    )
}

/// The feeds a homepage advertises through `<link rel="alternate">`, made
/// absolute. Comment feeds are skipped.
pub fn discover_feeds(html: &str, base: &str) -> Vec<String> {
    let Ok(base) = url::Url::parse(base) else {
        return Vec::new();
    };
    let mut feeds = Vec::new();
    for tag in RE_FEED_LINK.find_iter(html) {
        let Some(href) = RE_HREF.captures(tag.as_str()).map(|c| c[1].to_owned()) else {
            continue;
        };
        if href.to_lowercase().contains("comments") {
            continue;
        }
        if let Ok(url) = base.join(&href.replace("&amp;", "&")) {
            let url = url.to_string();
            if !feeds.contains(&url) {
                feeds.push(url);
            }
        }
    }
    feeds
}

/// A parsed feed.
#[derive(Debug, Default)]
pub struct ParsedFeed {
    pub items: Vec<NewsArticle>,
}

#[derive(Default)]
struct ItemDraft {
    title: String,
    link: String,
    guid: String,
    date: String,
    description: String,
    image: Option<String>,
}

/// Parse an RSS 2.0 or Atom feed. Items with no title or link are dropped.
pub fn parse_feed(xml: &str, outlet: &str) -> Result<ParsedFeed, quick_xml::Error> {
    // Text is not trimmed per event: an entity splits the text around it, and
    // trimming each piece would eat the spaces beside it.
    let mut reader = quick_xml::Reader::from_str(xml);

    let mut feed = ParsedFeed::default();
    let mut item: Option<ItemDraft> = None;
    // The open element whose text we keep, and the text so far.
    let mut field: Option<String> = None;
    let mut text = String::new();

    loop {
        match reader.read_event()? {
            Event::Start(e) => {
                let name = String::from_utf8_lossy(e.local_name().as_ref()).to_lowercase();
                match name.as_str() {
                    "item" | "entry" => item = Some(ItemDraft::default()),
                    "title" | "link" | "guid" | "id" | "pubdate" | "published" | "updated"
                    | "date" | "description" | "summary" => {
                        // Atom links carry the URL in href.
                        if name == "link"
                            && let Some(href) = attribute(&e, b"href")
                            && let Some(draft) = item.as_mut()
                            && draft.link.is_empty()
                        {
                            draft.link = href;
                        }
                        field = Some(name);
                        text.clear();
                    }
                    _ => image_from(&e, &name, item.as_mut()),
                }
            }
            Event::Empty(e) => {
                let name = String::from_utf8_lossy(e.local_name().as_ref()).to_lowercase();
                if name == "link" {
                    if let Some(draft) = item.as_mut()
                        && draft.link.is_empty()
                        && attribute(&e, b"rel").is_none_or(|rel| rel == "alternate")
                        && let Some(href) = attribute(&e, b"href")
                    {
                        draft.link = href;
                    }
                } else {
                    image_from(&e, &name, item.as_mut());
                }
            }
            Event::Text(e) => {
                if field.is_some() {
                    text.push_str(&e.xml_content().unwrap_or_default());
                }
            }
            Event::CData(e) => {
                if field.is_some() {
                    text.push_str(&String::from_utf8_lossy(&e));
                }
            }
            Event::GeneralRef(e) => {
                if field.is_some() {
                    if let Ok(Some(ch)) = e.resolve_char_ref() {
                        text.push(ch);
                    } else {
                        let name = e.decode().unwrap_or_default();
                        match quick_xml::escape::resolve_xml_entity(&name) {
                            Some(value) => text.push_str(value),
                            None => {
                                text.push('&');
                                text.push_str(&name);
                                text.push(';');
                            }
                        }
                    }
                }
            }
            Event::End(e) => {
                let name = String::from_utf8_lossy(e.local_name().as_ref()).to_lowercase();
                if name == "item" || name == "entry" {
                    if let Some(draft) = item.take()
                        && let Some(article) = finish_item(draft, outlet)
                    {
                        feed.items.push(article);
                    }
                } else if field.as_deref() == Some(name.as_str()) {
                    let value = std::mem::take(&mut text);
                    let value = value.trim().to_owned();
                    match (item.as_mut(), name.as_str()) {
                        (Some(draft), "title") if draft.title.is_empty() => draft.title = value,
                        (Some(draft), "link") if draft.link.is_empty() => draft.link = value,
                        (Some(draft), "guid" | "id") => draft.guid = value,
                        (Some(draft), "pubdate" | "published" | "date") => draft.date = value,
                        (Some(draft), "updated") if draft.date.is_empty() => draft.date = value,
                        (Some(draft), "description" | "summary")
                            if draft.description.is_empty() =>
                        {
                            draft.description = value
                        }
                        _ => {}
                    }
                    field = None;
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    Ok(feed)
}

fn attribute(e: &quick_xml::events::BytesStart<'_>, key: &[u8]) -> Option<String> {
    e.try_get_attribute(key)
        .ok()
        .flatten()
        .and_then(|a| a.unescape_value().ok().map(|v| v.trim().to_owned()))
        .filter(|v| !v.is_empty())
}

/// Take a story's picture from `media:content`, `media:thumbnail` or an
/// image `enclosure`.
fn image_from(e: &quick_xml::events::BytesStart<'_>, name: &str, item: Option<&mut ItemDraft>) {
    let Some(draft) = item else {
        return;
    };
    if draft.image.is_some() {
        return;
    }
    let is_image = match name {
        "content" | "thumbnail" => attribute(e, b"medium")
            .map(|m| m == "image")
            .or_else(|| attribute(e, b"type").map(|t| t.starts_with("image/")))
            .unwrap_or(name == "thumbnail"),
        "enclosure" => attribute(e, b"type").is_some_and(|t| t.starts_with("image/")),
        _ => false,
    };
    if is_image {
        draft.image = attribute(e, b"url").filter(|u| u.starts_with("http"));
    }
}

fn finish_item(draft: ItemDraft, outlet: &str) -> Option<NewsArticle> {
    let title = plain_text(&draft.title);
    let link = if draft.link.starts_with("http") {
        draft.link
    } else if draft.guid.starts_with("http") {
        draft.guid
    } else {
        return None;
    };
    if title.is_empty() {
        return None;
    }
    let snippet = plain_text(&draft.description);
    let snippet = (!snippet.is_empty()).then(|| truncate(&snippet, SNIPPET_CHARS));
    Some(NewsArticle {
        url: link.trim().to_owned(),
        title,
        outlet: outlet.to_owned(),
        published_at: parse_feed_date(&draft.date),
        image_url: draft.image,
        snippet,
    })
}

/// HTML from a feed field as plain text: tags dropped, entities decoded,
/// whitespace collapsed.
fn plain_text(html: &str) -> String {
    if !html.contains('<') && !html.contains('&') {
        return html.split_whitespace().collect::<Vec<_>>().join(" ");
    }
    let fragment = scraper::Html::parse_fragment(html);
    let text: String = fragment.root_element().text().collect::<Vec<_>>().join(" ");
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn truncate(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((end, _)) => text[..end].to_owned(),
        None => text.to_owned(),
    }
}

/// Feed dates come as RFC 2822 (RSS), RFC 3339 (Atom), or ISO 8601 with an
/// offset that has no colon (`2026-12-04T10:22:58+0300`).
pub fn parse_feed_date(value: &str) -> Option<DateTime<Utc>> {
    let value = value.trim();
    DateTime::parse_from_rfc2822(value)
        .or_else(|_| DateTime::parse_from_rfc3339(value))
        .or_else(|_| DateTime::parse_from_str(value, "%Y-%m-%dT%H:%M:%S%z"))
        .ok()
        .map(|d| d.with_timezone(&Utc))
}

/// The URL of a paged feed's page `n` (WordPress `?paged=N`).
pub fn feed_page_url(feed: &str, page: u32) -> String {
    match url::Url::parse(feed) {
        Ok(mut url) => {
            url.query_pairs_mut()
                .append_pair("paged", &page.to_string());
            url.to_string()
        }
        Err(_) => feed.to_owned(),
    }
}

/// Ask which candidates are about the subject. The reply is a JSON array of
/// candidate numbers.
pub fn relevance_prompt(subject: &NewsSubject, candidates: &[NewsArticle]) -> String {
    let summary = subject
        .summary
        .as_deref()
        .map(|s| truncate(s, SUMMARY_CHARS))
        .unwrap_or_else(|| "No summary available.".to_owned());
    let (label, thing, when) = match subject.kind {
        NewsSubjectKind::Bill => (
            "Bill",
            "bill",
            if subject.first_date == subject.last_date {
                format!("Debated on {}", subject.first_date)
            } else {
                format!(
                    "Debated between {} and {}",
                    subject.first_date, subject.last_date
                )
            },
        ),
        NewsSubjectKind::Topic => (
            "Matter raised",
            "matter",
            format!("Raised on {}", subject.first_date),
        ),
    };

    let mut list = String::new();
    for (index, article) in candidates.iter().enumerate() {
        let date = article
            .published_at
            .map(|d| d.date_naive().to_string())
            .unwrap_or_else(|| "date unknown".to_owned());
        list.push_str(&format!(
            "{}. {} ({}, {})\n",
            index + 1,
            article.title,
            article.outlet,
            date
        ));
        if let Some(snippet) = &article.snippet {
            list.push_str(&format!("   {}\n", truncate(snippet, 200)));
        }
    }

    format!(
        "You are checking news coverage for Bunge Hub, a site about the Parliament of Kenya.\n\n\
         {label}: {name}\n\
         House: {house}\n\
         {when}\n\
         What happened in Parliament:\n{summary}\n\n\
         Candidate news articles:\n{list}\n\
         Which articles report on this specific {thing}? Keep an article only if it is mainly \
         about this {thing}, or reports what Parliament or the government did about it. Drop \
         articles about a different bill or issue with a similar name, the same bill from a \
         different year, and stories that only share a few words. When unsure, drop it.\n\n\
         Reply with only a JSON array of the article numbers to keep, such as [1, 4]. \
         Reply [] if none fit.",
        name = subject.name,
        house = subject.house,
    )
}

/// The candidates the model kept, as zero-based indexes. None when the reply
/// holds no number list, so the subject is retried rather than recorded as
/// having no coverage.
pub fn parse_relevance(reply: &str, candidates: usize) -> Option<Vec<usize>> {
    let list = RE_INDEX_LIST.find_iter(reply).last()?;
    let numbers: Vec<usize> = serde_json::from_str(list.as_str()).ok()?;
    let mut kept: Vec<usize> = Vec::new();
    for number in numbers {
        if (1..=candidates).contains(&number) && !kept.contains(&(number - 1)) {
            kept.push(number - 1);
        }
    }
    kept.truncate(MAX_LINKED);
    Some(kept)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn date(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    fn subject(kind: NewsSubjectKind, name: &str, first: &str, last: &str) -> NewsSubject {
        NewsSubject {
            kind,
            id: Uuid::nil(),
            name: name.to_owned(),
            house: "National Assembly".to_owned(),
            summary: Some("The House debated it.".to_owned()),
            first_date: date(first),
            last_date: date(last),
            checked_at: None,
        }
    }

    #[test]
    fn bill_phrase_drops_the_year_and_number() {
        assert_eq!(
            bill_phrase("The Finance Bill, 2025").as_deref(),
            Some("Finance Bill")
        );
        assert_eq!(
            bill_phrase("Supplementary Appropriation Bill, 2024 (No. 2)").as_deref(),
            Some("Supplementary Appropriation Bill")
        );
        assert_eq!(
            bill_phrase("Kenya Roads (Amendment) Bill").as_deref(),
            Some("Kenya Roads Amendment Bill")
        );
        assert_eq!(
            bill_phrase("Kenya Vision 2030 Delivery Board Bill").as_deref(),
            Some("Kenya Vision 2030 Delivery Board Bill")
        );
        assert_eq!(bill_phrase("The Bill"), None);
    }

    #[test]
    fn topic_words_keep_content_words() {
        assert_eq!(
            topic_words("Delayed Issuance Of Passports"),
            Some(vec![
                "delayed".to_owned(),
                "issuance".to_owned(),
                "passports".to_owned()
            ])
        );
        assert_eq!(
            topic_words(
                "Requests For Statements Delay In Operationalisation Of Administrative Units In Kisumu Central"
            )
            .map(|w| w.join(" ")),
            Some("delay operationalisation administrative units kisumu central".to_owned())
        );
        assert_eq!(topic_words("0217000 E-"), None);
    }

    #[test]
    fn match_terms_use_a_phrase_for_bills_only() {
        let bill = subject(
            NewsSubjectKind::Bill,
            "The Finance Bill, 2025",
            "2025-05-01",
            "2025-06-20",
        );
        assert_eq!(
            match_terms(&bill),
            Some(MatchTerms::Phrase("Finance Bill".to_owned()))
        );
        let topic = subject(
            NewsSubjectKind::Topic,
            "Planned Importation Of Sugar",
            "2025-03-04",
            "2025-03-04",
        );
        assert!(matches!(match_terms(&topic), Some(MatchTerms::Words(w)) if w.len() == 3));
    }

    #[test]
    fn match_window_brackets_the_debate() {
        let bill = subject(
            NewsSubjectKind::Bill,
            "Finance Bill",
            "2025-05-01",
            "2025-06-20",
        );
        assert_eq!(
            match_window(&bill),
            (date("2025-04-01"), date("2025-08-19"))
        );
        let topic = subject(
            NewsSubjectKind::Topic,
            "Sugar imports",
            "2026-11-25",
            "2026-11-25",
        );
        assert_eq!(
            match_window(&topic),
            (date("2026-11-22"), date("2026-12-16"))
        );
    }

    #[test]
    fn discover_feeds_finds_advertised_feeds() {
        let html = r#"<head>
            <link rel="alternate" type="application/rss+xml" title="People Daily &raquo; Feed" href="https://peopledaily.digital/feed" />
            <link rel="alternate" type="application/rss+xml" title="Comments Feed" href="https://peopledaily.digital/comments/feed" />
            <link type="application/rss+xml" href="/rss/all.rss" rel="alternate">
            <link rel="stylesheet" href="/style.css">
        </head>"#;
        assert_eq!(
            discover_feeds(html, "https://www.tuko.co.ke/"),
            vec![
                "https://peopledaily.digital/feed".to_owned(),
                "https://www.tuko.co.ke/rss/all.rss".to_owned()
            ]
        );
    }

    // Trimmed from the Capital FM (WordPress) feed.
    const WORDPRESS_RSS: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:media="http://search.yahoo.com/mrss/" xmlns:dc="http://purl.org/dc/elements/1.1/">
<channel>
  <title>Capital News</title>
  <generator>https://wordpress.org/?v=6.8</generator>
  <item>
    <title>MPs approve Finance Bill &#8211; what changes</title>
    <link>https://www.capitalfm.co.ke/news/2026/06/mps-approve-finance-bill/</link>
    <pubDate>Fri, 20 Jun 2025 14:30:00 +0000</pubDate>
    <description><![CDATA[<p>The National Assembly on Thursday passed the Finance Bill&nbsp;2025 &amp; sent it to the President.</p>]]></description>
    <media:content url="https://www.capitalfm.co.ke/img.jpg" medium="image" />
  </item>
  <item>
    <title></title>
    <link>https://www.capitalfm.co.ke/news/untitled/</link>
  </item>
</channel>
</rss>"#;

    #[test]
    fn parse_feed_reads_wordpress_rss() {
        let feed = parse_feed(WORDPRESS_RSS, "Capital FM").unwrap();
        assert_eq!(feed.items.len(), 1);
        let item = &feed.items[0];
        assert_eq!(item.title, "MPs approve Finance Bill – what changes");
        assert_eq!(
            item.url,
            "https://www.capitalfm.co.ke/news/2026/06/mps-approve-finance-bill/"
        );
        assert_eq!(item.outlet, "Capital FM");
        assert_eq!(
            item.published_at.unwrap().to_rfc3339(),
            "2025-06-20T14:30:00+00:00"
        );
        assert_eq!(
            item.image_url.as_deref(),
            Some("https://www.capitalfm.co.ke/img.jpg")
        );
        assert_eq!(
            item.snippet.as_deref(),
            Some(
                "The National Assembly on Thursday passed the Finance Bill 2025 & sent it to the President."
            )
        );
    }

    // Kenyans.co.ke dates its items in ISO 8601 with no colon in the offset.
    const ISO_DATE_RSS: &str = r#"<rss version="2.0"><channel>
  <item>
    <title>Senate summons CS over passports</title>
    <guid isPermaLink="true">https://www.kenyans.co.ke/news/123-senate-summons-cs</guid>
    <pubDate>2026-12-04T10:22:58+0300</pubDate>
    <enclosure url="https://www.kenyans.co.ke/a.jpg" type="image/jpeg" length="1" />
  </item>
</channel></rss>"#;

    #[test]
    fn parse_feed_falls_back_to_the_guid_and_iso_dates() {
        let feed = parse_feed(ISO_DATE_RSS, "Kenyans.co.ke").unwrap();
        let item = &feed.items[0];
        assert_eq!(
            item.url,
            "https://www.kenyans.co.ke/news/123-senate-summons-cs"
        );
        assert_eq!(
            item.published_at.unwrap().to_rfc3339(),
            "2026-12-04T07:22:58+00:00"
        );
        assert_eq!(
            item.image_url.as_deref(),
            Some("https://www.kenyans.co.ke/a.jpg")
        );
        assert_eq!(item.snippet, None);
    }

    const ATOM: &str = r#"<?xml version="1.0"?>
<feed xmlns="http://www.w3.org/2005/Atom">
  <title>News</title>
  <entry>
    <title type="html">Speaker &amp; MPs clash</title>
    <link rel="alternate" href="https://example.co.ke/speaker-mps-clash"/>
    <link rel="edit" href="https://example.co.ke/edit/1"/>
    <updated>2026-12-01T08:00:00Z</updated>
    <summary>The Speaker ruled the motion out of order.</summary>
  </entry>
</feed>"#;

    #[test]
    fn parse_feed_reads_atom() {
        let feed = parse_feed(ATOM, "Example").unwrap();
        let item = &feed.items[0];
        assert_eq!(item.title, "Speaker & MPs clash");
        assert_eq!(item.url, "https://example.co.ke/speaker-mps-clash");
        assert_eq!(
            item.published_at.unwrap().to_rfc3339(),
            "2026-12-01T08:00:00+00:00"
        );
        assert_eq!(
            item.snippet.as_deref(),
            Some("The Speaker ruled the motion out of order.")
        );
    }

    #[test]
    fn feed_page_url_appends_paged() {
        assert_eq!(
            feed_page_url("https://www.kbc.co.ke/feed/", 3),
            "https://www.kbc.co.ke/feed/?paged=3"
        );
    }

    #[test]
    fn parse_relevance_takes_the_last_number_list() {
        assert_eq!(parse_relevance("[1, 3]", 5), Some(vec![0, 2]));
        assert_eq!(parse_relevance("[]", 5), Some(vec![]));
        assert_eq!(
            parse_relevance("Articles [2] and [4] look close. Final: [4, 4, 9]", 5),
            Some(vec![3])
        );
        assert_eq!(parse_relevance("none of them", 5), None);
        assert_eq!(
            parse_relevance("[1,2,3,4,5,6,7,8,9,10]", 10).map(|v| v.len()),
            Some(MAX_LINKED)
        );
    }

    #[test]
    fn relevance_prompt_numbers_the_candidates() {
        let bill = subject(
            NewsSubjectKind::Bill,
            "The Finance Bill, 2025",
            "2025-05-01",
            "2025-06-20",
        );
        let articles = parse_feed(WORDPRESS_RSS, "Capital FM").unwrap().items;
        let prompt = relevance_prompt(&bill, &articles);
        assert!(prompt.contains("Bill: The Finance Bill, 2025"));
        assert!(prompt.contains("Debated between 2025-05-01 and 2025-06-20"));
        assert!(prompt.contains(
            "1. MPs approve Finance Bill – what changes (Capital FM, 2025-06-20)\n   The National Assembly"
        ));
    }
}
