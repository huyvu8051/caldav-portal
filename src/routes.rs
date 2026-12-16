//! The parts of sign-in that are redirects rather than pages.
//!
//! These are plain axum handlers, not Leptos routes, because every one of
//! them answers with a 302 and a `Set-Cookie`. Rendering is not involved.

use axum::extract::{Extension, Query};
use axum::response::{IntoResponse, Redirect, Response};
use axum_extra::extract::cookie::{Cookie, CookieJar, SameSite};
use serde::Deserialize;

use crate::state::ServerState;

/// Name kept boring on purpose; it carries a random id and nothing else.
pub const SESSION_COOKIE: &str = "portal_session";

fn session_cookie(value: String, secure: bool) -> Cookie<'static> {
    let mut c = Cookie::new(SESSION_COOKIE, value);
    // HttpOnly: no page script has any reason to read this, and not being
    // readable is what stops one XSS from becoming a stolen session.
    c.set_http_only(true);
    // Lax rather than Strict: the login returns from Keycloak as a top-level
    // navigation from another origin, and Strict would withhold the cookie on
    // exactly that request -- the user would land signed in and look signed
    // out.
    c.set_same_site(SameSite::Lax);
    c.set_path("/");
    // Off over plain HTTP, or the browser drops it and development silently
    // never logs in. Driven by the configured base URL rather than guessed.
    c.set_secure(secure);
    c
}

pub async fn signin(Extension(state): Extension<ServerState>) -> Response {
    let (url, csrf, verifier, nonce) = crate::oidc::start(&state.oidc);
    if let Err(e) = state.db.start_login(&csrf, &verifier, &nonce).await {
        tracing::error!(error = %e, "could not record the login flow");
        return (
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            "sign-in unavailable",
        )
            .into_response();
    }
    Redirect::to(&url).into_response()
}

/// Sign-up, which is sign-in to a different Keycloak screen.
///
/// Identical to `signin` apart from where it sends the browser, including
/// recording the flow -- the callback consumes that row and has no way to
/// tell the two apart, which is the point. Someone who registers is signed in
/// when they come back, with no second round trip.
pub async fn signup(Extension(state): Extension<ServerState>) -> Response {
    let (url, csrf, verifier, nonce) = crate::oidc::start_registration(&state.oidc);
    if let Err(e) = state.db.start_login(&csrf, &verifier, &nonce).await {
        tracing::error!(error = %e, "could not record the registration flow");
        return (
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            "sign-up unavailable",
        )
            .into_response();
    }
    Redirect::to(&url).into_response()
}

#[derive(Deserialize)]
pub struct Callback {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
}

pub async fn callback(
    Extension(server): Extension<ServerState>,
    jar: CookieJar,
    Query(q): Query<Callback>,
) -> Response {
    if let Some(e) = q.error {
        tracing::warn!(error = %e, "Keycloak refused the login");
        return Redirect::to("/?error=denied").into_response();
    }
    let (Some(code), Some(state)) = (q.code, q.state) else {
        return Redirect::to("/?error=incomplete").into_response();
    };

    // Consumes the row. A replayed callback finds nothing and is refused,
    // which is the point of doing this before the token exchange.
    let Ok(Some((verifier, nonce, return_to))) = server.db.finish_login_with_return(&state).await
    else {
        tracing::warn!("callback with an unknown or expired state");
        return Redirect::to("/?error=expired").into_response();
    };

    let identity = match crate::oidc::finish(&server.oidc, code, verifier, nonce).await {
        Ok(i) => i,
        Err(e) => {
            tracing::warn!(error = %e, "token exchange or ID token verification failed");
            return Redirect::to("/?error=verify").into_response();
        }
    };

    let account_id = match server
        .db
        .upsert_account(&identity.subject, &identity.email)
        .await
    {
        Ok(id) => id,
        Err(e) => {
            tracing::error!(error = %e, "could not record the account");
            return Redirect::to("/?error=db").into_response();
        }
    };

    let sid = crate::oidc::random_token();
    if let Err(e) = server
        .db
        .create_session(&sid, account_id, &identity.id_token)
        .await
    {
        tracing::error!(error = %e, "could not create the session");
        return Redirect::to("/?error=db").into_response();
    }

    let destination = return_to
        .as_deref()
        .filter(|p| crate::mcp_oauth::is_safe_oauth_return_path(p))
        .unwrap_or("/me");

    (
        jar.add(session_cookie(sid, server.secure_cookies)),
        Redirect::to(destination),
    )
        .into_response()
}

pub async fn signout(Extension(server): Extension<ServerState>, jar: CookieJar) -> Response {
    let mut id_token = None;
    if let Some(c) = jar.get(SESSION_COOKIE) {
        // Read before the delete, and the delete happens either way: a logout
        // that leaves the local session alive because the provider hint could
        // not be fetched is worse than one that cannot reach the provider.
        id_token = server.db.session_id_token(c.value()).await.ok().flatten();
        // Deleted server-side as well as in the browser. Clearing only the
        // cookie leaves a session id that still works for anyone holding it.
        let _ = server.db.delete_session(c.value()).await;
    }

    // And then out to Keycloak, which is the half that was missing. Deleting
    // this portal's session left Keycloak's own SSO session intact, so the
    // next sign-in was recognised silently and came back as the same account
    // -- no screen, and no way to choose another. "Log out" that logs you
    // straight back in is the worst kind of working.
    let destination = crate::oidc::logout_url(&server.oidc, id_token.as_deref(), &server.base_url)
        .unwrap_or_else(|| "/".to_string());

    (
        jar.remove(Cookie::from(SESSION_COOKIE)),
        Redirect::to(&destination),
    )
        .into_response()
}

