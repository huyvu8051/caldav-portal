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
    migrate_once(&db).await;
    db
}

/// Migrated once per test binary, not once per test.
///
/// Not tidiness: `migrate()` runs `CREATE INDEX IF NOT EXISTS`, which takes
/// a ShareLock on the table, and tests run concurrently. A migration
/// holding that lock on `resource` while another test's open transaction
/// holds a row lock there and reaches for `sync_pair` is a lock cycle, and
/// Postgres resolves it by killing one of them. It showed up as
/// `deadlock detected` in whichever test lost, which reads as a bug in that
/// test rather than in the harness.
///
/// Worth keeping in mind outside the tests too: `migrate()` runs at startup
/// on every replica, so a replica starting while another serves traffic can
/// deadlock against live writes the same way.
async fn migrate_once(db: &Db) {
    static ONCE: tokio::sync::OnceCell<()> = tokio::sync::OnceCell::const_new();
    ONCE.get_or_init(|| async {
        db.migrate().await.expect("migrate");
    })
    .await;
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

/// A CalDAV destination, named after the database like the real caller does.
fn into_caldav(uri: &str, name: &str) -> caldav_portal::db::NewTarget {
    caldav_portal::db::NewTarget::Caldav {
        collection: uri.to_string(),
        name: name.to_string(),
    }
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

    // Generated, not fixed: a collection path is unique across the whole
    // install (`resource_caldav_path_is_global`), so a literal collides with
    // this test's own previous run. The same mistake cost a red suite once
    // already.
    let uri = format!("/calendars/u1/{}/", username());

    let first = db
        .claim_pair(id, conn, &page, "Work", into_caldav(&uri, "Work"))
        .await
        .unwrap()
        .expect("the first claim wins");
    db.rollback_claim(id, first).await.unwrap();

    let again = db
        .claim_pair(id, conn, &page, "Work", into_caldav(&uri, "Work"))
        .await
        .unwrap();
    assert!(again.is_some(), "a retry after a release must succeed");
    assert_eq!(
        db.pairs(id).await.unwrap().len(),
        1,
        "the release left a second pair behind"
    );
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

    let uri = format!("/calendars/u1/{}/", username());
    assert!(db
        .claim_pair(id, conn, &page, "Work", into_caldav(&uri, "Work"))
        .await
        .unwrap()
        .is_some());
    assert!(
        db.claim_pair(id, conn, &page, "Work", into_caldav(&uri, "Work"))
            .await
            .unwrap()
            .is_none(),
        "two calendars racing to own one Notion database is the thing the \
         constraint exists to stop"
    );
    assert_eq!(db.pairs(id).await.unwrap().len(), 1);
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

/// What the schema refuses, tested against the schema rather than the code.
///
/// These are the constraints the resource model is *for*: the old shape
/// enforced "exactly one destination" with a six-clause CHECK on nullable
/// columns, and could not enforce "the source is a Notion database" at all.
///
/// Their own schema. The rest of this file shares one database, and a test
/// that inserts deliberately-invalid rows should not race with one that
/// counts rows.
mod the_schema_refuses {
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

    /// An account with both grants and one resource of every kind.
    async fn fixture(raw: &sqlx::PgPool) {
        sqlx::raw_sql(
            "INSERT INTO account (keycloak_sub, email, caldav_username)
                  VALUES ('s', 'e@example.com', 'u1');
             INSERT INTO notion_connection (account_id, access_token, workspace_id, workspace_name)
                  SELECT id, 'tok', 'ws-1', 'ws' FROM account WHERE keycloak_sub = 's';
             INSERT INTO google_connection (account_id, google_sub, email, refresh_token)
                  SELECT id, 'gsub', 'g@example.com', '1//r' FROM account WHERE keycloak_sub = 's';
             INSERT INTO resource (account_id, kind, external_id, display_name, notion_connection_id)
                  SELECT a.id, 'notion_database', 'db-1', 'Work', c.id
                    FROM account a JOIN notion_connection c ON c.account_id = a.id
                   WHERE a.keycloak_sub = 's';
             INSERT INTO resource (account_id, kind, external_id, display_name)
                  SELECT id, 'caldav_calendar', '/calendars/u1/db-1/', 'Work'
                    FROM account WHERE keycloak_sub = 's';
             INSERT INTO resource (account_id, kind, external_id, display_name, google_connection_id)
                  SELECT a.id, 'google_calendar', 'cal@group.calendar.google.com', 'Personal', g.id
                    FROM account a JOIN google_connection g ON g.account_id = a.id
                   WHERE a.keycloak_sub = 's';",
        )
        .execute(raw)
        .await
        .unwrap();
    }

    /// The constraint the table-per-kind shape could not have had.
    ///
    /// With `notion_database`, `caldav_calendar` and `google_calendar` as
    /// three tables joined by a relation table of `(kind, id)` pairs, this
    /// row would insert: Postgres has no polymorphic REFERENCES, so nothing
    /// would check that a source id names a database rather than a calendar,
    /// and the rule would live in a trigger or in the application. The
    /// composite foreign key on `(id, kind)` is what makes it a schema fact.
    #[tokio::test]
    async fn a_calendar_cannot_be_the_source_of_a_pair() {
        let (_db, raw, schema) = scoped().await;
        fixture(&raw).await;
        let err = sqlx::raw_sql(
            "INSERT INTO sync_pair (account_id, source_id, target_id, target_kind)
                  SELECT c.account_id, c.id, g.id, 'google_calendar'
                    FROM resource c, resource g
                   WHERE c.kind = 'caldav_calendar' AND g.kind = 'google_calendar';",
        )
        .execute(&raw)
        .await;
        assert!(
            err.is_err(),
            "a CalDAV collection was accepted as the source of a sync"
        );
        drop_schema(&schema).await;
    }

    /// The other half: events cannot flow into a Notion database.
    #[tokio::test]
    async fn a_database_cannot_be_the_target_of_a_pair() {
        let (_db, raw, schema) = scoped().await;
        fixture(&raw).await;
        let err = sqlx::raw_sql(
            "INSERT INTO sync_pair (account_id, source_id, target_id, target_kind)
                  SELECT d.account_id, d.id, d.id, 'notion_database'
                    FROM resource d WHERE d.kind = 'notion_database';",
        )
        .execute(&raw)
        .await;
        assert!(err.is_err(), "a Notion database was accepted as a target");
        drop_schema(&schema).await;
    }

    /// A resource reached through the wrong kind of grant.
    ///
    /// This is what the old `calendar_link_one_destination` CHECK was doing
    /// with six clauses across four nullable columns. Here the rule is one
    /// clause per kind and it reads as a sentence.
    #[tokio::test]
    async fn a_google_calendar_cannot_hang_off_a_notion_grant() {
        let (_db, raw, schema) = scoped().await;
        fixture(&raw).await;
        let err = sqlx::raw_sql(
            "INSERT INTO resource (account_id, kind, external_id, notion_connection_id)
                  SELECT c.account_id, 'google_calendar', 'wrong@group.calendar.google.com', c.id
                    FROM notion_connection c;",
        )
        .execute(&raw)
        .await;
        assert!(err.is_err(), "a Google calendar took a Notion grant");
        drop_schema(&schema).await;
    }

    /// A calendar can be filled by two sources, and exactly one of them
    /// carries the direction back out of it.
    ///
    /// The first half is the feature; the second is what makes it safe. With
    /// two sources importing a hand-made calendar event, the
    /// calendar-to-source pass would run twice and make two copies -- and
    /// "which source does a hand-made event belong to" is a question the
    /// data cannot answer. `sync_pair_inbox` settles it by letting exactly
    /// one sync per calendar carry that direction.
    #[tokio::test]
    async fn a_calendar_takes_two_sources_but_one_inbox() {
        let (_db, raw, schema) = scoped().await;
        fixture(&raw).await;
        sqlx::raw_sql(
            "INSERT INTO resource (account_id, kind, external_id, display_name, notion_connection_id)
                  SELECT a.id, 'notion_database', 'db-2', 'Other', c.id
                    FROM account a JOIN notion_connection c ON c.account_id = a.id;
             INSERT INTO sync_pair
               (account_id, source_id, source_kind, target_id, target_kind, receives_new)
                  SELECT d.account_id, d.id, 'notion_database', g.id, 'google_calendar', true
                    FROM resource d, resource g
                   WHERE d.external_id = 'db-1' AND g.kind = 'google_calendar';",
        )
        .execute(&raw)
        .await
        .unwrap();

        // A second source on the same calendar, push-only. Allowed.
        sqlx::raw_sql(
            "INSERT INTO sync_pair
               (account_id, source_id, source_kind, target_id, target_kind, receives_new)
                  SELECT d.account_id, d.id, 'notion_database', g.id, 'google_calendar', false
                    FROM resource d, resource g
                   WHERE d.external_id = 'db-2' AND g.kind = 'google_calendar';",
        )
        .execute(&raw)
        .await
        .expect("a calendar must be fillable by two sources");

        // A second *inbox* on the same calendar. Refused.
        let err = sqlx::raw_sql(
            "UPDATE sync_pair SET receives_new = true
              WHERE source_id = (SELECT id FROM resource WHERE external_id = 'db-2');",
        )
        .execute(&raw)
        .await;
        assert!(err.is_err(), "one calendar ended up with two inboxes");
        drop_schema(&schema).await;
    }

    /// The same two things connected twice is one sync, not two.
    #[tokio::test]
    async fn the_same_pair_cannot_be_recorded_twice() {
        let (_db, raw, schema) = scoped().await;
        fixture(&raw).await;
        let twice = "INSERT INTO sync_pair
               (account_id, source_id, source_kind, target_id, target_kind, receives_new)
                  SELECT d.account_id, d.id, 'notion_database', g.id, 'google_calendar', false
                    FROM resource d, resource g
                   WHERE d.kind = 'notion_database' AND g.kind = 'google_calendar';";
        sqlx::raw_sql(twice).execute(&raw).await.unwrap();
        assert!(
            sqlx::raw_sql(twice).execute(&raw).await.is_err(),
            "two cursors over one stream"
        );
        drop_schema(&schema).await;
    }

    /// A resource syncing with itself is a loop with no base case.
    #[tokio::test]
    async fn a_resource_cannot_sync_with_itself() {
        let (_db, raw, schema) = scoped().await;
        fixture(&raw).await;
        let err = sqlx::raw_sql(
            "INSERT INTO sync_pair
               (account_id, source_id, source_kind, target_id, target_kind)
                  SELECT g.account_id, g.id, 'google_calendar', g.id, 'google_calendar'
                    FROM resource g WHERE g.kind = 'google_calendar';",
        )
        .execute(&raw)
        .await;
        assert!(err.is_err(), "a calendar was connected to itself");
        drop_schema(&schema).await;
    }

    /// A collection path belongs to one account across the whole install.
    ///
    /// caldav-rs's namespace is global, not per account, so the per-account
    /// `UNIQUE (account_id, kind, external_id)` is not enough on its own:
    /// two accounts holding one path would be two portals writing into one
    /// collection.
    #[tokio::test]
    async fn two_accounts_cannot_hold_one_collection_path() {
        let (_db, raw, schema) = scoped().await;
        fixture(&raw).await;
        let err = sqlx::raw_sql(
            "INSERT INTO account (keycloak_sub, email) VALUES ('s2', 'e2@example.com');
             INSERT INTO resource (account_id, kind, external_id)
                  SELECT id, 'caldav_calendar', '/calendars/u1/db-1/'
                    FROM account WHERE keycloak_sub = 's2';",
        )
        .execute(&raw)
        .await;
        assert!(err.is_err(), "two accounts took one collection path");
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

/// Two databases on one collection path is now a feature, not a collision.
///
/// It used to be the bug this test was written for: three databases
/// duplicated from one Notion template produced ids sharing their first
/// thirteen characters, the slug truncated to twelve, and all three landed
/// on one URI. `ON CONFLICT DO NOTHING` with no target swallowed the second
/// and third, the caller read `None` as "already linked", and reported
/// success three times for one calendar.
///
/// The slug carries the whole id now, and a calendar filled by two sources
/// is something the model means rather than something it suffered. What has
/// to survive from that bug is the *named* conflict target: it is still
/// `(source_id, target_id)`, so a replay is absorbed and nothing else is.
#[tokio::test]
async fn two_databases_can_share_one_calendar() {
    let db = db().await;
    let id = db.upsert_account(&sub(), "a@example.com").await.unwrap();
    let conn = db
        .put_notion_connection(id, "tok", &username(), "W", "b")
        .await
        .unwrap();
    let uri = format!("/calendars/u1/{}/", username());

    db.claim_pair(
        id,
        conn,
        &format!("db-{}", sub()),
        "Work",
        into_caldav(&uri, "Work"),
    )
    .await
    .unwrap()
    .expect("the first claim wins");

    // A *different* database, same calendar.
    let second = db
        .claim_pair(
            id,
            conn,
            &format!("db-{}", sub()),
            "Other",
            into_caldav(&uri, "Work"),
        )
        .await
        .unwrap()
        .expect("a second source on one calendar is allowed");

    let pairs = db.pairs(id).await.unwrap();
    assert_eq!(pairs.len(), 2, "{pairs:?}");
    // Exactly one of them carries the calendar-to-source direction. The
    // bridge runs that one and leaves the other recorded and inert, which
    // is the only arrangement that does not have them copying each other's
    // events back every pass.
    let inboxes: Vec<i64> = pairs
        .iter()
        .filter(|p| p.receives_new)
        .map(|p| p.id)
        .collect();
    assert_eq!(inboxes.len(), 1, "{pairs:?}");
    assert_ne!(inboxes[0], second, "the newcomer took over the inbox");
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

    let uri = format!("/calendars/u1/{}/", username());
    db.claim_pair(id, conn, &database, "Work", into_caldav(&uri, "Work"))
        .await
        .unwrap()
        .expect("the first claim wins");

    let replay = db
        .claim_pair(id, conn, &database, "Work", into_caldav(&uri, "Work"))
        .await
        .expect("a replay must not be an error");
    assert!(replay.is_none(), "a replay must report the link as taken");
}

/// A Google link is readable, and names its calendar without asking Google.
///
/// Two bugs are nailed down here. The first: `caldav_calendar_uri` became
/// nullable when the Google destination arrived and the reader was still
/// taking it as a plain `String`, so one Google link panicked the whole
/// `/me` page -- which never fired in development because nothing had
/// created one yet.
///
/// The second is the reason for `resource.display_name`. The row used to
/// carry the calendar *id*, and the page turned it into a name using the
/// list the Google picker had loaded, so no link row could be drawn until
/// Google answered. Here the name comes out of the same query as the row.
#[tokio::test]
async fn a_google_link_is_readable_and_already_named() {
    use caldav_portal::db::{Kind, NewTarget};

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

    let pair = db
        .claim_pair(
            account,
            conn,
            "db-g",
            "Work",
            NewTarget::Google {
                connection_id: google,
                calendar_id: "cal@group.calendar.google.com".into(),
                name: "Personal".into(),
            },
        )
        .await
        .unwrap()
        .expect("a fresh database is not a replay");

    let pairs = db.pairs(account).await.unwrap();
    let row = pairs
        .iter()
        .find(|p| p.id == pair)
        .expect("the pair is listed");
    assert_eq!(row.target.kind, Kind::GoogleCalendar);
    // The key everything the bridge stores is filed under.
    assert_eq!(row.target.external_id, "cal@group.calendar.google.com");
    assert_eq!(
        row.target.display_name, "Personal",
        "the row has to name the calendar without a call to Google"
    );
    // Carried from the connection, so the row can say *which* account
    // without a second query per link.
    assert_eq!(row.google_email.as_deref(), Some("g@example.com"));
    assert_eq!(row.source.external_id, "db-g");
    assert_eq!(row.source.display_name, "Work");
}

/// The capability the old shape forbade by constraint rather than by reason.
///
/// `calendar_link_one_destination` allowed a link exactly one destination,
/// so a Notion database could feed a CalDAV collection or a Google calendar
/// and never both. Nothing about the sync made that true; it was a side
/// effect of holding the destination in columns.
#[tokio::test]
async fn one_database_can_sync_into_both_a_collection_and_a_google_calendar() {
    use caldav_portal::db::{Kind, NewTarget};

    let db = db().await;
    let account = db.upsert_account(&sub(), "b@example.com").await.unwrap();
    let conn = db
        .put_notion_connection(account, "tok", &username(), "W", "b")
        .await
        .unwrap();
    let google = db
        .put_google_connection(account, &sub(), "b@example.com", "1//refresh")
        .await
        .unwrap();
    let database = format!("db-{}", sub());
    let uri = format!("/calendars/u1/{}/", username());

    db.claim_pair(account, conn, &database, "Work", into_caldav(&uri, "Work"))
        .await
        .unwrap()
        .expect("the collection is the first destination");
    db.claim_pair(
        account,
        conn,
        &database,
        "Work",
        NewTarget::Google {
            connection_id: google,
            calendar_id: format!("{}@group.calendar.google.com", username()),
            name: "Personal".into(),
        },
    )
    .await
    .unwrap()
    .expect("a second destination of a different kind is not a replay");

    let kinds: Vec<Kind> = db
        .pairs(account)
        .await
        .unwrap()
        .into_iter()
        .map(|p| p.target.kind)
        .collect();
    assert_eq!(kinds.len(), 2, "got {kinds:?}");
    assert!(kinds.contains(&Kind::CaldavCalendar));
    assert!(kinds.contains(&Kind::GoogleCalendar));
}

/// Unlinking one destination must not take the other's source with it.
///
/// `release_pair` deletes the Notion database too, but only when nothing
/// else syncs out of it. Getting that condition backwards would make
/// disconnecting a Google calendar silently delete the CalDAV link beside it
/// -- via `ON DELETE CASCADE`, so with no error anywhere.
#[tokio::test]
async fn releasing_one_destination_leaves_the_other_alone() {
    use caldav_portal::db::{Kind, NewTarget};

    let db = db().await;
    let account = db.upsert_account(&sub(), "c@example.com").await.unwrap();
    let conn = db
        .put_notion_connection(account, "tok", &username(), "W", "b")
        .await
        .unwrap();
    let google = db
        .put_google_connection(account, &sub(), "c@example.com", "1//refresh")
        .await
        .unwrap();
    let database = format!("db-{}", sub());
    let uri = format!("/calendars/u1/{}/", username());

    db.claim_pair(account, conn, &database, "Work", into_caldav(&uri, "Work"))
        .await
        .unwrap()
        .unwrap();
    let gpair = db
        .claim_pair(
            account,
            conn,
            &database,
            "Work",
            NewTarget::Google {
                connection_id: google,
                calendar_id: format!("{}@group.calendar.google.com", username()),
                name: "Personal".into(),
            },
        )
        .await
        .unwrap()
        .unwrap();

    db.rollback_claim(account, gpair).await.unwrap();

    let left = db.pairs(account).await.unwrap();
    assert_eq!(left.len(), 1, "got {left:?}");
    assert_eq!(left[0].target.kind, Kind::CaldavCalendar);
    assert_eq!(left[0].source.external_id, database);
}

/// A pair belongs to the account that made it.
#[tokio::test]
async fn a_pair_cannot_be_released_from_another_account() {
    let db = db().await;
    let mine = db.upsert_account(&sub(), "a@example.com").await.unwrap();
    let theirs = db.upsert_account(&sub(), "b@example.com").await.unwrap();
    let conn = db
        .put_notion_connection(mine, "tok", &username(), "W", "b")
        .await
        .unwrap();
    let uri = format!("/calendars/u1/{}/", username());
    let pair = db
        .claim_pair(
            mine,
            conn,
            &format!("db-{}", sub()),
            "Work",
            into_caldav(&uri, "Work"),
        )
        .await
        .unwrap()
        .unwrap();

    db.rollback_claim(theirs, pair).await.unwrap();
    assert_eq!(
        db.pairs(mine).await.unwrap().len(),
        1,
        "somebody else's id deleted this account's calendar"
    );
}

/// Names refresh from the provider, and only when they changed.
#[tokio::test]
async fn a_renamed_google_calendar_catches_up() {
    use caldav_portal::db::{Kind, NewTarget};

    let db = db().await;
    let account = db.upsert_account(&sub(), "r@example.com").await.unwrap();
    let conn = db
        .put_notion_connection(account, "tok", &username(), "W", "b")
        .await
        .unwrap();
    let google = db
        .put_google_connection(account, &sub(), "r@example.com", "1//refresh")
        .await
        .unwrap();
    let calendar_id = format!("{}@group.calendar.google.com", username());
    db.claim_pair(
        account,
        conn,
        &format!("db-{}", sub()),
        "Work",
        NewTarget::Google {
            connection_id: google,
            calendar_id: calendar_id.clone(),
            name: "Personal".into(),
        },
    )
    .await
    .unwrap()
    .unwrap();

    db.refresh_resource_names(
        account,
        Kind::GoogleCalendar,
        &[
            (calendar_id.clone(), "Family".to_string()),
            // A calendar this account has not linked. Listed by the picker,
            // absent from `resource`, and must not become a row.
            ("stranger@group.calendar.google.com".into(), "Nope".into()),
        ],
    )
    .await
    .unwrap();

    let pairs = db.pairs(account).await.unwrap();
    assert_eq!(pairs.len(), 1, "the refresh invented a row: {pairs:?}");
    assert_eq!(pairs[0].target.display_name, "Family");
}

/// Stopping a sync leaves the calendar, and the calendar can take another
/// database.
///
/// The pair of behaviours that make the inverse direction possible at all.
/// `release_pair` deletes the target, which is right for "remove this
/// calendar" and wrong for "switch which database fills it" -- and with only
/// the destructive option, a CalDAV calendar with nothing syncing into it was
/// a state the product could never reach, so the page had nothing to offer
/// on it.
#[tokio::test]
async fn stopping_a_sync_keeps_the_calendar_for_another_database() {
    use caldav_portal::db::Kind;

    let db = db().await;
    let account = db.upsert_account(&sub(), "k@example.com").await.unwrap();
    let conn = db
        .put_notion_connection(account, "tok", &username(), "W", "b")
        .await
        .unwrap();
    let uri = format!("/calendars/u1/{}/", username());
    let first = db
        .claim_pair(
            account,
            conn,
            &format!("db-{}", sub()),
            "Work",
            into_caldav(&uri, "Work"),
        )
        .await
        .unwrap()
        .unwrap();

    db.unpair(account, first).await.unwrap();

    assert!(db.pairs(account).await.unwrap().is_empty());
    let left = db.resources(account, Kind::CaldavCalendar).await.unwrap();
    assert_eq!(left.len(), 1, "the calendar went with the pair: {left:?}");
    assert_eq!(left[0].external_id, uri);
    // And the Notion database survived. It used to be deleted here, which
    // is what made the two inseparable: there was no state in which
    // somebody owned a database and a calendar and had not yet connected
    // them, so the page could never offer to.
    let dbs = db.resources(account, Kind::NotionDatabase).await.unwrap();
    assert_eq!(dbs.len(), 1, "removing a sync took the database: {dbs:?}");

    // A different database, same calendar. This is the flow the page now
    // offers on a row that says "Nothing syncs here yet".
    let second = db
        .claim_pair(
            account,
            conn,
            &format!("db-{}", sub()),
            "Other",
            into_caldav(&uri, "Work"),
        )
        .await
        .unwrap()
        .expect("an existing calendar can take another database");
    assert_ne!(first, second);

    let pairs = db.pairs(account).await.unwrap();
    assert_eq!(pairs.len(), 1);
    assert_eq!(pairs[0].target.external_id, uri);
    assert_eq!(
        pairs[0].target.display_name, "Work",
        "attaching a database renamed somebody's calendar under them"
    );
}

/// Removing a calendar still removes it.
///
/// The destructive path has to stay destructive. If `unpair` were wired to
/// the "Remove calendar" button by mistake, the collection would survive
/// every delete and the global index would then refuse to ever reuse the
/// path -- a failure with no visible symptom until somebody tried.
#[tokio::test]
async fn removing_a_calendar_frees_its_path() {
    use caldav_portal::db::Kind;

    let db = db().await;
    let account = db.upsert_account(&sub(), "d@example.com").await.unwrap();
    let conn = db
        .put_notion_connection(account, "tok", &username(), "W", "b")
        .await
        .unwrap();
    let uri = format!("/calendars/u1/{}/", username());
    let pair = db
        .claim_pair(
            account,
            conn,
            &format!("db-{}", sub()),
            "Work",
            into_caldav(&uri, "Work"),
        )
        .await
        .unwrap()
        .unwrap();

    db.rollback_claim(account, pair).await.unwrap();
    assert!(db
        .resources(account, Kind::CaldavCalendar)
        .await
        .unwrap()
        .is_empty());
}

/// The destination survives the redirect to Notion, whichever provider it is.
///
/// It used to be a single `google_calendar_id` column, which is the shape
/// `calendar_link` had: a column per provider, and no room for "a collection
/// that already exists" without a second one and a rule about which wins.
#[tokio::test]
async fn a_chosen_destination_comes_back_from_the_round_trip() {
    use caldav_portal::db::Kind;

    let db = db().await;
    let id = db.upsert_account(&sub(), "t@example.com").await.unwrap();

    for (kind, external) in [
        (Kind::GoogleCalendar, "cal@group.calendar.google.com"),
        (Kind::CaldavCalendar, "/calendars/u1/existing/"),
    ] {
        let state = caldav_portal::oidc::random_token();
        db.start_notion_flow(&state, id, "add", Some((kind, external)))
            .await
            .unwrap();
        assert_eq!(
            db.finish_notion_flow(&state).await.unwrap(),
            Some((id, "add".to_string(), Some((kind, external.to_string())))),
        );
    }

    // And no destination at all is still the default flow, which is what
    // makes a new collection.
    let state = caldav_portal::oidc::random_token();
    db.start_notion_flow(&state, id, "add", None).await.unwrap();
    assert_eq!(
        db.finish_notion_flow(&state).await.unwrap(),
        Some((id, "add".to_string(), None)),
    );
}

/// The same two things cannot be connected twice.
///
/// Through `pair_resources`, which is what the Syncs form calls, rather
/// than through raw SQL. The unique index is the guarantee; this is the
/// path that has to meet it and report it rather than swallow it.
#[tokio::test]
async fn connecting_the_same_two_things_twice_is_refused() {
    use caldav_portal::db::Kind;

    let db = db().await;
    let account = db.upsert_account(&sub(), "p@example.com").await.unwrap();
    let conn = db
        .put_notion_connection(account, "tok", &username(), "W", "b")
        .await
        .unwrap();
    let source = db
        .put_resource(
            account,
            Kind::NotionDatabase,
            &format!("db-{}", sub()),
            "Work",
            Some(conn),
        )
        .await
        .unwrap();
    let target = db
        .put_resource(
            account,
            Kind::CaldavCalendar,
            &format!("/calendars/u1/{}/", username()),
            "Work",
            None,
        )
        .await
        .unwrap();

    assert!(db
        .pair_resources(account, source, target)
        .await
        .unwrap()
        .is_some());
    assert!(
        db.pair_resources(account, source, target)
            .await
            .unwrap()
            .is_none(),
        "the same pair was recorded twice"
    );
    assert_eq!(db.pairs(account).await.unwrap().len(), 1);
}

/// Nobody can connect somebody else's resources.
#[tokio::test]
async fn resources_from_another_account_cannot_be_connected() {
    use caldav_portal::db::Kind;

    let db = db().await;
    let mine = db.upsert_account(&sub(), "a@example.com").await.unwrap();
    let theirs = db.upsert_account(&sub(), "b@example.com").await.unwrap();
    let conn = db
        .put_notion_connection(theirs, "tok", &username(), "W", "b")
        .await
        .unwrap();
    let their_source = db
        .put_resource(
            theirs,
            Kind::NotionDatabase,
            &format!("db-{}", sub()),
            "Theirs",
            Some(conn),
        )
        .await
        .unwrap();
    let their_target = db
        .put_resource(
            theirs,
            Kind::CaldavCalendar,
            &format!("/calendars/u1/{}/", username()),
            "Theirs",
            None,
        )
        .await
        .unwrap();

    assert!(db
        .pair_resources(mine, their_source, their_target)
        .await
        .unwrap()
        .is_none());
    assert!(db.pairs(theirs).await.unwrap().is_empty());
}

/// A calendar that already has a source refuses the OAuth path.
///
/// Not the sync table -- that is how a second source is meant to be added,
/// and it needs no round trip. This is the path that duplicates a Notion
/// database during consent, so it has to refuse *before* going, or there is
/// a database nobody asked for by the time it could say no.
#[tokio::test]
async fn a_filled_calendar_refuses_a_fresh_notion_round_trip() {
    use caldav_portal::db::Kind;

    let db = db().await;
    let account = db.upsert_account(&sub(), "f@example.com").await.unwrap();
    let conn = db
        .put_notion_connection(account, "tok", &username(), "W", "b")
        .await
        .unwrap();
    let uri = format!("/calendars/u1/{}/", username());

    // Nothing holds it yet: the flow would create it, which is ordinary.
    assert!(db
        .target_is_free(account, Kind::CaldavCalendar, &uri)
        .await
        .unwrap());

    db.claim_pair(
        account,
        conn,
        &format!("db-{}", sub()),
        "Work",
        into_caldav(&uri, "Work"),
    )
    .await
    .unwrap()
    .unwrap();

    assert!(
        !db.target_is_free(account, Kind::CaldavCalendar, &uri)
            .await
            .unwrap(),
        "a calendar with a source was offered to a round trip that would duplicate another"
    );
    // Somebody else's calendar at the same path is not this account's
    // business either way -- scoped, like every other read here.
    let other = db.upsert_account(&sub(), "o@example.com").await.unwrap();
    assert!(db
        .target_is_free(other, Kind::CaldavCalendar, &uri)
        .await
        .unwrap());
}

/// The portal's record of a Google account matches what Google reports --
/// except where dropping a row would take a sync with it.
///
/// This replaced the "add this calendar" step. Listing a calendar is no
/// longer a decision somebody makes, so the mirror has to be right on its
/// own: it inserts what is new, renames what changed, and prunes what is
/// gone. The prune is the part that can lose data, which is why it stops at
/// anything a sync points at.
#[tokio::test]
async fn mirroring_google_adds_renames_and_prunes_but_never_cuts_a_sync() {
    use caldav_portal::db::{Kind, NewTarget};

    let db = db().await;
    let account = db.upsert_account(&sub(), "m@example.com").await.unwrap();
    let notion = db
        .put_notion_connection(account, "tok", &username(), "W", "b")
        .await
        .unwrap();
    let google = db
        .put_google_connection(account, &sub(), "m@example.com", "1//r")
        .await
        .unwrap();
    let keep = format!("keep-{}@group.calendar.google.com", username());
    let drop = format!("drop-{}@group.calendar.google.com", username());

    db.mirror_google_calendars(
        account,
        google,
        &[(keep.clone(), "Keep".into()), (drop.clone(), "Drop".into())],
    )
    .await
    .unwrap();
    assert_eq!(
        db.resources(account, Kind::GoogleCalendar)
            .await
            .unwrap()
            .len(),
        2
    );

    // Something syncs into the one that is about to disappear from Google.
    db.claim_pair(
        account,
        notion,
        &format!("db-{}", sub()),
        "Work",
        NewTarget::Google {
            connection_id: google,
            calendar_id: drop.clone(),
            name: "Drop".into(),
        },
    )
    .await
    .unwrap()
    .unwrap();

    // Google now reports only `keep`, renamed, plus one it has not seen.
    let fresh = format!("new-{}@group.calendar.google.com", username());
    db.mirror_google_calendars(
        account,
        google,
        &[
            (keep.clone(), "Renamed".into()),
            (fresh.clone(), "Fresh".into()),
        ],
    )
    .await
    .unwrap();

    let held = db.resources(account, Kind::GoogleCalendar).await.unwrap();
    let by_id = |id: &str| held.iter().find(|r| r.external_id == id).cloned();

    assert_eq!(
        by_id(&keep).expect("still there").display_name,
        "Renamed",
        "a rename in Google did not reach the portal"
    );
    assert!(by_id(&fresh).is_some(), "a new calendar was not picked up");
    assert!(
        by_id(&drop).is_some(),
        "a calendar with a sync pointing at it was pruned, taking the sync with it"
    );
    assert_eq!(db.pairs(account).await.unwrap().len(), 1);
}

/// And one with nothing pointing at it does go.
#[tokio::test]
async fn a_google_calendar_that_vanished_and_synced_nothing_is_forgotten() {
    use caldav_portal::db::Kind;

    let db = db().await;
    let account = db.upsert_account(&sub(), "v@example.com").await.unwrap();
    let google = db
        .put_google_connection(account, &sub(), "v@example.com", "1//r")
        .await
        .unwrap();
    let gone = format!("gone-{}@group.calendar.google.com", username());

    db.mirror_google_calendars(account, google, &[(gone, "Gone".into())])
        .await
        .unwrap();
    db.mirror_google_calendars(account, google, &[])
        .await
        .unwrap();

    assert!(db
        .resources(account, Kind::GoogleCalendar)
        .await
        .unwrap()
        .is_empty());
}
