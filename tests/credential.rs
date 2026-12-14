//! The invariants the credentials page rests on.
//!
//! Two of these are about a race that is invisible in a single-threaded test
//! and in single-tab use: the database is the thing that decides who
//! provisions, and the queries have to earn that.

use caldav_portal::db::Db;

/// `PORTAL_TEST_DATABASE_URL`, deliberately not `DATABASE_URL`.
///
/// This harness read `DATABASE_URL` and defaulted to `caldav_portal` -- the
/// same database `dev.sh` runs the dev server against. Every `cargo test` run
/// therefore wrote its fixtures into the development data, and by the time it
/// was noticed that database held 519 accounts and 60 calendar links, 59 of
/// them fixtures hanging off the one real account. The symptom a human would
/// have hit first is a `/me` page listing sixty calendars all named "Work".
///
/// A test harness must never silently adopt the application's own
/// `DATABASE_URL`. That variable points at whatever database the developer
/// last configured, which is precisely the one the tests must not write to.
async fn db() -> Db {
    let url = std::env::var("PORTAL_TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://postgres:bench@127.0.0.1:55432/caldav_portal_test".into());
    let db = Db::connect(&url).await.expect("Postgres must be running");
    db.migrate().await.expect("migrate");
    db
}

/// Unique per test run so tests can share one database without a schema
/// dance. Both of these have to be unique, not just the subject: a fixed
/// `caldav_username` collides with its own previous run on the UNIQUE index,
/// which looks like a failing invariant and is a failing test fixture.
fn sub() -> String {
    format!("test-{}", caldav_portal::oidc::random_token())
}

fn username() -> String {
    format!("tu{}", &caldav_portal::oidc::random_token()[..16])
}

#[tokio::test]
async fn migrating_twice_is_not_an_error() {
    // caldav-rs crash-looped on exactly this: a migration that is fine once
    // and fatal on the second process start.
    let db = db().await;
    db.migrate().await.expect("second migrate");
    db.migrate().await.expect("third migrate");
}

#[tokio::test]
async fn only_one_caller_can_claim_a_credential() {
    let db = db().await;
    let id = db.upsert_account(&sub(), "a@example.com").await.unwrap();

    let (first_name, second_name) = (username(), username());
    let first = db.claim_credential(id, &first_name).await.unwrap();
    let second = db.claim_credential(id, &second_name).await.unwrap();

    assert!(first, "the first caller must win the claim");
    assert!(
        !second,
        "a second claim must lose -- otherwise two tabs both provision in \
         caldav-rs, and the second overwrites the password the first has \
         already shown to someone"
    );

    // The username is all this claims now. The password is not stored here
    // at all: caldav-rs holds the only copy and the portal reads it back.
    let account = db.account(id).await.unwrap().unwrap();
    assert_eq!(
        account.caldav_username.as_deref(),
        Some(first_name.as_str())
    );
}

#[tokio::test]
async fn signing_in_again_updates_the_email_and_keeps_the_account() {
    let db = db().await;
    let s = sub();
    let first = db.upsert_account(&s, "old@example.com").await.unwrap();
    let second = db.upsert_account(&s, "new@example.com").await.unwrap();
    assert_eq!(first, second, "the same subject must be the same account");
    assert_eq!(
        db.account(first).await.unwrap().unwrap().email,
        "new@example.com"
    );
}

#[tokio::test]
async fn a_login_flow_can_only_be_finished_once() {
    // The callback consumes the row before exchanging the code, so a replayed
    // callback finds nothing. Without that, the same authorization code could
    // be presented twice in the window between.
    let db = db().await;
    let state = caldav_portal::oidc::random_token();
    db.start_login(&state, "verifier", "nonce").await.unwrap();

    let first = db.finish_login(&state).await.unwrap();
    let second = db.finish_login(&state).await.unwrap();

    assert_eq!(
        first,
        Some(("verifier".to_string(), "nonce".to_string())),
        "the first callback must get the verifier and nonce back"
    );
    assert!(second.is_none(), "a replayed callback must find nothing");
}