/// Resolves the session cookie to an account. Shared by the Notion routes,
/// which unlike sign-in start from someone already signed in.
async fn account_of(server: &ServerState, jar: &CookieJar) -> Option<i64> {
    let cookie = jar.get(SESSION_COOKIE)?;
    server
        .db
        .session_account(cookie.value())
        .await
        .ok()
        .flatten()
}

#[derive(Deserialize)]
pub struct ConnectQuery {
    /// Set when the destination is a Google calendar the person already
    /// picked.
    google_calendar: Option<String>,
    /// Set when the destination is a collection on our own server that
    /// already exists -- a calendar whose database was disconnected, being
    /// given a new one.
    ///
    /// Both absent is the default: make a new collection.
    caldav: Option<String>,
    /// `reconnect` replaces a dead token and must not create a calendar.
    /// Anything else, including absent, means "add a calendar".
    #[serde(default)]
    intent: Option<String>,
}

pub async fn notion_connect(
    Extension(server): Extension<ServerState>,
    jar: CookieJar,
    Query(q): Query<ConnectQuery>,
) -> Response {
    let Some(account_id) = account_of(&server, &jar).await else {
        // Not an error page: someone whose session expired while the tab was
        // open should land on sign-in, not on an explanation.
        return Redirect::to("/signin").into_response();
    };
    let intent = match q.intent.as_deref() {
        Some("reconnect") => "reconnect",
        _ => "add",
    };
    // Google wins if both arrive, which only a hand-typed URL can do. The
    // alternative is refusing, and refusing a round trip because two query
    // parameters disagreed is a worse page than picking one.
    let target = match (q.google_calendar.as_deref(), q.caldav.as_deref()) {
        (Some(id), _) => Some((crate::db::Kind::GoogleCalendar, id)),
        (None, Some(uri)) => Some((crate::db::Kind::CaldavCalendar, uri)),
        (None, None) => None,
    };
    // Refused here rather than on the way back, because Notion duplicates
    // the calendar database during consent: by the callback there is
    // already a database nobody asked for, and the only choices left are
    // to use it or to strand it. The sync table is where a calendar gets
    // a second source, and it needs no round trip at all.
    if let Some((kind, external_id)) = target {
        match server
            .db
            .target_is_free(account_id, kind, external_id)
            .await
        {
            Ok(false) => return Redirect::to("/me?notion=already-filled").into_response(),
            Ok(true) => {}
            Err(e) => {
                tracing::error!(error = %e, "could not check the chosen calendar");
                return Redirect::to("/me?error=db").into_response();
            }
        }
    }

    let state = crate::oidc::random_token();
    if let Err(e) = server
        .db
        .start_notion_flow(&state, account_id, intent, target)
        .await
    {
        tracing::error!(error = %e, "could not record the notion flow");
        return Redirect::to("/me?error=db").into_response();
    }
    Redirect::to(&server.notion.authorize_url(&state)).into_response()
}

pub async fn google_connect(Extension(server): Extension<ServerState>, jar: CookieJar) -> Response {
    let Some(account_id) = account_of(&server, &jar).await else {
        return Redirect::to("/signin").into_response();
    };
    let Some(google) = server.google.as_ref() else {
        // Absent config is a deployment without Google, not a fault. The
        // button is not rendered either, so reaching here means a stale tab
        // or a typed URL.
        return Redirect::to("/me?google=unconfigured").into_response();
    };
    let state = crate::oidc::random_token();
    if let Err(e) = server.db.start_google_flow(&state, account_id).await {
        tracing::error!(error = %e, "could not record the google flow");
        return Redirect::to("/me?error=db").into_response();
    }
    Redirect::to(&google.authorize_url(&state)).into_response()
}

#[derive(Deserialize)]
pub struct GoogleCallback {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
}

