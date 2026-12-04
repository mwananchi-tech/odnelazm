use chrono::{NaiveDate, TimeZone, Utc};
use odnelazm_ingest::news::{MatchTerms, NewsArticle, NewsSubject, NewsSubjectKind};
use odnelazm_ingest::{DataStore, PostgresStore};
use sqlx::postgres::PgPoolOptions;
use uuid::Uuid;

const LOCAL_TEST_DATABASE_URL: &str = "postgres://odnelazm:odnelazm@localhost:5432/odnelazm";

fn article(url: String, title: String, day: (i32, u32, u32)) -> NewsArticle {
    NewsArticle {
        url,
        title,
        outlet: "Nation".to_owned(),
        published_at: Some(Utc.with_ymd_and_hms(day.0, day.1, day.2, 9, 0, 0).unwrap()),
        image_url: None,
        snippet: Some("The House debated the bill on Tuesday.".to_owned()),
    }
}

#[tokio::test]
#[ignore = "requires the explicitly configured local integration database"]
async fn news_matching_finds_new_stories_in_the_window_and_links_once() {
    let database_url = std::env::var("ODNELAZM_TEST_DATABASE_URL")
        .expect("ODNELAZM_TEST_DATABASE_URL must be explicitly set");
    assert_eq!(database_url, LOCAL_TEST_DATABASE_URL);

    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect(&database_url)
        .await
        .unwrap();
    let mut test_lock = pool.acquire().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock(734821950)")
        .execute(&mut *test_lock)
        .await
        .unwrap();
    let store = PostgresStore::from_pool(pool.clone());
    store.migrate().await.unwrap();

    // A made-up word keeps this test's stories apart from real ones.
    let word = format!(
        "zq{}",
        Uuid::new_v4()
            .simple()
            .to_string()
            .replace(|c: char| c.is_ascii_digit(), "")
    );
    let (bill_id,): (Uuid,) = sqlx::query_as("INSERT INTO bills (name) VALUES ($1) RETURNING id")
        .bind(format!("The Widget {word} Bill, 2026"))
        .fetch_one(&pool)
        .await
        .unwrap();
    let url = |n: u32| format!("https://nation.africa/test/{word}/{n}");
    let stories = vec![
        article(
            url(1),
            format!("MPs pass Widget {word} Bill"),
            (2026, 1, 10),
        ),
        article(url(2), "Rains pound Nairobi".to_owned(), (2026, 1, 10)),
        article(
            url(3),
            format!("Widget {word} Bill first read"),
            (2025, 1, 1),
        ),
    ];

    assert_eq!(store.store_news_articles(&stories).await.unwrap(), 3);
    assert_eq!(store.store_news_articles(&stories).await.unwrap(), 0);

    let mut subject = NewsSubject {
        kind: NewsSubjectKind::Bill,
        id: bill_id,
        name: format!("The Widget {word} Bill, 2026"),
        house: "National Assembly".to_owned(),
        summary: None,
        first_date: NaiveDate::from_ymd_opt(2026, 1, 5).unwrap(),
        last_date: NaiveDate::from_ymd_opt(2026, 1, 6).unwrap(),
        checked_at: None,
    };
    let terms = MatchTerms::Phrase(format!("Widget {word} Bill"));

    // Only the story inside the window matches; the old one and the
    // unrelated one do not.
    let found = store.news_candidates(&subject, &terms, 20).await.unwrap();
    let found_urls: Vec<&str> = found.iter().map(|a| a.url.as_str()).collect();
    assert_eq!(found_urls, vec![url(1).as_str()]);

    let checked_at = Utc::now();
    store
        .store_news_links(&subject, &[url(1)], "test-model", checked_at)
        .await
        .unwrap();
    store
        .store_news_links(&subject, &[url(1)], "test-model", checked_at)
        .await
        .unwrap();

    // Once matched, stories collected before the match are not candidates.
    subject.checked_at = Some(checked_at);
    let again = store.news_candidates(&subject, &terms, 20).await.unwrap();

    let (links, checked): (i64, bool) = sqlx::query_as(
        r#"
        SELECT (SELECT count(*) FROM bill_news WHERE bill_id = $1),
               (SELECT news_checked_at IS NOT NULL FROM bills WHERE id = $1)
        "#,
    )
    .bind(bill_id)
    .fetch_one(&pool)
    .await
    .unwrap();

    sqlx::query("DELETE FROM bills WHERE id = $1")
        .bind(bill_id)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM news_articles WHERE url LIKE $1")
        .bind(format!("https://nation.africa/test/{word}/%"))
        .execute(&pool)
        .await
        .unwrap();

    assert!(again.is_empty());
    assert_eq!((links, checked), (1, true));
}