#[tokio::test]
async fn an_expired_session_does_not_resolve_to_an_account() {
    let db = db().await;
    let id = db.upsert_account(&sub(), "a@example.com").await.unwrap();
    let sid = caldav_portal::oidc::random_token();
    db.create_session(&sid, id, "fake.id.token").await.unwrap();
    assert_eq!(db.session_account(&sid).await.unwrap(), Some(id));

    db.expire_session_for_test(&sid).await.unwrap();
    assert_eq!(
        db.session_account(&sid).await.unwrap(),
        None,
        "expiry is checked in the query; a caller must not have to remember to"
    );
}

#[tokio::test]
async fn signing_out_invalidates_the_session_server_side() {
    let db = db().await;
    let id = db.upsert_account(&sub(), "a@example.com").await.unwrap();
    let sid = caldav_portal::oidc::random_token();
    db.create_session(&sid, id, "fake.id.token").await.unwrap();
    db.delete_session(&sid).await.unwrap();
    assert_eq!(
        db.session_account(&sid).await.unwrap(),
        None,
        "clearing only the cookie would leave this id working for whoever has it"
    );
}

#[test]
fn a_generated_password_has_no_look_alike_characters() {
    // Someone reads this off a screen and types it into iOS. Deciding whether
    // a glyph is a 1 or an l is not a thing to make them do.
    for _ in 0..200 {
        let pw = caldav_portal::oidc::readable_password();
        assert_eq!(pw.len(), 20);
        for c in pw.chars() {
            assert!(!"0o1li".contains(c), "{pw} contains the look-alike {c:?}");
            assert!(c.is_ascii_alphanumeric(), "{pw} has {c:?}");
        }
    }
}

#[test]
fn session_ids_do_not_repeat() {
    use std::collections::HashSet;
    let seen: HashSet<String> = (0..1000)
        .map(|_| caldav_portal::oidc::random_token())
        .collect();
    assert_eq!(seen.len(), 1000);
}

#[tokio::test]
async fn reconnecting_clears_the_invalid_mark() {
    // This is the repair path. A user whose Notion token was revoked fixes it
    // by reconnecting, so the upsert has to clear `token_invalid_since` --
    // otherwise a successful reconnect is indistinguishable from the broken
    // state it was meant to fix, and the sync loop keeps skipping the link.
    let db = db().await;
    let id = db.upsert_account(&sub(), "a@example.com").await.unwrap();
    let ws = username();

    let conn = db
        .put_notion_connection(id, "tok-1", &ws, "Workspace", "bot")
        .await
        .unwrap();
    db.mark_notion_invalid(conn).await.unwrap();
    assert!(
        db.notion_connections(id).await.unwrap()[0]
            .token_invalid_since
            .is_some(),
        "the mark must be set before the repair is meaningful"
    );

    let again = db
        .put_notion_connection(id, "tok-2", &ws, "Workspace", "bot")
        .await
        .unwrap();
    assert_eq!(again, conn, "reconnecting the same workspace replaces it");
    let rows = db.notion_connections(id).await.unwrap();
    assert_eq!(rows.len(), 1, "no duplicate row per workspace");
    assert!(
        rows[0].token_invalid_since.is_none(),
        "the mark must be cleared"
    );
}

#[tokio::test]
async fn marking_invalid_records_when_it_first_failed() {
    // Not when it was last retried. A loop that re-marks on every tick would
    // make "your calendar has been stale since" always read as "just now".
    let db = db().await;
    let id = db.upsert_account(&sub(), "a@example.com").await.unwrap();
    let conn = db
        .put_notion_connection(id, "tok", &username(), "W", "b")
        .await
        .unwrap();

    db.mark_notion_invalid(conn).await.unwrap();
    let first = db.notion_connections(id).await.unwrap()[0].token_invalid_since;
    db.mark_notion_invalid(conn).await.unwrap();
    let second = db.notion_connections(id).await.unwrap()[0].token_invalid_since;

    assert_eq!(first, second, "the timestamp must not move on a retry");
}