pub async fn google_callback(
    Extension(server): Extension<ServerState>,
    Query(q): Query<GoogleCallback>,
) -> Response {
    if let Some(e) = q.error {
        // `access_denied` is somebody pressing Cancel, which is a choice
        // rather than a fault.
        tracing::info!(error = %e, "google connect was not completed");
        return Redirect::to("/me?google=cancelled").into_response();
    }
    let (Some(code), Some(state)) = (q.code, q.state) else {
        return Redirect::to("/me?google=incomplete").into_response();
    };
    let Some(google) = server.google.as_ref() else {
        return Redirect::to("/me?google=unconfigured").into_response();
    };

    // Consumed before the exchange, so a replayed callback cannot attach a
    // second grant, and so the grant lands on the account that started the
    // flow rather than on whoever is holding a cookie now.
    let Ok(Some(account_id)) = server.db.finish_google_flow(&state).await else {
        tracing::warn!("google callback with an unknown or expired state");
        return Redirect::to("/me?google=expired").into_response();
    };

    let grant = match google.exchange(&code).await {
        Ok(g) => g,
        Err(e) => {
            tracing::warn!(error = %e, "google token exchange failed");
            return Redirect::to("/me?google=exchange").into_response();
        }
    };

    // The one failure that looks like success. Google omits the refresh token
    // when consent was not forced, and a connection stored without one works
    // for an hour and then cannot be repaired by reconnecting -- the repair
    // would hit the same path and store nothing again. `prompt=consent` on
    // the authorize URL is what prevents it; this is the check that the
    // prevention held.
    let Some(refresh_token) = grant.refresh_token.as_deref().filter(|t| !t.is_empty()) else {
        tracing::error!("google returned a grant with no refresh token");
        return Redirect::to("/me?google=norefresh").into_response();
    };

    let who = match google.whoami(&grant.access_token).await {
        Ok(w) => w,
        Err(e) => {
            tracing::warn!(error = %e, "could not read the google account");
            return Redirect::to("/me?google=whoami").into_response();
        }
    };

    let connection_id = match server
        .db
        .put_google_connection(
            account_id,
            &who.sub,
            who.email.as_deref().unwrap_or_default(),
            refresh_token,
        )
        .await
    {
        Ok(id) => id,
        Err(e) => {
            tracing::error!(error = %e, "could not record the google connection");
            return Redirect::to("/me?google=db").into_response();
        }
    };

    // The calendars, now, while we hold a fresh access token.
    //
    // /me refreshes this on every load, so this is not the only chance --
    // but it is the one that matters. Without it the Syncs pickers are
    // built from a `resource` table that has nothing of this account in it
    // yet, so the first page after connecting offers calendars it cannot
    // see and the person has to reload to find them.
    //
    // Not fatal. A connection that exists with its calendars a page-load
    // behind is a smaller problem than a connect that reports failure after
    // the grant was already stored.
    match crate::google_api::calendars(&grant.access_token).await {
        Ok(listed) => {
            if let Err(e) = server
                .db
                .mirror_google_calendars(
                    account_id,
                    connection_id,
                    &listed
                        .into_iter()
                        .map(|c| (c.id, c.summary))
                        .collect::<Vec<_>>(),
                )
                .await
            {
                tracing::warn!(error = %e, "could not record the google calendars yet");
            }
        }
        Err(e) => tracing::warn!(error = %e, "could not list the google calendars yet"),
    }

    tracing::info!(account = account_id, "google connected");
    Redirect::to("/me?google=connected").into_response()
}

#[derive(Deserialize)]
pub struct NotionCallback {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
}

pub async fn notion_callback(
    Extension(server): Extension<ServerState>,
    Query(q): Query<NotionCallback>,
) -> Response {
    if let Some(e) = q.error {
        // `access_denied` is someone clicking Cancel, which is a choice
        // rather than a fault.
        tracing::info!(error = %e, "notion connect was not completed");
        return Redirect::to("/me?notion=cancelled").into_response();
    }
    let (Some(code), Some(state)) = (q.code, q.state) else {
        return Redirect::to("/me?notion=incomplete").into_response();
    };

    // Consumed before the exchange, so a replayed callback cannot attach a
    // second grant. This is also what ties the grant to the account that
    // started the flow rather than to whoever happens to be holding a cookie.
    let Ok(Some((account_id, intent, target))) = server.db.finish_notion_flow(&state).await else {
        tracing::warn!("notion callback with an unknown or expired state");
        return Redirect::to("/me?notion=expired").into_response();
    };

    let grant = match server.notion.exchange(&code).await {
        Ok(g) => g,
        Err(e) => {
            tracing::warn!(error = %e, "notion token exchange failed");
            return Redirect::to("/me?notion=exchange").into_response();
        }
    };

    // Logged before anything depends on it. The template-duplication flow
    // hands back an id whose kind -- page or database -- decides how the
    // calendar is wired up, and reading it once beats guessing.
    tracing::info!(
        workspace = %grant.workspace_id,
        duplicated_template_id = ?grant.duplicated_template_id,
        "notion grant"
    );

    let connection_id = match server
        .db
        .put_notion_connection(
            account_id,
            &grant.access_token,
            &grant.workspace_id,
            grant.workspace_name.as_deref().unwrap_or_default(),
            grant.bot_id.as_deref().unwrap_or_default(),
        )
        .await
    {
        Ok(id) => id,
        Err(e) => {
            tracing::error!(error = %e, "could not record the notion connection");
            return Redirect::to("/me?notion=db").into_response();
        }
    };
    // The calendar, right here, while the person is still looking at the
    // screen that started it. The picker is gone: Notion has already created
    // the database, so there is nothing left to choose and no minute-long
    // window where this has reported success and no database exists.
    if !creates_a_calendar(&intent) {
        return Redirect::to("/me?notion=reconnected").into_response();
    }

    match link_duplicated(&server, account_id, connection_id, &grant, target).await {
        Ok(true) => Redirect::to("/me?notion=connected").into_response(),
        // They pressed "select existing pages" rather than duplicating, so
        // no database came back. Nothing is broken; there is simply nothing
        // to link, and /me says so.
        Ok(false) => Redirect::to("/me?notion=no-template").into_response(),
        Err(e) => {
            tracing::error!(error = %e, "could not create the calendar for the duplicated database");
            Redirect::to("/me?notion=calendar").into_response()
        }
    }
}

