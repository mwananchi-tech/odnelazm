//! News coverage for bills and topics.
//!
//! Candidates come from the GDELT DOC API, limited to Kenyan outlets and a
//! date window around the debate. A model then keeps only the articles that
//! are about that bill or topic, since a name search alone pulls in other
//! years' bills and stories that merely share words. Only the headline,
//! outlet and link are kept.

use std::sync::LazyLock;

use chrono::{DateTime, Duration, NaiveDate, NaiveDateTime, Utc};
use regex::Regex;
use serde::Deserialize;
use uuid::Uuid;

/// GDELT DOC 2.0 API endpoint.
pub const GDELT_DOC_URL: &str = "https://api.gdeltproject.org/api/v2/doc/doc";

/// GDELT asks for at most one request every five seconds.
pub const GDELT_REQUEST_SPACING: std::time::Duration = std::time::Duration::from_secs(6);

/// Articles asked of GDELT per search.
pub const MAX_RESULTS: usize = 50;

/// Candidates shown to the model per subject.
pub const MAX_CANDIDATES: usize = 20;

/// Articles linked per subject per run.
pub const MAX_LINKED: usize = 8;

const SUMMARY_CHARS: usize = 1500;

static RE_NAME_YEAR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:,\s*(?:19|20)\d{2}\b.*|\s+(?:19|20)\d{2})$").expect("invalid name year regex")
});
static RE_WORD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[A-Za-z0-9]+").expect("invalid word regex"));
static RE_INDEX_LIST: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\[\s*(?:\d+\s*(?:,\s*\d+\s*)*)?\]").expect("invalid index list regex")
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
}

/// One article from a search.
#[derive(Debug, Clone, PartialEq)]
pub struct NewsArticle {
    pub url: String,
    pub title: String,
    pub domain: String,
    pub published_at: Option<DateTime<Utc>>,
    pub image_url: Option<String>,
    pub language: Option<String>,
}

/// Why a search returned no articles.
#[derive(Debug, thiserror::Error)]
pub enum SearchError {
    #[error("GDELT rate limit")]
    RateLimited,
    /// GDELT refused the query itself, such as a phrase it deems too short.
    #[error("GDELT rejected the query: {0}")]
    Rejected(String),
    #[error("GDELT request failed: {0}")]
    Http(String),
    #[error("GDELT sent a body we could not read: {0}")]
    Malformed(String),
}