#[tokio::test]
async fn a_notion_flow_can_only_be_finished_once() {
    let db = db().await;
    let id = db.upsert_account(&sub(), "a@example.com").await.unwrap();
    let state = caldav_portal::oidc::random_token();
    db.start_notion_flow(&state, id, "add", None).await.unwrap();

    assert_eq!(
        db.finish_notion_flow(&state).await.unwrap(),
        Some((id, "add".to_string(), None))
    );
    assert_eq!(
        db.finish_notion_flow(&state).await.unwrap(),
        None,
        "a replayed callback must not attach a second grant"
    );
}

#[tokio::test]
async fn one_account_cannot_delete_another_accounts_connection() {
    let db = db().await;
    let mine = db.upsert_account(&sub(), "a@example.com").await.unwrap();
    let theirs = db.upsert_account(&sub(), "b@example.com").await.unwrap();
    let conn = db
        .put_notion_connection(theirs, "tok", &username(), "W", "b")
        .await
        .unwrap();

    // Scoped by account in the WHERE clause, not just by id: an id alone is
    // guessable and would be enough.
    db.delete_notion_connection(mine, conn).await.unwrap();
    assert_eq!(db.notion_connections(theirs).await.unwrap().len(), 1);

    db.delete_notion_connection(theirs, conn).await.unwrap();
    assert_eq!(db.notion_connections(theirs).await.unwrap().len(), 0);
}

#[tokio::test]
async fn a_failed_calendar_creation_does_not_lock_the_page_out() {
    // The claim comes first so a race has one winner, which means a failure
    // after the claim has to release it. Leaving the row would point a link
    // at a collection that does not exist *and* make every retry fail on the
    // UNIQUE constraint -- one transient error would lock that page out for
    // good.
    let db = db().await;
    let id = db.upsert_account(&sub(), "a@example.com").await.unwrap();
    let conn = db
        .put_notion_connection(id, "tok", &username(), "W", "b")
        .await
        .unwrap();
    let page = format!("page-{}", caldav_portal::oidc::random_token());

    // Generated, not fixed: `caldav_calendar_uri` is UNIQUE, so a literal
    // collides with this test's own previous run. The same mistake cost a
    // red suite once already.
    let uri = format!("/calendars/u1/{}/", username());

    let first = db
        .claim_link(id, conn, &page, "Work", &uri)
        .await
        .unwrap()
        .expect("the first claim wins");
    db.release_link(first).await.unwrap();

    let again = db.claim_link(id, conn, &page, "Work", &uri).await.unwrap();
    assert!(again.is_some(), "a retry after a release must succeed");
}

#[tokio::test]
async fn the_same_page_cannot_be_linked_twice() {
    let db = db().await;
    let id = db.upsert_account(&sub(), "a@example.com").await.unwrap();
    let conn = db
        .put_notion_connection(id, "tok", &username(), "W", "b")
        .await
        .unwrap();
    let page = format!("page-{}", caldav_portal::oidc::random_token());

    assert!(db
        .claim_link(
            id,
            conn,
            &page,
            "Work",
            &format!("/calendars/u1/{}/", username())
        )
        .await
        .unwrap()
        .is_some());
    assert!(
        db.claim_link(
            id,
            conn,
            &page,
            "Work",
            &format!("/calendars/u1/{}/", username())
        )
        .await
        .unwrap()
        .is_none(),
        "two calendars racing to own one Notion database is the thing the \
         constraint exists to stop"
    );
    assert_eq!(db.links(id).await.unwrap().len(), 1);
}

#[tokio::test]
async fn a_connection_token_is_not_readable_across_accounts() {
    let db = db().await;
    let mine = db.upsert_account(&sub(), "a@example.com").await.unwrap();
    let theirs = db.upsert_account(&sub(), "b@example.com").await.unwrap();
    let conn = db
        .put_notion_connection(theirs, "their-token", &username(), "W", "b")
        .await
        .unwrap();

    assert_eq!(
        db.connection_token(mine, conn).await.unwrap(),
        None,
        "reading by connection id alone would hand over someone else's \
         Notion token"
    );
    assert_eq!(
        db.connection_token(theirs, conn).await.unwrap().as_deref(),
        Some("their-token")
    );
}

