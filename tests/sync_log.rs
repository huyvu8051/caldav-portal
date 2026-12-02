//! The sync log's one query, against a real Postgres.
//!
//! The window function is the part worth testing here: `ROW_NUMBER() OVER
//! (PARTITION BY calendar_uri)` either gives every calendar its own
//! allowance or it does not, and nothing about reading the SQL says which.
//! A plain `LIMIT` passes any test written with one busy calendar and fails
//! the moment a second one is quiet -- which is the case the page exists for.

use caldav_portal::db::Db;
use sqlx::PgPool;

async fn url() -> String {
    std::env::var("PORTAL_TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://postgres:bench@127.0.0.1:55432/caldav_portal_test".into())
}

async fn db() -> (Db, PgPool) {
    let url = url().await;
    let db = Db::connect(&url).await.expect("Postgres must be running");
    db.migrate().await.expect("migrate");
    // The portal never writes `sync_event` -- notion-bridge does -- so the
    // fixtures go in on a pool of this test's own rather than through an
    // insert added to production code for a test's benefit.
    let pool = PgPool::connect(&url).await.expect("fixture pool");
    (db, pool)
}

fn sub() -> String {
    format!("test-{}", caldav_portal::oidc::random_token())
}

fn uri() -> String {
    // Generated: `caldav_calendar_uri` is UNIQUE and a literal collides with
    // this test's own previous run.
    format!(
        "/calendars/u1/{}/",
        &caldav_portal::oidc::random_token()[..16]
    )
}

/// `at` is passed in so the ordering assertions do not depend on how fast
/// the inserts run.
async fn event(pool: &PgPool, calendar_uri: &str, summary: &str, minutes_ago: i64) {
    sqlx::query(
        "INSERT INTO sync_event (calendar_uri, at, direction, action, summary)
         VALUES ($1, now() - ($2 || ' minutes')::interval, 'notion_to_calendar', 'updated', $3)",
    )
    .bind(calendar_uri)
    .bind(minutes_ago.to_string())
    .bind(summary)
    .execute(pool)
    .await
    .expect("insert fixture");
}

#[tokio::test]
async fn a_busy_calendar_does_not_crowd_out_a_quiet_one() {
    let (db, pool) = db().await;
    let account = db.upsert_account(&sub(), "a@example.com").await.unwrap();
    let conn = db
        .put_notion_connection(account, "tok", &sub(), "W", "b")
        .await
        .unwrap();

    let (busy, quiet) = (uri(), uri());
    db.claim_link(account, conn, &sub(), "Busy", &busy)
        .await
        .unwrap()
        .expect("busy link");
    db.claim_link(account, conn, &sub(), "Quiet", &quiet)
        .await
        .unwrap()
        .expect("quiet link");

    // The quiet calendar's one event is the oldest of the five. Under a
    // plain `LIMIT 4` it falls off the end and the calendar reads as having
    // never synced.
    for (i, title) in ["b1", "b2", "b3", "b4"].iter().enumerate() {
        event(&pool, &busy, title, i as i64).await;
    }
    event(&pool, &quiet, "q1", 10).await;

    let rows = db.sync_events(account, 2).await.unwrap();

    let got: Vec<&str> = rows
        .iter()
        .filter(|r| r.calendar_uri == quiet)
        .map(|r| r.summary.as_deref().unwrap_or(""))
        .collect();
    assert_eq!(got, ["q1"], "the quiet calendar keeps its line");

    let busy_lines: Vec<&str> = rows
        .iter()
        .filter(|r| r.calendar_uri == busy)
        .map(|r| r.summary.as_deref().unwrap_or(""))
        .collect();
    assert_eq!(
        busy_lines,
        ["b1", "b2"],
        "each calendar gets its own allowance, newest first"
    );
}

#[tokio::test]
async fn another_accounts_activity_is_not_visible() {
    let (db, pool) = db().await;
    let mine = db.upsert_account(&sub(), "a@example.com").await.unwrap();
    let theirs = db.upsert_account(&sub(), "b@example.com").await.unwrap();

    let their_conn = db
        .put_notion_connection(theirs, "tok", &sub(), "W", "b")
        .await
        .unwrap();
    let their_uri = uri();
    db.claim_link(theirs, their_conn, &sub(), "Theirs", &their_uri)
        .await
        .unwrap()
        .expect("their link");
    event(&pool, &their_uri, "not mine", 0).await;

    let rows = db.sync_events(mine, 50).await.unwrap();
    assert!(
        rows.is_empty(),
        "the join through calendar_link is what scopes this, so it has to bite"
    );
}

#[tokio::test]
async fn an_event_on_no_link_is_not_returned() {
    // notion-bridge writes by collection URI and the portal joins on it. A
    // disconnected calendar leaves its rows behind; they must not surface
    // under somebody else's heading, or under none.
    let (db, pool) = db().await;
    let account = db.upsert_account(&sub(), "a@example.com").await.unwrap();
    event(&pool, &uri(), "orphan", 0).await;

    let rows = db.sync_events(account, 50).await.unwrap();
    assert!(rows.is_empty());
}

#[tokio::test]
async fn the_name_and_the_collection_both_come_back() {
    // The page groups by URI and prints the name. Reading one without the
    // other was the bug that made two calendars share a heading.
    let (db, pool) = db().await;
    let account = db.upsert_account(&sub(), "a@example.com").await.unwrap();
    let conn = db
        .put_notion_connection(account, "tok", &sub(), "W", "b")
        .await
        .unwrap();
    let u = uri();
    db.claim_link(account, conn, &sub(), "Work", &u)
        .await
        .unwrap()
        .expect("link");
    event(&pool, &u, "standup", 0).await;

    let rows = db.sync_events(account, 50).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].calendar, "Work");
    assert_eq!(rows[0].calendar_uri, u);
}