/// Whether this round trip should end in a new calendar.
///
/// A reconnect has already done its job by the time this is asked:
/// `put_notion_connection` replaced the token and cleared
/// `token_invalid_since`. Creating a calendar as well would mean that fixing
/// a connection grows the list -- Notion duplicates the template on every
/// consent and hands back a fresh database id, so there is nothing about the
/// grant itself that says "this one is a repair".
///
/// A function rather than an `if`, because the `if` version could be deleted
/// without turning a single test red. That has now happened three times in
/// this repo, always the same way: the tests covered what was stored and not
/// what was decided.
fn creates_a_calendar(intent: &str) -> bool {
    intent != "reconnect"
}

#[cfg(test)]
mod intent_tests {
    use super::creates_a_calendar;

    #[test]
    fn a_reconnect_does_not_create_a_calendar() {
        assert!(!creates_a_calendar("reconnect"));
    }

    #[test]
    fn adding_does() {
        assert!(creates_a_calendar("add"));
    }

    #[test]
    fn anything_unrecognised_adds() {
        // The column is defaulted and old rows read as "add"; an unknown
        // value should behave like the common case rather than silently
        // doing nothing.
        assert!(creates_a_calendar(""));
        assert!(creates_a_calendar("something-else"));
    }
}

/// Turns the duplicated database into a calendar and a link.
///
/// `Ok(false)` means Notion duplicated nothing, which is a choice the user
/// made on the consent screen rather than a failure.
async fn link_duplicated(
    server: &ServerState,
    account_id: i64,
    connection_id: i64,
    grant: &crate::notion_oauth::Grant,
    // The calendar chosen before the round trip began, if there was one.
    // `None` means make a new collection on our own server.
    target: Option<(crate::db::Kind, String)>,
) -> Result<bool, String> {
    let Some(database_id) = grant.duplicated_template_id.as_deref() else {
        return Ok(false);
    };

    let account = server
        .db
        .account(account_id)
        .await
        .map_err(|e| e.to_string())?
        .ok_or("account vanished")?;
    // Over the cap: refuse a new source rather than let it fill further. The
    // only limit the portal can apply -- events are written by notion-bridge,
    // so capping those belongs there.
    if !crate::billing::access_for(server, &account)
        .await?
        .has_room()
    {
        return Err("over the free plan's event limit".into());
    }

    let Some(username) = account.caldav_username else {
        // Only reachable by connecting Notion before ever opening /me, which
        // provisions.
        return Err("no CalDAV credential yet".into());
    };
    // MKCALENDAR authenticates as the user, so the portal needs the password
    // it no longer stores. caldav-rs is the only copy.
    let password = server
        .caldav
        .password(&username)
        .await
        .map_err(|e| format!("could not read the credential: {e}"))?;

    let db = match crate::notion_api::duplicated_database(&grant.access_token, database_id).await {
        Ok(db) => db,
        // Vanishingly unlikely on a token issued seconds ago, but this is
        // the portal's only call to Notion, so it is the portal's only
        // chance to record a refusal.
        Err(crate::notion_api::Error::Unauthorized) => {
            let _ = server.db.mark_notion_invalid(connection_id).await;
            return Err("Notion refused the connection".into());
        }
        Err(e) => return Err(e.to_string()),
    };

    // A Google destination already exists; nothing is created here and the
    // CalDAV credential this function read is not used. The claim still goes
    // through the same conflict target, so a replayed callback finds the
    // pair rather than making a second one.
    let google_calendar = match &target {
        Some((crate::db::Kind::GoogleCalendar, id)) => Some(id.as_str()),
        _ => None,
    };
    if let Some(calendar_id) = google_calendar {
        // The grant that can actually see *this* calendar, not the first
        // live one. With two Google accounts connected, picking the first
        // mints a token for the wrong account and then fails on a calendar
        // id it cannot see -- which surfaces as a revoked grant and sends
        // somebody to repair a connection that was never broken.
        let Some((google_connection_id, refresh_token)) = server
            .db
            .google_grant_for(account_id, calendar_id)
            .await
            .map_err(|e| e.to_string())?
        else {
            // Either the grant was revoked between picking and coming back,
            // or this calendar was never taken into the portal. Saying so
            // beats a link that exists and cannot sync.
            return Err("that Google calendar is not one this account can write to".into());
        };
        let taken: Vec<String> = server
            .db
            .pairs(account_id)
            .await
            .map_err(|e| e.to_string())?
            .into_iter()
            .map(|p| p.source.display_name)
            .collect();
        let title = unique_display_name(&db.title, &taken);
        // The calendar's own name, resolved once, here.
        //
        // It is stored rather than fetched on every page view, which is the
        // point of `resource.display_name`: /me used to call Google live to
        // turn this id into a name and sat on a spinner until it answered.
        // Falling back to the id leaves a row that is ugly rather than
        // blank, and the picker's refresh corrects it on the next visit.
        let name = google_calendar_name(server, &refresh_token, calendar_id)
            .await
            .unwrap_or_else(|| calendar_id.to_string());
        server
            .db
            .claim_pair(
                account_id,
                connection_id,
                database_id,
                &title,
                crate::db::NewTarget::Google {
                    connection_id: google_connection_id,
                    calendar_id: calendar_id.to_string(),
                    name,
                },
            )
            .await
            .map_err(|e| e.to_string())?;
        return Ok(true);
    }

    // A collection that already exists, being given a database. Nothing is
    // created: the calendar is on somebody's phone by now, and MKCALENDAR on
    // a collection that is already there is at best a no-op and at worst
    // depends on how the server reads it.
    //
    // Scoped by reading it back as this account's resource. The global
    // unique index on a collection path would refuse a hijack anyway, but it
    // would refuse it as a constraint violation -- "that is not your
    // calendar" is the answer worth giving.
    if let Some((crate::db::Kind::CaldavCalendar, collection)) = &target {
        let existing = server
            .db
            .resources(account_id, crate::db::Kind::CaldavCalendar)
            .await
            .map_err(|e| e.to_string())?
            .into_iter()
            .find(|r| &r.external_id == collection)
            .ok_or("that calendar is not one of yours")?;
        server
            .db
            .claim_pair(
                account_id,
                connection_id,
                database_id,
                &db.title,
                crate::db::NewTarget::Caldav {
                    collection: existing.external_id,
                    // Its own name is kept. Renaming somebody's calendar out
                    // from under the devices subscribed to it, because they
                    // attached a database that happened to be called
                    // something else, is not part of what they asked for.
                    name: existing.display_name,
                },
            )
            .await
            .map_err(|e| e.to_string())?;
        return Ok(true);
    }

    let collection = format!("/calendars/{username}/{}/", collection_slug(database_id));

    // Every duplication of one template inherits that template's title, so
    // connecting twice produced two calendars both called "notion-bridge
    // calendar". In the portal each row at least carries its own URL; on a
    // phone there is nothing underneath the name at all, and the list shows
    // the same word twice.
    //
    // Disambiguated here rather than in the view, because this string is
    // also the CalDAV display name -- fixing it at the point of display
    // would leave the collision in every calendar client.
    let taken: Vec<String> = server
        .db
        .pairs(account_id)
        .await
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(|p| p.source.display_name)
        .collect();
    let title = unique_display_name(&db.title, &taken);

    // Claim first, create second -- the database decides a race, and the
    // unique index on (source, target kind) makes a replayed callback find
    // the pair already there instead of making a second calendar.
    let Some(pair_id) = server
        .db
        .claim_pair(
            account_id,
            connection_id,
            database_id,
            &title,
            crate::db::NewTarget::Caldav {
                collection: collection.clone(),
                name: title.clone(),
            },
        )
        .await
        .map_err(|e| e.to_string())?
    else {
        return Ok(true);
    };

    let client = crate::caldav_client::CaldavClient::new(&server.caldav_public_url);
    let outcome = client
        .make_calendar(&username, &password, &collection, &title)
        .await;

    match decide(outcome) {
        Decision::Keep => Ok(true),
        Decision::Release(message) => {
            // Released, or the row survives pointing at a collection that
            // does not exist and the unique index refuses every retry.
            let _ = server.db.rollback_claim(account_id, pair_id).await;
            Err(message)
        }
    }
}