/// Links to server routes must opt out of the client router.
///
/// A source-level check, which is unusual and earned. leptos_router
/// intercepts every same-origin anchor click and resolves it against the
/// *client* route table. `/signin`, `/signout` and `/notion/connect` are
/// plain axum handlers returning 303, so they are not in that table: the
/// router finds no match, renders NotFound, and the request never leaves the
/// browser. The URL bar changes, so it reads as a routing bug rather than a
/// link that was never followed.
///
/// Every curl of those paths answered correctly, every other test passed, and
/// the page said "Not found". Nothing below the browser can see this, which
/// is why the check is on the source.
#[test]
fn server_routes_are_only_linked_through_server_link() {
    const SERVER_ROUTES: [&str; 6] = [
        "/signin",
        "/signout",
        "/notion/connect",
        "/notion/callback",
        "/google/connect",
        "/google/callback",
    ];
    let mut offenders = Vec::new();

    for entry in std::fs::read_dir("src/pages").expect("src/pages") {
        let path = entry.expect("entry").path();
        if path.extension().and_then(|e| e.to_str()) != Some("rs") {
            continue;
        }
        let src = std::fs::read_to_string(&path).expect("read");
        // Split on `<a` followed by any whitespace -- not `"<a "`, which was
        // the first spelling and missed every anchor written across lines.
        // A mutation check caught that: putting a raw multi-line anchor back
        // left this test green.
        let chunks: Vec<&str> = src
            .match_indices("<a")
            .filter(|(i, _)| {
                src[i + 2..]
                    .chars()
                    .next()
                    .map(|c| c.is_whitespace())
                    .unwrap_or(false)
            })
            .map(|(i, _)| &src[i..])
            .collect();
        for chunk in chunks {
            let head: String = chunk.chars().take(400).collect();
            for route in SERVER_ROUTES {
                if head.contains(&format!("\"{route}\"")) && !head.contains("rel=\"external\"") {
                    offenders.push(format!(
                        "{}: <a> to {route} without rel=external",
                        path.display()
                    ));
                }
            }
        }
    }

    // A second pass, for the gap the first one has. The check above looks
    // for the route spelled out beside the anchor; an `href=some_variable`
    // never spells anything, so an anchor whose target is computed slipped
    // through. That is exactly how `/notion/connect?google_calendar=...`
    // shipped as a raw anchor and rendered "Not found".
    //
    // Two things this pass had to learn, both from its own false positives:
    //
    //  - Scan to the end of the opening tag rather than a fixed number of
    //    characters. The first spelling read 400 chars and flagged an anchor
    //    whose `rel="external"` sat behind a long comment.
    //  - `target="_blank"` is an exemption, not an oversight. leptos_router
    //    leaves those alone, which is why the Notion link is allowed to carry
    //    `rel="noopener noreferrer"` instead.
    for entry in std::fs::read_dir("src/pages").expect("src/pages") {
        let path = entry.expect("entry").path();
        if path.extension().and_then(|e| e.to_str()) != Some("rs") {
            continue;
        }
        let src = std::fs::read_to_string(&path).expect("read");
        for (i, _) in src.match_indices("<a") {
            if !src[i + 2..]
                .chars()
                .next()
                .is_some_and(|c| c.is_whitespace())
            {
                continue;
            }
            let Some(end) = src[i..].find('>') else {
                continue;
            };
            // Comments inside the tag are prose, not attributes, and the
            // word "external" appears in plenty of them.
            let tag: String = src[i..i + end]
                .lines()
                .map(|l| match l.find("//") {
                    Some(c) => &l[..c],
                    None => l,
                })
                .collect::<Vec<_>>()
                .join(" ");
            let Some(h) = tag.find("href=") else { continue };
            if tag[h + "href=".len()..].starts_with('"') {
                continue;
            }
            if tag.contains("rel=\"external\"") || tag.contains("target=\"_blank\"") {
                continue;
            }
            offenders.push(format!(
                "{}: <a> with a computed href, no rel=external and no target=_blank",
                path.display()
            ));
        }
    }

    assert!(
        offenders.is_empty(),
        "use ui::ServerLink for these -- {offenders:#?}"
    );
}