/// The search terms for a subject, or None when the name has nothing to
/// search on.
pub fn search_terms(subject: &NewsSubject) -> Option<String> {
    match subject.kind {
        NewsSubjectKind::Bill => bill_phrase(&subject.name).map(|phrase| format!("\"{phrase}\"")),
        NewsSubjectKind::Topic => topic_terms(&subject.name),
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

/// A topic title as up to four content words, all of which must appear.
/// Titles are descriptive ("Delayed Issuance Of Passports"), so an exact
/// phrase would miss most coverage.
pub fn topic_terms(title: &str) -> Option<String> {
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
        if words.len() == 4 {
            break;
        }
    }
    (words.len() >= 2).then(|| words.join(" "))
}

/// The dates to search between. A bill's coverage runs from shortly before
/// its first debate to a while after its last; a topic's clusters around its
/// one sitting.
pub fn search_window(subject: &NewsSubject, today: NaiveDate) -> (NaiveDate, NaiveDate) {
    let (before, after) = match subject.kind {
        NewsSubjectKind::Bill => (30, 60),
        NewsSubjectKind::Topic => (3, 21),
    };
    let start = subject.first_date - Duration::days(before);
    let end = (subject.last_date + Duration::days(after)).min(today + Duration::days(1));
    (start, end.max(start + Duration::days(1)))
}

/// Search GDELT for Kenyan coverage matching `terms` between two dates.
pub async fn search(
    client: &reqwest::Client,
    terms: &str,
    start: NaiveDate,
    end: NaiveDate,
) -> Result<Vec<NewsArticle>, SearchError> {
    let query = format!("{terms} sourcecountry:kenya");
    let start = format!("{}000000", start.format("%Y%m%d"));
    let end = format!("{}000000", end.format("%Y%m%d"));
    let max = MAX_RESULTS.to_string();
    let url = url::Url::parse_with_params(
        GDELT_DOC_URL,
        &[
            ("query", query.as_str()),
            ("mode", "artlist"),
            ("format", "json"),
            ("maxrecords", max.as_str()),
            ("startdatetime", start.as_str()),
            ("enddatetime", end.as_str()),
        ],
    )
    .map_err(|e| SearchError::Http(e.to_string()))?;
    let response = client
        .get(url)
        .send()
        .await
        .map_err(|e| SearchError::Http(e.to_string()))?;
    let status = response.status();
    let body = response
        .text()
        .await
        .map_err(|e| SearchError::Http(e.to_string()))?;
    if status.as_u16() == 429 {
        return Err(SearchError::RateLimited);
    }
    if !status.is_success() {
        return Err(SearchError::Http(format!("HTTP {status}")));
    }
    parse_artlist(&body)
}

#[derive(Deserialize)]
struct ArtList {
    #[serde(default)]
    articles: Vec<RawArticle>,
}

#[derive(Deserialize)]
struct RawArticle {
    url: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    seendate: String,
    #[serde(default)]
    socialimage: String,
    #[serde(default)]
    domain: String,
    #[serde(default)]
    language: String,
}

/// Read a GDELT `artlist` JSON body. GDELT answers a bad query with a plain
/// text message instead of JSON, and an empty result with `{}` or nothing.
pub fn parse_artlist(body: &str) -> Result<Vec<NewsArticle>, SearchError> {
    let body = body.trim();
    if body.is_empty() {
        return Ok(Vec::new());
    }
    if !body.starts_with('{') {
        let message: String = body.chars().take(200).collect();
        if message.to_lowercase().contains("limit requests") {
            return Err(SearchError::RateLimited);
        }
        return Err(SearchError::Rejected(message));
    }
    let list: ArtList =
        serde_json::from_str(body).map_err(|e| SearchError::Malformed(e.to_string()))?;

    let mut articles: Vec<NewsArticle> = Vec::new();
    let mut seen_titles: Vec<String> = Vec::new();
    for raw in list.articles {
        let title = raw.title.split_whitespace().collect::<Vec<_>>().join(" ");
        if raw.url.is_empty() || title.is_empty() {
            continue;
        }
        // Syndicated copies share a headline across outlets; keep the first.
        let title_key = title.to_lowercase();
        if seen_titles.contains(&title_key) || articles.iter().any(|a| a.url == raw.url) {
            continue;
        }
        seen_titles.push(title_key);
        let domain = if raw.domain.is_empty() {
            url::Url::parse(&raw.url)
                .ok()
                .and_then(|u| u.host_str().map(str::to_owned))
                .unwrap_or_default()
        } else {
            raw.domain
        };
        articles.push(NewsArticle {
            url: raw.url,
            title,
            domain,
            published_at: parse_seendate(&raw.seendate),
            image_url: Some(raw.socialimage).filter(|s| s.starts_with("http")),
            language: Some(raw.language).filter(|s| !s.is_empty()),
        });
    }
    Ok(articles)
}

/// GDELT's `seendate`, such as `20250601T220000Z`.
fn parse_seendate(value: &str) -> Option<DateTime<Utc>> {
    NaiveDateTime::parse_from_str(value, "%Y%m%dT%H%M%SZ")
        .ok()
        .map(|dt| dt.and_utc())
}

/// Ask which candidates are about the subject. The reply is a JSON array of
/// candidate numbers.
pub fn relevance_prompt(subject: &NewsSubject, candidates: &[NewsArticle]) -> String {
    let summary = subject
        .summary
        .as_deref()
        .map(|s| s.chars().take(SUMMARY_CHARS).collect::<String>())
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
            article.domain,
            date
        ));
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
    fn topic_terms_keep_content_words() {
        assert_eq!(
            topic_terms("Delayed Issuance Of Passports").as_deref(),
            Some("delayed issuance passports")
        );
        assert_eq!(
            topic_terms("Requests For Statements Delay In Operationalisation Of Administrative Units In Kisumu Central").as_deref(),
            Some("delay operationalisation administrative units")
        );
        assert_eq!(topic_terms("0217000 E-"), None);
        assert_eq!(topic_terms("Paper Laid").as_deref(), Some("paper laid"));
    }

    #[test]
    fn search_terms_quote_bills_only() {
        let bill = subject(
            NewsSubjectKind::Bill,
            "The Finance Bill, 2025",
            "2025-05-01",
            "2025-06-20",
        );
        assert_eq!(search_terms(&bill).as_deref(), Some("\"Finance Bill\""));
        let topic = subject(
            NewsSubjectKind::Topic,
            "Planned Importation Of Sugar",
            "2025-03-04",
            "2025-03-04",
        );
        assert_eq!(
            search_terms(&topic).as_deref(),
            Some("planned importation sugar")
        );
    }

    #[test]
    fn search_window_stops_at_today() {
        let bill = subject(
            NewsSubjectKind::Bill,
            "Finance Bill",
            "2025-05-01",
            "2025-06-20",
        );
        assert_eq!(
            search_window(&bill, date("2026-01-01")),
            (date("2025-04-01"), date("2025-08-19"))
        );
        let topic = subject(
            NewsSubjectKind::Topic,
            "Sugar imports",
            "2026-11-25",
            "2026-11-25",
        );
        assert_eq!(
            search_window(&topic, date("2026-11-30")),
            (date("2026-11-22"), date("2026-12-01"))
        );
    }

    // The artlist shape GDELT documents for format=json.
    const ARTLIST: &str = r#"{"articles": [
        {"url": "https://nation.africa/kenya/news/finance-bill-1", "url_mobile": "",
         "title": "MPs  pass Finance Bill", "seendate": "20250620T143000Z",
         "socialimage": "https://nation.africa/img.jpg", "domain": "nation.africa",
         "language": "English", "sourcecountry": "Kenya"},
        {"url": "https://www.the-star.co.ke/news/finance-bill", "url_mobile": "",
         "title": "MPs pass Finance Bill", "seendate": "20250620T150000Z",
         "socialimage": "", "domain": "the-star.co.ke",
         "language": "English", "sourcecountry": "Kenya"},
        {"url": "https://www.standardmedia.co.ke/a/1", "title": "Tax protests",
         "seendate": "bad", "domain": ""}
    ]}"#;

    #[test]
    fn parse_artlist_reads_articles_and_drops_syndicated_copies() {
        let articles = parse_artlist(ARTLIST).unwrap();
        assert_eq!(articles.len(), 2);
        assert_eq!(articles[0].title, "MPs pass Finance Bill");
        assert_eq!(articles[0].domain, "nation.africa");
        assert_eq!(
            articles[0].published_at.unwrap().to_rfc3339(),
            "2025-06-20T14:30:00+00:00"
        );
        assert_eq!(
            articles[0].image_url.as_deref(),
            Some("https://nation.africa/img.jpg")
        );
        assert_eq!(articles[1].domain, "www.standardmedia.co.ke");
        assert_eq!(articles[1].published_at, None);
        assert_eq!(articles[1].image_url, None);
    }

    #[test]
    fn parse_artlist_handles_empty_and_text_replies() {
        assert!(parse_artlist("").unwrap().is_empty());
        assert!(parse_artlist("{}").unwrap().is_empty());
        assert!(matches!(
            parse_artlist("The specified phrase is too short."),
            Err(SearchError::Rejected(_))
        ));
        assert!(matches!(
            parse_artlist("Please limit requests to one every 5 seconds"),
            Err(SearchError::RateLimited)
        ));
        assert!(matches!(
            parse_artlist("{\"articles\": [ broken"),
            Err(SearchError::Malformed(_))
        ));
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
        let articles = parse_artlist(ARTLIST).unwrap();
        let prompt = relevance_prompt(&bill, &articles);
        assert!(prompt.contains("Bill: The Finance Bill, 2025"));
        assert!(prompt.contains("Debated between 2025-05-01 and 2025-06-20"));
        assert!(prompt.contains("1. MPs pass Finance Bill (nation.africa, 2025-06-20)"));
        assert!(prompt.contains("2. Tax protests (www.standardmedia.co.ke, date unknown)"));
    }
}