/// One Google calendar's display name, for the row that is about to be made.
///
/// `None` for every failure, deliberately: a name is a label, and refusing to
/// create a link because Google was slow to say what a calendar is called
/// would trade the thing the user asked for against a cosmetic one. The
/// caller falls back to the id.
async fn google_calendar_name(
    server: &crate::state::ServerState,
    refresh_token: &str,
    calendar_id: &str,
) -> Option<String> {
    let google = server.google.as_ref()?;
    let token =
        crate::google_api::access_token(refresh_token, &google.client_id, google.refresh_secret())
            .await
            .ok()?;
    crate::google_api::calendars(&token)
        .await
        .ok()?
        .into_iter()
        .find(|c| c.id == calendar_id)
        .map(|c| c.summary)
}

/// What to do with a claimed link once MKCALENDAR has answered.
#[derive(Debug, PartialEq, Eq)]
pub enum Decision {
    /// The collection exists and belongs to this link.
    Keep,
    /// It does not, so the claim has to go back.
    Release(String),
}

/// Split out from `link_duplicated` so it can be tested.
///
/// This exact branch was inline once before, and deleting the release call
/// left every test green -- the tests exercised claim/release at the database
/// level and never the caller. It is the difference between "try again" and
/// "this database can never be linked", so it is worth a seam.
pub fn decide(outcome: Result<(), crate::caldav_client::Error>) -> Decision {
    match outcome {
        Ok(()) => Decision::Keep,
        // Already there from an earlier attempt that failed after
        // MKCALENDAR. It is the collection this link wants; releasing would
        // strand it with no link naming it, and the next attempt would make
        // a second one.
        Err(crate::caldav_client::Error::AlreadyExists) => Decision::Keep,
        Err(e) => Decision::Release(format!("could not create calendar: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::caldav_client::Error;

    #[test]
    fn a_created_calendar_keeps_its_claim() {
        assert_eq!(decide(Ok(())), Decision::Keep);
    }

    #[test]
    fn an_existing_calendar_keeps_its_claim() {
        assert_eq!(decide(Err(Error::AlreadyExists)), Decision::Keep);
    }

    #[test]
    fn every_other_failure_releases_the_claim() {
        for e in [Error::Unauthorized, Error::Other("refused".into())] {
            assert!(matches!(decide(Err(e)), Decision::Release(_)));
        }
    }
}

/// Paddle webhook.
///
/// Three gates before anything is written, in this order:
///   1. signature over the **raw** body (re-serialising breaks it);
///   2. our price id — a shared Paddle account means the other app's events
///      arrive here too, carrying a customer id that may also be ours;
///   3. a customer id we have on file.
///
/// Always 200 on a verified event, including ones with no handler. Paddle
/// retries non-2xx, so a status used to mean "I did not act" turns an ignored
/// event into a retry loop.
pub async fn paddle_webhook(
    Extension(state): Extension<ServerState>,
    headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let Some(paddle) = state.paddle.as_ref() else {
        return axum::http::StatusCode::NOT_FOUND.into_response();
    };
    let sig = headers
        .get("paddle-signature")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    if !crate::paddle::verify_signature(&paddle.webhook_secret, sig, &body) {
        tracing::warn!("paddle webhook: bad signature");
        return axum::http::StatusCode::UNAUTHORIZED.into_response();
    }

    let Ok(json) = serde_json::from_slice::<serde_json::Value>(&body) else {
        return axum::http::StatusCode::BAD_REQUEST.into_response();
    };
    let event = json
        .get("event_type")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    let data = json.get("data").cloned().unwrap_or_default();

    if !crate::paddle::is_ours(&data, &paddle.price_id) {
        tracing::debug!(event, "paddle webhook: another product, ignored");
        return axum::http::StatusCode::OK.into_response();
    }

    let customer = data
        .get("customer_id")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    let status = data
        .get("status")
        .and_then(|v| v.as_str())
        .unwrap_or("active")
        .to_string();

    // Link before applying. `apply` matches on billing_customer_id, and
    // nothing else ever writes that column -- so without this the very first
    // event matches zero rows and no account can ever become subscribed.
    // `custom_data` is set by `checkout` and Paddle carries it from the
    // transaction onto the subscription it creates.
    if let Some((account_id, subscription_id)) = link_target(&event, &data) {
        if customer.is_empty() {
            tracing::warn!(
                event,
                "paddle webhook: linkable event carries no customer_id"
            );
        } else if let Err(e) = state
            .db
            .link_billing(account_id, &customer, subscription_id.as_deref())
            .await
        {
            tracing::error!(error = %e, event, account_id, "paddle webhook: link failed");
        } else {
            tracing::info!(event, account_id, "paddle webhook: billing ids linked");
        }
    }

    match event.as_str() {
        "subscription.created" | "subscription.updated" | "subscription.activated" => {
            apply(&state, &customer, &status, &event).await
        }
        // Paddle's own status on these is already terminal; taking it rather
        // than hardcoding keeps `past_due` and `canceled` distinct.
        "subscription.canceled" | "subscription.paused" | "subscription.past_due" => {
            apply(&state, &customer, &status, &event).await
        }
        // Linked above, no status of its own to write.
        "transaction.completed" => {}
        other => tracing::info!(event = other, "paddle webhook: no handler"),
    }
    axum::http::StatusCode::OK.into_response()
}

/// `(account_id, subscription_id)` for events that can establish the link.
///
/// Only the events a checkout produces: a renewal's `subscription.updated`
/// carries no `custom_data`, and `subscription.canceled` must not re-link.
/// The subscription id lives in a different field on each shape -- `data.id`
/// on a subscription event, `data.subscription_id` on a transaction.
fn link_target(event: &str, data: &serde_json::Value) -> Option<(i64, Option<String>)> {
    let field = match event {
        "subscription.created" | "subscription.activated" => "id",
        "transaction.completed" => "subscription_id",
        _ => return None,
    };
    let account_id = data.pointer("/custom_data/account_id").and_then(|v| {
        v.as_str()
            .and_then(|s| s.parse().ok())
            .or_else(|| v.as_i64())
    })?;
    let subscription_id = data.get(field).and_then(|v| v.as_str()).map(str::to_string);
    Some((account_id, subscription_id))
}

#[cfg(test)]
mod link_target_tests {
    use super::link_target;
    use serde_json::json;

    #[test]
    fn a_checkout_subscription_links_by_account_id() {
        let data = json!({"id": "sub_1", "custom_data": {"account_id": "42"}});
        assert_eq!(
            link_target("subscription.created", &data),
            Some((42, Some("sub_1".into())))
        );
        assert_eq!(
            link_target("subscription.activated", &data),
            Some((42, Some("sub_1".into())))
        );
    }

    #[test]
    fn a_transaction_takes_the_subscription_id_from_its_own_field() {
        // `data.id` here is the transaction, not the subscription -- reading
        // it would write a txn_ id into billing_subscription_id.
        let data = json!({
            "id": "txn_1",
            "subscription_id": "sub_1",
            "custom_data": {"account_id": "42"}
        });
        assert_eq!(
            link_target("transaction.completed", &data),
            Some((42, Some("sub_1".into())))
        );
    }

    #[test]
    fn a_renewal_or_cancellation_never_relinks() {
        // These arrive without custom_data in practice; the event filter is
        // the real guard, so assert it holds even when custom_data is present.
        let data = json!({"id": "sub_1", "custom_data": {"account_id": "42"}});
        for e in [
            "subscription.updated",
            "subscription.canceled",
            "subscription.paused",
            "subscription.past_due",
            "transaction.paid",
        ] {
            assert_eq!(link_target(e, &data), None, "{e}");
        }
    }

    #[test]
    fn no_usable_account_id_means_no_link() {
        for data in [
            json!({"id": "sub_1"}),
            json!({"id": "sub_1", "custom_data": {}}),
            json!({"id": "sub_1", "custom_data": {"account_id": "not-a-number"}}),
            json!({"id": "sub_1", "custom_data": {"account_id": null}}),
        ] {
            assert_eq!(link_target("subscription.created", &data), None, "{data}");
        }
    }

    #[test]
    fn a_numeric_account_id_is_accepted_too() {
        // We send a string, but nothing stops Paddle echoing it as a number.
        let data = json!({"id": "sub_1", "custom_data": {"account_id": 42}});
        assert_eq!(
            link_target("subscription.created", &data),
            Some((42, Some("sub_1".into())))
        );
    }

    #[test]
    fn a_missing_subscription_id_still_links_the_customer() {
        // link_billing COALESCEs, so None leaves any existing id alone.
        let data = json!({"custom_data": {"account_id": "42"}});
        assert_eq!(link_target("subscription.created", &data), Some((42, None)));
    }
}

async fn apply(state: &ServerState, customer: &str, status: &str, event: &str) {
    if customer.is_empty() {
        tracing::warn!(event, "paddle webhook: event carries no customer_id");
        return;
    }
    match state.db.set_subscription(customer, status).await {
        // Zero rows is the normal case for a customer belonging to the other
        // app on a shared Paddle account.
        Ok(0) => tracing::debug!(event, "paddle webhook: customer not ours"),
        Ok(n) => tracing::info!(event, status, rows = n, "paddle webhook applied"),
        Err(e) => tracing::error!(error = %e, event, "paddle webhook: write failed"),
    }
}

/// The collection name for a Notion database: the whole id, not a prefix.
///
/// This took the first twelve alphanumeric characters, which on a UUID is
/// `XXXXXXXX-XXXX` -- and ids minted in one Notion workspace share far more
/// than that. Three databases duplicated from one template came back as
/// `4296a94a-90a6-8180...`, `4296a94a-90a6-81d3...` and a third alike, and
/// all of them collapsed to `notion-4296a94a90a6`. A collection path is
/// unique, so the second and third inserts collided; the claim swallowed the
/// violation and the callback reported success. One calendar, three
/// confirmations.
///
/// Nobody types this. It is copied out of `/me` into a calendar client, and
/// the extra twenty characters cost nothing there.
fn collection_slug(database_id: &str) -> String {
    format!(
        "notion-{}",
        database_id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .collect::<String>()
            .to_lowercase()
    )
}

#[cfg(test)]
mod collection_slug_tests {
    use super::collection_slug;

    #[test]
    fn ids_that_share_a_long_prefix_still_differ() {
        // The three from the incident, verbatim. A twelve-character slug
        // makes these one name.
        let ids = [
            "4296a94a-90a6-8180-a7c7-e368c29e6110",
            "4296a94a-90a6-81d3-9a54-f39492bfbf94",
            "4256a94a-90a6-8152-b901-c8dcee8b356f",
        ];
        let slugs: std::collections::HashSet<String> =
            ids.iter().map(|id| collection_slug(id)).collect();
        assert_eq!(slugs.len(), 3, "two Notion databases share one collection");
    }

    #[test]
    fn it_is_the_whole_id_with_the_dashes_out() {
        assert_eq!(
            collection_slug("4296a94a-90a6-8180-a7c7-e368c29e6110"),
            "notion-4296a94a90a68180a7c7e368c29e6110"
        );
    }

    #[test]
    fn nothing_that_could_change_the_path_survives() {
        // A slug becomes a path segment. A slash or a percent in it would
        // name a resource somewhere else entirely -- caldav-rs refuses
        // exactly those in a username for the same reason.
        // "2f" survives because 2 and f are alphanumeric -- the escape is
        // flattened, not decoded, which is the behaviour wanted: nothing is
        // left that a path parser could act on.
        let slug = collection_slug("../%2f db/id");
        assert_eq!(slug, "notion-2fdbid");
        assert!(!slug.contains('/') && !slug.contains('%') && !slug.contains('.'));
    }

    #[test]
    fn case_does_not_make_two_names() {
        assert_eq!(collection_slug("ABCD-1234"), collection_slug("abcd-1234"));
    }
}

/// `wanted`, or the first "`wanted` N" that is not already in use.
///
/// Takes the names rather than a database handle, so the rule is testable
/// without Postgres -- the same reason `billing::access` takes values.
///
/// Smallest free N from 2, so removing "X 2" and connecting again reuses it
/// instead of counting on to "X 4". A list of calendars that skips numbers
/// reads as though something was lost.
///
/// Not unique-constrained, and deliberately not: two callbacks racing can
/// still land on the same name, which costs a confusing label. Enforcing it
/// in the schema would cost a refused connection, which is worse, and the
/// constraints that do exist -- on (account, database) and on the collection
/// URI -- already stop the two outcomes that matter.
fn unique_display_name(wanted: &str, taken: &[String]) -> String {
    let wanted = wanted.trim();
    if !taken.iter().any(|t| t == wanted) {
        return wanted.to_string();
    }
    (2..)
        .map(|n| format!("{wanted} {n}"))
        .find(|candidate| !taken.contains(candidate))
        .expect("the range is unbounded")
}

#[cfg(test)]
mod display_name_tests {
    use super::unique_display_name;

    fn v(names: &[&str]) -> Vec<String> {
        names.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn an_unused_name_is_left_alone() {
        assert_eq!(unique_display_name("Work", &v(&[])), "Work");
        assert_eq!(unique_display_name("Work", &v(&["Home"])), "Work");
    }

    #[test]
    fn the_second_copy_is_numbered() {
        // The case that prompted this: the same template duplicated twice.
        assert_eq!(
            unique_display_name("notion-bridge calendar", &v(&["notion-bridge calendar"])),
            "notion-bridge calendar 2"
        );
    }

    #[test]
    fn it_counts_past_the_copies_that_exist() {
        assert_eq!(
            unique_display_name("Work", &v(&["Work", "Work 2", "Work 3"])),
            "Work 4"
        );
    }

    #[test]
    fn a_gap_is_filled_rather_than_skipped() {
        // "Work 2" was disconnected. Jumping to "Work 4" would leave a list
        // that reads as though a calendar went missing.
        assert_eq!(
            unique_display_name("Work", &v(&["Work", "Work 3"])),
            "Work 2"
        );
    }

    #[test]
    fn a_name_that_already_looks_numbered_is_not_special() {
        // "Work 2" is just a title. Connecting it twice gives "Work 2 2",
        // which is ugly and honest; parsing the trailing digits would rename
        // somebody's calendar to "Work 3" and claim it was the second copy.
        assert_eq!(unique_display_name("Work 2", &v(&["Work 2"])), "Work 2 2");
    }

    #[test]
    fn surrounding_space_does_not_make_a_name_distinct() {
        // Notion titles arrive with whatever the user typed. "  Work  " and
        // "Work" are the same name to anyone reading the list.
        assert_eq!(unique_display_name("  Work  ", &v(&["Work"])), "Work 2");
    }
}

/// The Apple configuration profile for this account.
///
/// Authenticated by the session cookie and nothing else. `notion-ical-sync`
/// served the equivalent against a `mobileconfig_token` in the query string
/// -- a long-lived bearer secret that hands out the CalDAV password, living
/// in an address bar, in history and in any log that records a path. The
/// portal already knows who is asking.
///
/// The password is read back from caldav-rs rather than kept here, same as
/// `/me` does: one copy, and it cannot drift.
pub async fn mobileconfig(Extension(state): Extension<ServerState>, jar: CookieJar) -> Response {
    let Some(account_id) = account_of(&state, &jar).await else {
        return Redirect::to("/signin").into_response();
    };
    let Ok(Some(account)) = state.db.account(account_id).await else {
        return axum::http::StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let Some(username) = account.caldav_username else {
        // Signed in but never opened /me, so nothing has been provisioned.
        return Redirect::to("/me").into_response();
    };
    let Ok(password) = state.caldav.password(&username).await else {
        return axum::http::StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let Some(body) = crate::mobileconfig::build(&state.caldav_public_url, &username, &password)
    else {
        tracing::error!(
            url = %state.caldav_public_url,
            "CALDAV_PUBLIC_URL is not a URL a profile can name"
        );
        return axum::http::StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };

    (
        [
            // The type is what makes iOS offer to install it rather than
            // show it as text.
            (
                axum::http::header::CONTENT_TYPE,
                "application/x-apple-aspen-config",
            ),
            (
                axum::http::header::CONTENT_DISPOSITION,
                "attachment; filename=\"notioncal.mobileconfig\"",
            ),
            // It carries a password. No cache, anywhere.
            (
                axum::http::header::CACHE_CONTROL,
                "no-store, no-cache, must-revalidate, private",
            ),
        ],
        body,
    )
        .into_response()
}

/// Start a checkout for the signed-in account.
///
/// `custom_data.account_id` is how the webhook finds us again. Matching on
/// email instead breaks the moment somebody pays from a second address.
pub async fn checkout(Extension(state): Extension<ServerState>, jar: CookieJar) -> Response {
    let Some(paddle) = state.paddle.as_ref() else {
        return axum::http::StatusCode::NOT_FOUND.into_response();
    };
    let Some(account_id) = account_of(&state, &jar).await else {
        return Redirect::to("/signin").into_response();
    };
    let res = reqwest::Client::new()
        .post(format!("{}/transactions", paddle.api_base))
        .bearer_auth(&paddle.api_key)
        .json(&serde_json::json!({
            "items": [{ "price_id": paddle.price_id, "quantity": 1 }],
            "custom_data": { "account_id": account_id.to_string() },
            "checkout": { "url": format!("{}/me", state.base_url) },
        }))
        .send()
        .await;
    match res {
        Ok(r) if r.status().is_success() => match r.json::<serde_json::Value>().await {
            Ok(v) => {
                let url = v
                    .pointer("/data/checkout/url")
                    .and_then(|u| u.as_str())
                    .unwrap_or("/me")
                    .to_string();
                Redirect::to(&url).into_response()
            }
            Err(e) => {
                tracing::error!(error = %e, "paddle checkout: bad response");
                Redirect::to("/me?billing=failed").into_response()
            }
        },
        Ok(r) => {
            tracing::error!(status = r.status().as_u16(), "paddle checkout refused");
            Redirect::to("/me?billing=failed").into_response()
        }
        Err(e) => {
            tracing::error!(error = %e, "paddle checkout unreachable");
            Redirect::to("/me?billing=failed").into_response()
        }
    }
}