#[tokio::test]
async fn the_id_token_is_kept_for_logout_and_dies_with_the_session() {
    // Signing out has to end the session at Keycloak too, and that needs
    // `id_token_hint`. Without it the provider keeps its own SSO session, the
    // next sign-in is recognised silently, and "log out" logs you straight
    // back in as the same account.
    let db = db().await;
    let id = db.upsert_account(&sub(), "a@example.com").await.unwrap();
    let sid = caldav_portal::oidc::random_token();

    db.create_session(&sid, id, "header.payload.signature")
        .await
        .unwrap();
    assert_eq!(
        db.session_id_token(&sid).await.unwrap().as_deref(),
        Some("header.payload.signature")
    );

    db.delete_session(&sid).await.unwrap();
    assert_eq!(
        db.session_id_token(&sid).await.unwrap(),
        None,
        "it is a credential; it must not outlive the session row"
    );
}

#[tokio::test]
async fn a_reconnect_flow_is_remembered_as_one() {
    // "Add a calendar" and "Reconnect" are the same OAuth round trip, and
    // Notion duplicates the template on both -- so without the intent coming
    // back, repairing a dead connection would silently add a second
    // calendar. Fixing something would grow the list.
    let db = db().await;
    let id = db.upsert_account(&sub(), "a@example.com").await.unwrap();

    let add = caldav_portal::oidc::random_token();
    let again = caldav_portal::oidc::random_token();
    db.start_notion_flow(&add, id, "add", None).await.unwrap();
    db.start_notion_flow(&again, id, "reconnect", None)
        .await
        .unwrap();

    assert_eq!(
        db.finish_notion_flow(&add).await.unwrap(),
        Some((id, "add".to_string(), None))
    );
    assert_eq!(
        db.finish_notion_flow(&again).await.unwrap(),
        Some((id, "reconnect".to_string(), None)),
        "the callback has to know which button was pressed"
    );
}

/// The invariant 0010 adds: a link names a Notion database, or it is not a
/// link.
///
/// Its own schema. These tests add and drop a table-level constraint, and
/// the rest of this file shares one database -- isolation here is not
/// tidiness, it is the difference between a real failure and a race.
mod a_link_has_a_database {
    use caldav_portal::db::Db;

    /// A schema of its own, migrated, dropped when the test ends.
    async fn scoped() -> (Db, sqlx::PgPool, String) {
        let url = std::env::var("PORTAL_TEST_DATABASE_URL").unwrap_or_else(|_| {
            "postgres://postgres:bench@127.0.0.1:55432/caldav_portal_test".into()
        });
        let schema = format!("t{}", caldav_portal::oidc::random_token());
        let admin = sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .connect(&url)
            .await
            .expect("Postgres must be running");
        sqlx::raw_sql(&format!("CREATE SCHEMA {schema}"))
            .execute(&admin)
            .await
            .unwrap();
        admin.close().await;

        let sep = if url.contains('?') { '&' } else { '?' };
        let scoped = format!("{url}{sep}options=-c%20search_path%3D{schema}");
        let db = Db::connect(&scoped).await.unwrap();
        db.migrate().await.unwrap();
        let raw = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect(&scoped)
            .await
            .unwrap();
        (db, raw, schema)
    }

    async fn validated(raw: &sqlx::PgPool) -> bool {
        use sqlx::Row;
        sqlx::query(
            "SELECT convalidated FROM pg_constraint
             WHERE conname = 'calendar_link_has_database'
               AND conrelid = 'calendar_link'::regclass",
        )
        .fetch_one(raw)
        .await
        .unwrap()
        .get("convalidated")
    }

