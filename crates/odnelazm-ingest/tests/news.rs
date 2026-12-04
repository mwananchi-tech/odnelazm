use chrono::NaiveDate;
use odnelazm_ingest::news::{NewsArticle, NewsSubject, NewsSubjectKind};
use odnelazm_ingest::{DataStore, PostgresStore};
use sqlx::postgres::PgPoolOptions;
use uuid::Uuid;

const LOCAL_TEST_DATABASE_URL: &str = "postgres://odnelazm:odnelazm@localhost:5432/odnelazm";

fn article(url: &str, title: &str) -> NewsArticle {
    NewsArticle {
        url: url.to_owned(),
        title: title.to_owned(),
        domain: "nation.africa".to_owned(),
        published_at: None,
        image_url: None,
        language: Some("English".to_owned()),
    }
}

#[tokio::test]
#[ignore = "requires the explicitly configured local integration database"]
async fn store_news_links_articles_once_and_marks_the_bill_searched() {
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

    let marker = Uuid::new_v4();
    let (bill_id,): (Uuid,) = sqlx::query_as("INSERT INTO bills (name) VALUES ($1) RETURNING id")
        .bind(format!("News Test Bill {marker}"))
        .fetch_one(&pool)
        .await
        .unwrap();
    let urls = [
        format!("https://nation.africa/test/{marker}/1"),
        format!("https://nation.africa/test/{marker}/2"),
    ];
    let subject = NewsSubject {
        kind: NewsSubjectKind::Bill,
        id: bill_id,
        name: "News Test Bill".to_owned(),
        house: "National Assembly".to_owned(),
        summary: None,
        first_date: NaiveDate::from_ymd_opt(2026, 1, 1).unwrap(),
        last_date: NaiveDate::from_ymd_opt(2026, 1, 1).unwrap(),
    };
    let articles = [
        article(&urls[0], "MPs pass test bill"),
        article(&urls[1], "Test bill heads to Senate"),
    ];

    store
        .store_news(&subject, &articles, "test-model")
        .await
        .unwrap();
    // A second run with an overlapping result adds nothing twice.
    store
        .store_news(&subject, &articles[..1], "test-model")
        .await
        .unwrap();

    let (links, articles_stored, checked): (i64, i64, bool) = sqlx::query_as(
        r#"
        SELECT (SELECT count(*) FROM bill_news WHERE bill_id = $1),
               (SELECT count(*) FROM news_articles WHERE url = ANY($2)),
               (SELECT news_checked_at IS NOT NULL FROM bills WHERE id = $1)
        "#,
    )
    .bind(bill_id)
    .bind(&urls[..])
    .fetch_one(&pool)
    .await
    .unwrap();

    sqlx::query("DELETE FROM bills WHERE id = $1")
        .bind(bill_id)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM news_articles WHERE url = ANY($1)")
        .bind(&urls[..])
        .execute(&pool)
        .await
        .unwrap();

    assert_eq!((links, articles_stored, checked), (2, 2, true));
}