    /// Simulates the real history: rows written before the constraint
    /// existed. It has to be dropped first, because NOT VALID still refuses
    /// new rows -- which is the point of it, and also why a legacy row
    /// cannot simply be inserted.
    async fn plant_a_legacy_row(raw: &sqlx::PgPool) {
        sqlx::raw_sql(
            "ALTER TABLE calendar_link DROP CONSTRAINT IF EXISTS calendar_link_has_database;
             INSERT INTO account (keycloak_sub, email) VALUES ('legacy-sub', 'legacy@example.com');
             INSERT INTO notion_connection (account_id, access_token, workspace_id, workspace_name)
               SELECT id, 'tok', 'ws-1', 'ws' FROM account WHERE keycloak_sub = 'legacy-sub';
             INSERT INTO calendar_link
               (account_id, notion_connection_id, notion_database_id, display_name,
                caldav_calendar_uri, notion_parent_page)
             SELECT a.id, c.id, NULL, 'Legacy', '/calendars/legacy/notion-aaaaaaaaaaaa/', 'page-1'
             FROM account a JOIN notion_connection c ON c.account_id = a.id
             WHERE a.keycloak_sub = 'legacy-sub';",
        )
        .execute(raw)
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn a_new_link_without_a_database_is_refused() {
        let (_db, raw, schema) = scoped().await;
        let err = sqlx::raw_sql(
            "INSERT INTO account (keycloak_sub, email) VALUES ('s', 'e@example.com');
             INSERT INTO notion_connection (account_id, access_token, workspace_id, workspace_name)
               SELECT id, 'tok', 'ws-1', 'ws' FROM account WHERE keycloak_sub = 's';
             INSERT INTO calendar_link
               (account_id, notion_connection_id, notion_database_id, display_name,
                caldav_calendar_uri)
             SELECT a.id, c.id, NULL, 'No database', '/calendars/x/y/'
             FROM account a JOIN notion_connection c ON c.account_id = a.id
             WHERE a.keycloak_sub = 's';",
        )
        .execute(&raw)
        .await;
        assert!(err.is_err(), "a link with no database id was accepted");
        drop_schema(&schema).await;
    }

    #[tokio::test]
    async fn a_legacy_row_does_not_stop_the_migration() {
        // The one that matters for production right now: migrate() runs at
        // startup on every replica, so a migration that refuses while a
        // stale row exists is not a failed migration, it is a crash loop.
        let (db, raw, schema) = scoped().await;
        plant_a_legacy_row(&raw).await;

        db.migrate()
            .await
            .expect("a legacy row must not fail migrate");
        assert!(
            !validated(&raw).await,
            "the constraint claims to be validated while a NULL row exists"
        );

        // And it still refuses anything new, which is what NOT VALID buys:
        // the legacy row is tolerated, another one is not.
        let again = sqlx::raw_sql(
            "INSERT INTO calendar_link
               (account_id, notion_connection_id, notion_database_id, display_name,
                caldav_calendar_uri)
             SELECT a.id, c.id, NULL, 'Another', '/calendars/legacy/second/'
             FROM account a JOIN notion_connection c ON c.account_id = a.id
             WHERE a.keycloak_sub = 'legacy-sub';",
        )
        .execute(&raw)
        .await;
        assert!(again.is_err(), "NOT VALID let a second NULL row in");
        drop_schema(&schema).await;
    }

    #[tokio::test]
    async fn it_validates_itself_once_the_legacy_row_is_gone() {
        let (db, raw, schema) = scoped().await;
        plant_a_legacy_row(&raw).await;
        db.migrate().await.unwrap();
        assert!(!validated(&raw).await);

        sqlx::raw_sql("DELETE FROM calendar_link WHERE notion_database_id IS NULL")
            .execute(&raw)
            .await
            .unwrap();
        db.migrate().await.unwrap();
        assert!(
            validated(&raw).await,
            "the constraint stayed NOT VALID after the last NULL row went"
        );
        drop_schema(&schema).await;
    }

    async fn drop_schema(schema: &str) {
        let url = std::env::var("PORTAL_TEST_DATABASE_URL").unwrap_or_else(|_| {
            "postgres://postgres:bench@127.0.0.1:55432/caldav_portal_test".into()
        });
        if let Ok(pool) = sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .connect(&url)
            .await
        {
            let _ = sqlx::raw_sql(&format!("DROP SCHEMA IF EXISTS {schema} CASCADE"))
                .execute(&pool)
                .await;
        }
    }
}

/// A collision that is not a replay must not be absorbed.
#[tokio::test]
async fn two_databases_landing_on_one_uri_is_an_error_not_a_shrug() {
    // What this stands for: three Notion databases duplicated from one
    // template came back with ids sharing their first thirteen characters,
    // the slug truncated to twelve, and all three produced the same
    // collection URI. `ON CONFLICT DO NOTHING` with no target swallowed the
    // second and third inserts, `claim_link` answered None, and the caller
    // read None as "already linked" and told the user the calendar had been
    // created. Three connects, one calendar, three confirmations.
    //
    // The slug now carries the whole id so the collision is gone, but the
    // swallowing is the part that made it silent, and it would have hidden
    // the next cause just as well.
    let db = db().await;
    let id = db.upsert_account(&sub(), "a@example.com").await.unwrap();
    let conn = db
        .put_notion_connection(id, "tok", &username(), "W", "b")
        .await
        .unwrap();
    let uri = format!("/calendars/u1/{}/", username());

    db.claim_link(id, conn, &format!("db-{}", sub()), "Work", &uri)
        .await
        .unwrap()
        .expect("the first claim wins");

    // A *different* database, same URI.
    let second = db
        .claim_link(id, conn, &format!("db-{}", sub()), "Work", &uri)
        .await;
    assert!(
        second.is_err(),
        "a second database on the same URI came back as success: {second:?}"
    );
}

#[tokio::test]
async fn the_same_database_twice_is_still_absorbed() {
    // The behaviour the named conflict target must keep: a refresh or a
    // double-tap on the callback replays it, and that has to find the link
    // already there rather than erroring at the user.
    let db = db().await;
    let id = db.upsert_account(&sub(), "a@example.com").await.unwrap();
    let conn = db
        .put_notion_connection(id, "tok", &username(), "W", "b")
        .await
        .unwrap();
    let database = format!("db-{}", sub());

    db.claim_link(
        id,
        conn,
        &database,
        "Work",
        &format!("/calendars/u1/{}/", username()),
    )
    .await
    .unwrap()
    .expect("the first claim wins");

    let replay = db
        .claim_link(
            id,
            conn,
            &database,
            "Work",
            &format!("/calendars/u1/{}/", username()),
        )
        .await
        .expect("a replay must not be an error");
    assert!(replay.is_none(), "a replay must report the link as taken");
}

/// Reading a link whose destination is Google must not panic.
///
/// `calendar_link.caldav_calendar_uri` became nullable when the Google
/// destination arrived, and `links()` was still reading it as a plain
/// `String`. Every Google link would have made `/me` panic on load -- not
/// the link's own row, the whole page, for an account that had one. It never
/// fired in development because nothing had created a Google link yet, which
/// is exactly the kind of gap a test closes and a manual check does not.
#[tokio::test]
async fn a_google_link_is_readable_rather_than_a_panic() {
    use caldav_portal::db::LinkDestination;

    let db = db().await;
    let account = db.upsert_account(&sub(), "g@example.com").await.unwrap();
    let conn = db
        .put_notion_connection(account, "secret_t", "ws-g", "Workspace", "bot")
        .await
        .unwrap();
    let google = db
        .put_google_connection(account, &sub(), "g@example.com", "1//refresh")
        .await
        .unwrap();

    let link = db
        .claim_google_link(
            account,
            conn,
            "db-g",
            "Work",
            google,
            "cal@group.calendar.google.com",
        )
        .await
        .unwrap()
        .expect("a fresh database is not a replay");

    let links = db.links(account).await.unwrap();
    let row = links
        .iter()
        .find(|l| l.id == link)
        .expect("the link is listed");
    match &row.destination {
        LinkDestination::Google { calendar_id, email } => {
            assert_eq!(calendar_id, "cal@group.calendar.google.com");
            // Carried from the connection, so the row can say *which*
            // account without a second query per link.
            assert_eq!(email, "g@example.com");
        }
        other => panic!("expected a google destination, got {other:?}"),
    }
    // The key everything the bridge stores is filed under.
    assert_eq!(row.destination.key(), "cal@group.calendar.google.com");
}
