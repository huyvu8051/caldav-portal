//! The credentials page: what a person came here to get.

use crate::ui::{Column, CopyRow, PendingButton, ServerLink};
use leptos::prelude::*;
use leptos_meta::Title;
use leptos_router::components::A;
use leptos_router::hooks::use_query_map;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CalendarLink {
    pub id: i64,
    /// The Notion database's title, which is the row's heading.
    pub name: String,
    /// The collection path, for a CalDAV link. Joined with the server origin
    /// for display, because a client that cannot discover needs the whole
    /// URL. Empty for a Google link, which has no URL to hand anyone.
    pub uri: String,
    /// `true` when this writes into a Google calendar.
    ///
    /// A flag rather than an enum because this struct crosses the server
    /// function boundary and the view only branches on it; the database
    /// already refuses a destination that is neither.
    pub is_google: bool,
    /// The destination calendar's name, as the portal has it cached.
    ///
    /// Read from `resource.display_name`, not from the provider. This used to
    /// be the calendar id, and the view turned it into a name using the list
    /// the Google picker had loaded -- so a link row could not be drawn until
    /// Google answered, and the page hung on a spinner when it did not. The
    /// id itself was never showable: for a secondary calendar it reads
    /// `c_8e1f...@group.calendar.google.com`, and for the primary one it is
    /// the account's own email, which rendered as
    /// "Google · you@gmail.com · you@gmail.com" and looked like a bug.
    pub target_name: String,
    /// Where this calendar lives in Notion.
    pub notion_url: String,
    /// The Notion database id as stored, not as a URL.
    pub notion_database_id: String,
    /// Which Notion grant this syncs through.
    pub notion_connection_id: i64,
    /// The workspace that grant was given in.
    pub notion_workspace_name: String,
}

/// One Google calendar, as the picker needs it.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct GoogleCalendar {
    /// The id, so a link row can find its own calendar's name. The page
    /// already loads this list for the picker, so naming a link costs
    /// nothing extra -- and a name read now cannot go stale the way a name
    /// copied into the link at pick time would.
    pub id: String,
    pub summary: String,
    pub primary: bool,
    /// Where picking this one goes, built on the server.
    ///
    /// The id is not sent separately and the client does not encode it. A
    /// calendar id is an email address -- `@` and `.` at least -- and the
    /// percent-encoder that handles it lives in `notion_oauth`, which is
    /// server-only. Copying it here to use on both sides is exactly the
    /// second copy that file warns drifts from the first.
    pub connect_href: String,
}

/// A connected Google account, as the page needs it.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct GoogleAccount {
    /// Which account. Somebody with two Gmail addresses cannot decide
    /// anything without it.
    pub email: String,
    /// Google refused the grant, so anything syncing to it has stopped.
    pub broken: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Credentials {
    pub email: String,
    pub server: String,
    pub username: String,
    pub password: String,
    /// `true` when Notion has refused a connection, so the calendars under
    /// it have stopped syncing.
    ///
    /// All that survives of the workspace list: a name nobody can act on was
    /// three queries a page load, and this is the one fact that is worth
    /// interrupting someone for. A calendar that quietly stops updating is
    /// the failure this whole product is arranged against; saying nothing
    /// here is how it would win.
    pub notion_broken: bool,
    /// The connected Google account, if any.
    ///
    /// `None` rather than an empty string because never-connected and
    /// connected-then-revoked need different words on the page, and a flat
    /// pair of fields made that distinction a convention instead of a type.
    pub google: Option<GoogleAccount>,
    pub links: Vec<CalendarLink>,
    /// Where to open the web calendar with the server and username already
    /// filled, if one is deployed. Empty means no button.
    ///
    /// Built server-side: the password is deliberately not in it, so there is
    /// nothing here that must not be in a URL.
    pub webcaldav_url: String,
    /// One line about the plan. Always set -- see `plan_line`.
    pub plan: String,
    /// Over the cap: connecting another database is refused. Drives the
    /// emphasis on the row, not whether the row appears.
    pub plan_over: bool,
    /// Whether to offer the upgrade. False only for an account that already
    /// pays; a trial is still worth selling to, and that decision lives in
    /// `AccessLevel::can_subscribe` so this cannot drift from it.
    pub can_subscribe: bool,
}

/// Everything the server knows about the signed-in person, provisioning the
/// CalDAV credential if this is the first visit.
///
/// Provisioning here rather than in the callback is deliberate: a failure
/// there would strand someone mid-login with no page to explain it, whereas
/// here it is just this page failing to load, with a retry one tap away.
/// (It also used to cost an argon2 hash on the far side of a network call.
/// That is gone -- caldav-rs compares the password directly now -- but the
/// reason that mattered less than the stranding one anyway.)
#[server]
pub async fn my_credentials() -> Result<Option<Credentials>, ServerFnError> {
    let Some((server, account_id)) = session().await? else {
        return Ok(None);
    };

    let account = server
        .db
        .account(account_id)
        .await
        .map_err(|e| ServerFnError::new(format!("account lookup failed: {e}")))?
        .ok_or_else(|| ServerFnError::new("session points at no account"))?;

    // Provisioned already: ask caldav-rs for the password instead of reading
    // a local copy, because there is no local copy any more. The portal owns
    // the username, caldav-rs owns the secret, and this page reads it back
    // like any other consumer.
    let level = crate::billing::access_for(&server, &account)
        .await
        .map_err(ServerFnError::new)?;

    if let Some(u) = &account.caldav_username {
        let password = server
            .caldav
            .password(u)
            .await
            .map_err(|e| ServerFnError::new(format!("could not read the credential: {e}")))?;
        return Ok(Some(Credentials {
            email: account.email,
            server: server.caldav_public_url.clone(),
            webcaldav_url: webcaldav_link(
                server.webcaldav_url.as_deref(),
                &server.caldav_public_url,
                u,
            ),
            username: u.clone(),
            password,
            notion_broken: notion_broken(&server, account_id).await?,
            google: google_state(&server, account_id).await?,
            links: links(&server, account_id).await?,
            plan: plan_line(&level),
            plan_over: !level.has_room(),
            can_subscribe: level.can_subscribe(),
        }));
    }

    // Short, because it gets typed into a phone by hand. The account id is
    // not a secret; the password is what protects the account. It is no
    // longer behind argon2 -- caldav-rs compares it directly now -- so its
    // ~99 bits of entropy are doing the whole job on their own.
    let username = format!("u{account_id}");
    let password = crate::oidc::readable_password();

    // The database claims the *username* first. `claim_credential` only
    // writes where the column is still NULL, so if two tabs race, exactly one
    // proceeds to call caldav-rs; the loser re-reads and asks caldav-rs for
    // whatever the winner set. The claim no longer carries the password --
    // there is only one copy of that, and it lives on the other side.
    let claimed = server
        .db
        .claim_credential(account_id, &username)
        .await
        .map_err(|e| ServerFnError::new(format!("could not claim a credential: {e}")))?;

    if !claimed {
        let again = server
            .db
            .account(account_id)
            .await
            .map_err(|e| ServerFnError::new(e.to_string()))?
            .ok_or_else(|| ServerFnError::new("account vanished"))?;
        let u = again.caldav_username.unwrap_or_default();
        // The winner has already pushed its password to caldav-rs; read the
        // one that actually works rather than the one this task generated.
        let password = server
            .caldav
            .password(&u)
            .await
            .map_err(|e| ServerFnError::new(format!("could not read the credential: {e}")))?;
        return Ok(Some(Credentials {
            email: again.email,
            server: server.caldav_public_url.clone(),
            webcaldav_url: webcaldav_link(
                server.webcaldav_url.as_deref(),
                &server.caldav_public_url,
                &u,
            ),
            username: u,
            password,
            notion_broken: notion_broken(&server, account_id).await?,
            google: google_state(&server, account_id).await?,
            links: links(&server, account_id).await?,
            plan: plan_line(&level),
            plan_over: !level.has_room(),
            can_subscribe: level.can_subscribe(),
        }));
    }

    match server
        .caldav
        .create_principal(&username, &password, &account.email)
        .await
    {
        Ok(()) => {}
        // The principal exists but this portal had not recorded it: a
        // half-finished earlier attempt. Rotating to the password just
        // claimed makes the two sides agree again rather than leaving a
        // credential nobody knows.
        Err(crate::caldav_admin::Error::Conflict) => {
            server
                .caldav
                .set_password(&username, &password)
                .await
                .map_err(|e| ServerFnError::new(format!("could not reconcile: {e}")))?;
        }
        Err(e) => return Err(ServerFnError::new(format!("provisioning failed: {e}"))),
    }

    Ok(Some(Credentials {
        email: account.email,
        server: server.caldav_public_url.clone(),
        webcaldav_url: webcaldav_link(
            server.webcaldav_url.as_deref(),
            &server.caldav_public_url,
            &username,
        ),
        username,
        password,
        notion_broken: notion_broken(&server, account_id).await?,
        google: google_state(&server, account_id).await?,
        links: links(&server, account_id).await?,
        plan: plan_line(&level),
        plan_over: !level.has_room(),
        can_subscribe: level.can_subscribe(),
    }))
}

/// The hand-over link to the web calendar: server and username, no password.
///
/// Empty when no web calendar is configured, which is how the button stays
/// off rather than pointing nowhere.
///
/// The password is left out on purpose and that is the whole design. It is
/// the one secret in the set, and a secret in a URL is in the address bar,
/// in history, in every screenshot and in any log that records a path. The
/// person pastes it; the other two are what they would otherwise retype off
/// a second tab.
/// Takes the values, not the `ServerState`, so the rule is testable on its
/// own -- the same reason `billing::access` does. The first version of this
/// took `&ServerState`, which left its tests re-implementing the body and
/// passing against a copy of the code rather than the code.
///
/// Server-side only: `notion_oauth` is gated behind `ssr`, so borrowing its
/// encoder gates this too. Dropping the attribute still compiles under
/// `--features ssr` and breaks only the wasm build -- which is exactly how
/// it reached CI.
#[cfg(feature = "ssr")]
fn webcaldav_link(base: Option<&str>, caldav_public_url: &str, username: &str) -> String {
    use crate::notion_oauth::urlencode;
    match base {
        Some(base) => format!(
            "{base}/?server={}&username={}",
            urlencode(caldav_public_url),
            urlencode(username)
        ),
        None => String::new(),
    }
}

#[cfg(all(test, feature = "ssr"))]
mod webcaldav_link_tests {
    use super::webcaldav_link;

    #[test]
    fn no_web_calendar_means_no_link() {
        // Empty is what keeps the button off the page entirely, rather than
        // rendering one that goes nowhere.
        assert_eq!(webcaldav_link(None, "https://caldav.opendiy.vn", "u11"), "");
    }

    #[test]
    fn the_server_url_is_encoded() {
        // The reason this shares notion_oauth's encoder instead of carrying
        // its own: `:` and `/` have to go, and a laxer copy would produce a
        // link that looks right until a port or a path reaches it.
        assert_eq!(
            webcaldav_link(
                Some("https://webcaldav.opendiy.vn"),
                "https://caldav.opendiy.vn:8443/dav",
                "u11"
            ),
            "https://webcaldav.opendiy.vn/?server=https%3A%2F%2Fcaldav.opendiy.vn%3A8443%2Fdav&username=u11"
        );
    }

    #[test]
    fn a_username_with_an_ampersand_cannot_add_a_parameter() {
        // caldav-rs refuses `/` and `%` in a username but not `&`, so a name
        // could otherwise close the value and start a parameter of its own.
        let got = webcaldav_link(Some("https://w.example"), "https://c.example", "a&b=c");
        assert!(got.ends_with("&username=a%26b%3Dc"), "{got}");
    }

    #[test]
    fn the_password_is_not_in_it() {
        // The whole point of the design. Stated as a test so that adding it
        // "for convenience" later has to delete an assertion that says why.
        let got = webcaldav_link(Some("https://w.example"), "https://c.example", "u11");
        assert!(!got.contains("password") && !got.contains("pass="), "{got}");
    }
}

/// One line for the page. Never empty now.
///
/// It used to return "" for anything unlimited, which meant somebody on the
/// trial saw no plan row at all: no sign they were on a trial, no end date,
/// and then one day a cap and a button asking for money. Saying nothing is
/// only kind when there is nothing to say, and "this stops on the 1st of
/// June" is something to say.
#[cfg(feature = "ssr")]
fn plan_line(level: &crate::billing::AccessLevel) -> String {
    use crate::billing::AccessLevel;
    match level {
        AccessLevel::Subscribed => "Subscribed. Thank you.".to_string(),
        // The date, not "6 months left". A date can be checked against a
        // calendar; a duration has to be re-derived every time it is read,
        // and is wrong by a day as soon as it is rendered.
        AccessLevel::Trial { ends } => {
            format!("Free trial until {}.", ends.format("%-d %B %Y"))
        }
        // Over reads as "N events, limit M" rather than "N of M": the count
        // is deliberately not clamped, and "2 of 1" is the result.
        AccessLevel::Quota { used, limit } if used >= limit => {
            format!("Free plan: {used} events, over the limit of {limit}. Connecting another database is paused.")
        }
        AccessLevel::Quota { used, limit } => {
            format!("Free plan: {used} of {limit} events.")
        }
    }
}

/// The calendars this account has linked.
///
/// One query, and no provider call. Both ends are named out of `resource`.
#[cfg(feature = "ssr")]
async fn links(
    server: &crate::state::ServerState,
    account_id: i64,
) -> Result<Vec<CalendarLink>, ServerFnError> {
    let rows = server
        .db
        .pairs(account_id)
        .await
        .map_err(|e| ServerFnError::new(format!("could not list links: {e}")))?;
    Ok(rows
        .into_iter()
        .map(|p| CalendarLink {
            id: p.id,
            name: p.source.display_name,
            is_google: p.target.kind == crate::db::Kind::GoogleCalendar,
            uri: match p.target.kind {
                crate::db::Kind::CaldavCalendar => p.target.external_id.clone(),
                _ => String::new(),
            },
            target_name: p.target.display_name,
            // notion.so accepts the id with the dashes stripped, which is
            // the form Notion's own links use.
            notion_url: format!(
                "https://notion.so/{}",
                p.source.external_id.replace('-', "")
            ),
            notion_database_id: p.source.external_id,
            notion_connection_id: p.notion_connection_id,
            notion_workspace_name: p.notion_workspace_name,
        })
        .collect())
}

/// The connected Google account and whether its grant was refused.
#[cfg(feature = "ssr")]
async fn google_state(
    server: &crate::state::ServerState,
    account_id: i64,
) -> Result<Option<GoogleAccount>, ServerFnError> {
    Ok(server
        .db
        .google_connection(account_id)
        .await
        .map_err(|e| ServerFnError::new(format!("could not read the google connection: {e}")))?
        .map(|(email, broken)| GoogleAccount { email, broken }))
}

/// The Google calendars this account can sync into.
///
/// Empty for an account with no Google connection, and for one whose grant
/// has been refused -- in both cases the page offers connecting rather than
/// choosing, so there is nothing a list would add.
#[server]
pub async fn my_google_calendars() -> Result<Vec<GoogleCalendar>, ServerFnError> {
    let Some((server, account_id)) = session().await? else {
        return Ok(Vec::new());
    };
    let Some(google) = server.google.as_ref() else {
        return Ok(Vec::new());
    };
    let Some((_, refresh_token)) = server
        .db
        .google_grant(account_id)
        .await
        .map_err(|e| ServerFnError::new(format!("could not read the google grant: {e}")))?
    else {
        return Ok(Vec::new());
    };

    let token = match crate::google_api::access_token(
        &refresh_token,
        &google.client_id,
        google.refresh_secret(),
    )
    .await
    {
        Ok(t) => t,
        // A revoked grant is recorded where the page can show it, not only
        // logged: this is the portal's own chance to discover it, and
        // without this the bridge would be the only one to find out.
        Err(e) if e == "invalid_grant" => {
            let _ = server.db.mark_google_invalid(account_id).await;
            return Ok(Vec::new());
        }
        Err(e) => return Err(ServerFnError::new(format!("google token: {e}"))),
    };

    let listed = crate::google_api::calendars(&token)
        .await
        .map_err(|e| ServerFnError::new(format!("google calendars: {e}")))?;

    // Google's names are in hand, so the cached ones catch up here.
    //
    // This is the only place the portal learns that a calendar was renamed,
    // and it costs no request of its own -- the list was fetched for the
    // picker either way. Failing to write them back is not worth failing the
    // page for: the rows keep the name they had.
    let _ = server
        .db
        .refresh_resource_names(
            account_id,
            crate::db::Kind::GoogleCalendar,
            &listed
                .iter()
                .map(|c| (c.id.clone(), c.summary.clone()))
                .collect::<Vec<_>>(),
        )
        .await;

    Ok(listed
        .into_iter()
        .map(|c| GoogleCalendar {
            id: c.id.clone(),
            connect_href: format!(
                "/notion/connect?google_calendar={}",
                crate::notion_oauth::urlencode(&c.id),
            ),
            summary: c.summary,
            primary: c.primary,
        })
        .collect())
}

/// Whether any Notion connection has been refused.
#[cfg(feature = "ssr")]
async fn notion_broken(
    server: &crate::state::ServerState,
    account_id: i64,
) -> Result<bool, ServerFnError> {
    Ok(server
        .db
        .notion_connections(account_id)
        .await
        .map_err(|e| ServerFnError::new(format!("could not list connections: {e}")))?
        .iter()
        .any(|c| c.token_invalid_since.is_some()))
}

/// Issue a new password.
///
/// There is one write now, not two. The ordering this used to be careful
/// about -- caldav-rs first, portal second, so a failure could not leave the
/// portal showing a password that cannot log in -- stopped being a concern
/// when the portal stopped keeping a copy. A failed rotation leaves the old
/// password in place, which still works, and nothing anywhere disagrees
/// about what it is.
#[server]
pub async fn rotate_password() -> Result<Credentials, ServerFnError> {
    let Some((server, account_id)) = session().await? else {
        return Err(ServerFnError::new("not signed in"));
    };
    let account = server
        .db
        .account(account_id)
        .await
        .map_err(|e| ServerFnError::new(e.to_string()))?
        .ok_or_else(|| ServerFnError::new("session points at no account"))?;
    let username = account
        .caldav_username
        .clone()
        .ok_or_else(|| ServerFnError::new("no credential to rotate yet"))?;

    let password = crate::oidc::readable_password();
    server
        .caldav
        .set_password(&username, &password)
        .await
        .map_err(|e| ServerFnError::new(format!("rotation refused: {e}")))?;

    let level = crate::billing::access_for(&server, &account)
        .await
        .map_err(ServerFnError::new)?;

    Ok(Credentials {
        email: account.email,
        server: server.caldav_public_url.clone(),
        webcaldav_url: webcaldav_link(
            server.webcaldav_url.as_deref(),
            &server.caldav_public_url,
            &username,
        ),
        username,
        password,
        notion_broken: notion_broken(&server, account_id).await?,
        google: google_state(&server, account_id).await?,
        links: links(&server, account_id).await?,
        plan: plan_line(&level),
        plan_over: !level.has_room(),
        can_subscribe: level.can_subscribe(),
    })
}

/// Disconnect one linked database: the calendar goes, then the row.
///
/// That order is the whole of it. The row is the only record of which
/// collection belongs to this link, so dropping it first and failing on the
/// DELETE would leave a calendar nothing can name, let alone remove --
/// exactly the orphan this exists to prevent. Failing the other way round
/// costs a retry and nothing else: `delete_calendar` treats 404 as success,
/// so the second attempt gets past the step that already happened.
///
/// The Notion database is untouched. Unlinking means "stop syncing this",
/// not "delete my data", and a button that quietly did the second would be
/// unforgivable.
#[server]
pub async fn unlink(link_id: i64) -> Result<Credentials, ServerFnError> {
    let Some((server, account_id)) = session().await? else {
        return Err(ServerFnError::new("not signed in"));
    };
    let account = server
        .db
        .account(account_id)
        .await
        .map_err(|e| ServerFnError::new(e.to_string()))?
        .ok_or_else(|| ServerFnError::new("session points at no account"))?;

    // Scoped by account, so a guessed id belonging to somebody else finds
    // nothing rather than deleting their calendar. `release_pair` scopes
    // again; this read is what decides whether a collection has to be
    // removed first.
    let pair = server
        .db
        .pairs(account_id)
        .await
        .map_err(|e| ServerFnError::new(e.to_string()))?
        .into_iter()
        .find(|p| p.id == link_id)
        .ok_or_else(|| ServerFnError::new("no such link"))?;

    let username = account
        .caldav_username
        .clone()
        .ok_or_else(|| ServerFnError::new("no CalDAV credential"))?;
    let password = server
        .caldav
        .password(&username)
        .await
        .map_err(|e| ServerFnError::new(format!("could not read the credential: {e}")))?;

    // A Google link has no collection of ours to remove. Deleting the
    // Google calendar itself would be wrong twice over: the portal did not
    // create it, and it is where the person keeps their actual appointments.
    // Unlinking stops the sync and leaves their calendar as it stands.
    if pair.target.kind == crate::db::Kind::CaldavCalendar {
        crate::caldav_client::CaldavClient::new(&server.caldav_public_url)
            .delete_calendar(&username, &password, &pair.target.external_id)
            .await
            .map_err(|e| ServerFnError::new(format!("could not remove the calendar: {e}")))?;
    }

    server
        .db
        .release_pair(account_id, link_id)
        .await
        .map_err(|e| ServerFnError::new(e.to_string()))?;

    let level = crate::billing::access_for(&server, &account)
        .await
        .map_err(ServerFnError::new)?;
    Ok(Credentials {
        email: account.email,
        server: server.caldav_public_url.clone(),
        webcaldav_url: webcaldav_link(
            server.webcaldav_url.as_deref(),
            &server.caldav_public_url,
            &username,
        ),
        username,
        password,
        notion_broken: notion_broken(&server, account_id).await?,
        google: google_state(&server, account_id).await?,
        links: links(&server, account_id).await?,
        plan: plan_line(&level),
        plan_over: !level.has_room(),
        can_subscribe: level.can_subscribe(),
    })
}

/// The session cookie, resolved to an account. `None` means signed out, which
/// is a state to render rather than an error.
#[cfg(feature = "ssr")]
pub(crate) async fn session() -> Result<Option<(crate::state::ServerState, i64)>, ServerFnError> {
    use axum::extract::Extension;
    use axum_extra::extract::cookie::CookieJar;

    let Extension(server) = leptos_axum::extract::<Extension<crate::state::ServerState>>().await?;
    let jar = leptos_axum::extract::<CookieJar>().await?;
    let Some(cookie) = jar.get(crate::routes::SESSION_COOKIE) else {
        return Ok(None);
    };
    match server.db.session_account(cookie.value()).await {
        Ok(Some(id)) => Ok(Some((server, id))),
        Ok(None) => Ok(None),
        Err(e) => Err(ServerFnError::new(format!("session lookup failed: {e}"))),
    }
}

/// What the Notion round trip did, said out loud.
///
/// The callback distinguishes nine outcomes and redirects to `?notion=...`
/// for each; for a while this page read none of them. So choosing "select
/// existing pages" on Notion's consent screen -- which duplicates nothing
/// and therefore creates no calendar -- returned someone to an unchanged
/// page with no explanation, and so did a cancelled consent, a failed token
/// exchange, and a failed MKCALENDAR. Four different silences that all look
/// like "the button does nothing".
#[component]
fn Notice() -> impl IntoView {
    let query = use_query_map();
    // Read once and untracked. This says what just happened, which is not a
    // property of the URL -- reading it reactively would make the message
    // vanish the instant the query is stripped below.
    let state = StoredValue::new(query.read_untracked().get("notion").unwrap_or_default());

    // Strip `?notion=...` from the address bar, after rendering.
    //
    // Nothing used to: the callback redirects to /me?notion=connected and
    // the parameter stayed, so "Calendar created." came back on every
    // reload of that URL, and on every return to a bookmark of it. A
    // sentence about something that happened once, shown as though it were
    // still true -- the day after, it is simply false.
    //
    // replaceState rather than a router navigation: this changes nothing
    // the page renders from, and a navigate() would remount the view and
    // re-fetch the credentials to achieve the same address bar.
    #[cfg(feature = "hydrate")]
    Effect::new(move |_| {
        if state.get_value().is_empty() {
            return;
        }
        if let Some(w) = web_sys::window() {
            if let Ok(h) = w.history() {
                let path = w
                    .location()
                    .pathname()
                    .unwrap_or_else(|_| "/me".to_string());
                let _ = h.replace_state_with_url(&wasm_bindgen::JsValue::NULL, "", Some(&path));
            }
        }
    });

    view! {
        <Show when=move || !state.get_value().is_empty()>
            {move || {
                let (tone, text): (&str, &str) = match state.get_value().as_str() {
                    "connected" => ("ok", "Calendar created."),
                    "reconnected" => ("ok", "Reconnected. Syncing will resume within a minute."),
                    // The one worth explaining rather than reporting: it is
                    // not a failure, it is a different button on Notion's
                    // screen, and the fix is to press the other one.
                    "no-template" => (
                        "note",
                        "No calendar was created. On Notion's screen, choose \"Duplicate\" \
                         rather than selecting an existing page -- this creates its own \
                         database so the columns it relies on are known.",
                    ),
                    "cancelled" => ("note", "Nothing was connected."),
                    "expired" => ("note", "That took too long. Try again."),
                    "calendar" => (
                        "note",
                        "Notion connected, but the calendar could not be created. Try again.",
                    ),
                    // incomplete | exchange | db, and anything else.
                    _ => ("note", "Something went wrong connecting Notion. Try again."),
                };
                let class = if tone == "ok" {
                    "rounded-lg bg-canvas border border-hairline p-4 mb-6 text-body"
                } else {
                    "rounded-lg bg-canvas border border-hairline p-4 mb-6 text-body text-ink-48"
                };
                view! { <div data-testid="notice" class=class>{text}</div> }
            }}
        </Show>
    }
}

#[component]
pub fn Me() -> impl IntoView {
    let credentials = Resource::new(|| (), |_| my_credentials());
    let rotate = Action::new(|(): &()| async { rotate_password().await });
    let rotated = rotate.value();
    let disconnect = Action::new(|id: &i64| {
        let id = *id;
        async move { unlink(id).await }
    });
    let disconnected = disconnect.value();

    view! {
      <Column class="py-8">
        // Above the Suspense, so the outcome survives whichever branch
        // renders. Inside the signed-in card it was lost whenever the
        // session expired between Notion's callback and this page -- the one
        // moment someone most needs to be told what happened.
        <Notice/>
        <Suspense fallback=|| {
            view! { <p class="text-body text-ink-48">"Loading…"</p> }
        }>
            {move || Suspend::new(async move {
                match credentials.await {
                    Err(e) => view! { <ErrorBox message=e.to_string()/> }.into_any(),
                    Ok(None) => view! { <SignedOut/> }.into_any(),
                    Ok(Some(c)) => {
                        // Both actions answer with a whole Credentials, so
                        // the card shows whichever ran last rather than
                        // whichever is listed first here. Taking `rotated`
                        // unconditionally would make an unlink appear to do
                        // nothing for anyone who had rotated earlier in the
                        // same visit -- the list would keep the row until a
                        // reload.
                        let shown = Signal::derive(move || {
                            let latest = if disconnect.version().get() > rotate.version().get() {
                                disconnected.get()
                            } else {
                                rotated.get()
                            };
                            latest.and_then(|r| r.ok()).unwrap_or_else(|| c.clone())
                        });
                        view! {
                            <CredentialCard credentials=shown rotate=rotate disconnect=disconnect/>
                        }
                        .into_any()
                    }
                }
            })}
        </Suspense>
      </Column>
    }
}

#[component]
fn SignedOut() -> impl IntoView {
    view! {
        <h1 class="text-title font-semibold mb-2">"Your calendars"</h1>
        <p class="text-body text-ink-48 mb-6">
            "Sign in to get the CalDAV details for your phone."
        </p>
        // "Log in / Sign up", matching the landing page: one button is the
        // whole point, and a button labelled "Sign in" with nothing beside
        // it leaves somebody without an account reading a page that offers
        // them nothing. Keycloak's own screen carries the Register link.
        <ServerLink
            href="/signin"
            label="Log in / Sign up"
            testid="signin"
            button=true
            class="w-full h-12 inline-flex items-center justify-center rounded-full
                   bg-action text-canvas text-body font-semibold no-underline"
        />
    }
}

#[component]
fn ErrorBox(message: String) -> impl IntoView {
    view! {
        <h1 class="text-title font-semibold mb-2">"Something went wrong"</h1>
        <p data-testid="error" class="text-body text-ink-48 mb-6">{message}</p>
        <A
            href="/me"
            attr:role="button"
            attr:class="w-full h-12 inline-flex items-center justify-center rounded-full
                        bg-canvas border border-hairline text-action text-body no-underline"
        >
            "Try again"
        </A>
    }
}

#[component]
fn CredentialCard(
    #[prop(into)] credentials: Signal<Credentials>,
    rotate: Action<(), Result<Credentials, ServerFnError>>,
    disconnect: Action<i64, Result<Credentials, ServerFnError>>,
) -> impl IntoView {
    view! {
        <Title text="Your account"/>
        <h1 class="text-title font-semibold mb-2">"Your CalDAV account"</h1>
        // Was the only instruction here, when typing it in was the only way.
        // There is a one-tap profile below now, so this reads as the fallback
        // it has become -- two sets of instructions competing for the same
        // job is how somebody ends up doing the hard one.
        <p class="text-body text-ink-48 mb-6">
            "Use the profile below, or enter these by hand: on iPhone, Settings → "
            "Calendar → Accounts → Add Account → Other → Add CalDAV Account."
        </p>

        <div class="rounded-lg bg-canvas border border-hairline divide-y divide-divider-soft">
            <CopyRow label="Server" value=Signal::derive(move || credentials.get().server) testid="server"/>
            <CopyRow label="User Name" value=Signal::derive(move || credentials.get().username) testid="username"/>
            <CopyRow label="Password" value=Signal::derive(move || credentials.get().password) testid="password"/>
        </div>

        <div class="mt-6">
            <PendingButton
                pending=rotate.pending()
                label="New password"
                busy="Changing"
                testid="rotate"
                class="w-full h-12 inline-flex items-center justify-center gap-2
                       rounded-full bg-canvas border border-hairline text-action
                       text-body disabled:opacity-40 disabled:cursor-not-allowed"
                on_click=Callback::new(move |()| {
                    rotate.dispatch(());
                })
            />
            <p class="mt-2 text-fine text-ink-48">
                "Changing it signs out any device using the old one."
            </p>

            // One tap on an iPhone or a Mac: Safari downloads the profile
            // and Settings offers to install it, with the account filled in.
            // Nothing to retype, and nothing to mistype.
            //
            // `ServerLink`, so the router does not try to own a navigation
            // that is really a download. Shown always: the profile is built
            // from CALDAV_PUBLIC_URL, which the portal refuses to start
            // without.
            <ServerLink
                href="/me/caldav.mobileconfig"
                label="Set up on iPhone or Mac"
                testid="mobileconfig"
                button=true
                class="w-full h-11 mt-4 inline-flex items-center justify-center
                       rounded-full bg-canvas border border-hairline text-action
                       text-body no-underline"
            />
            <p class="mt-2 text-fine text-ink-48">
                "Downloads a profile. Open Settings to install it -- the account is "
                "filled in for you."
            </p>

            // Opens the web calendar with the server and user name already in
            // its form. The password is not in that link and will not be: it
            // is the one secret here, and a URL is the worst place to put one
            // -- address bar, history, every screenshot, any log that records
            // a path.
            //
            // A plain anchor with `rel="external"`, not `A`: that is another
            // origin, and the router would try to own the navigation.
            <Show when=move || !credentials.get().webcaldav_url.is_empty()>
                <a
                    href=move || credentials.get().webcaldav_url
                    // New tab: the portal page is where the password is, and
                    // the next thing somebody does over there is paste it.
                    // Replacing this tab means going Back to fetch it.
                    //
                    // `noopener` is not decoration with `_blank`: without it
                    // the opened page gets a handle to this one. `noreferrer`
                    // matches the Notion link beside it.
                    target="_blank"
                    rel="external noopener noreferrer"
                    data-testid="open-webcaldav"
                    class="w-full h-11 mt-4 inline-flex items-center justify-center gap-1
                           rounded-full bg-canvas border border-hairline text-action
                           text-body no-underline"
                >
                    <span class="material-symbols-outlined text-[16px]"
                          aria-hidden="true">"calendar_month"</span>
                    "Open the web calendar"
                </a>
                <p class="mt-2 text-fine text-ink-48">
                    "The address and user name are filled in. Copy the password above."
                </p>
            </Show>
        </div>

        // No `Show` around this any more: the row is always worth drawing.
        // It used to be hidden whenever `plan` was empty, which was exactly
        // the trial, which is exactly when someone most needs to be told
        // what they are on.
        <div
                data-testid="plan"
                class=move || {
                    let base = "rounded-lg border border-hairline p-4 mt-10 text-caption ";
                    if credentials.get().plan_over {
                        format!("{base}bg-canvas text-ink")
                    } else {
                        format!("{base}bg-parchment text-ink-48")
                    }
                }
            >
                <p>{move || credentials.get().plan}</p>
                // Shown to anyone not already subscribed, trial included.
                //
                // Filled only when the cap is actually in the way. During
                // the trial this sat directly above "Add a calendar" as a
                // second full-width blue button, and the page then asked for
                // money with the same weight it used to ask for the thing
                // the money is for. Quiet here, loud once it matters --
                // `plan_over` already decides the card's own emphasis.
                <Show when=move || credentials.get().can_subscribe>
                    {move || {
                        let over = credentials.get().plan_over;
                        let class = if over {
                            "w-full h-11 mt-3 inline-flex items-center justify-center \
                             rounded-full bg-action text-canvas text-body font-semibold \
                             no-underline"
                        } else {
                            "w-full h-11 mt-3 inline-flex items-center justify-center \
                             rounded-full bg-canvas border border-hairline text-action \
                             text-body no-underline"
                        };
                        view! {
                            <ServerLink
                                href="/billing/checkout"
                                label="Subscribe"
                                testid="subscribe"
                                button=true
                                class=class
                            />
                        }
                    }}
                </Show>
            </div>

        <Show when=move || credentials.get().notion_broken>
            <div data-testid="needs-reconnect"
                 class="rounded-lg bg-canvas border border-hairline p-4 mt-10">
                <p class="text-body mb-3">
                    "Notion refused a connection. Calendars under it have stopped syncing."
                </p>
                <ServerLink
                    href="/notion/connect?intent=reconnect"
                    label="Reconnect Notion"
                    testid="reconnect-notion"
                    button=true
                    class="w-full h-11 inline-flex items-center justify-center rounded-full
                           bg-action text-canvas text-body font-semibold no-underline"
                />
            </div>
        </Show>

        <div class="flex items-baseline justify-between mt-10 mb-2">
            <h2 class="text-tagline font-semibold">"Calendars"</h2>
            // Next to the calendars, not in the footer: it is about these,
            // and somebody looking for it has just looked at one of them.
            <A href="/sync" attr:data-testid="sync-log"
               attr:class="text-caption text-action no-underline">
                "Sync activity"
            </A>
        </div>
        // A failed disconnect used to show nothing at all: `shown` keeps the
        // last good Credentials and drops the Err, so the row stayed put and
        // the button read as dead. The calendar server answering 405 looked
        // exactly like a missed tap.
        // Inline, not `ErrorBox`: that one is the whole-page "Something went
        // wrong" with a way back, and the page is fine -- one row's button
        // is not.
        <Show when=move || disconnect.value().get().is_some_and(|r| r.is_err())>
            <div
                data-testid="unlink-error"
                class="rounded-lg bg-canvas border border-hairline p-4 mb-4 text-caption"
            >
                {move || {
                    disconnect
                        .value()
                        .get()
                        .and_then(|r| r.err())
                        .map(|e| format!("The calendar was not disconnected: {e}"))
                        .unwrap_or_default()
                }}
            </div>
        </Show>
        <LinkList
            disconnect=disconnect
            links=Signal::derive(move || credentials.get().links)
            base=Signal::derive(move || credentials.get().server)
            // Unused distinction now: connecting *is* adding. Kept as a
            // signal only so the empty-state wording can differ.
            // Only changes the empty-state wording: connecting is adding,
            // so the button goes to the same place either way.
            needs_notion=Signal::derive(move || credentials.get().links.is_empty())
            google=Signal::derive(move || credentials.get().google)
        />


        <div class="mt-8">
            <ServerLink
                href="/signout"
                label="Sign out"
                testid="signout"
                class="text-body text-action no-underline inline-flex items-center h-11"
            />
        </div>
    }
}

#[component]
fn LinkList(
    disconnect: Action<i64, Result<Credentials, ServerFnError>>,
    #[prop(into)] links: Signal<Vec<CalendarLink>>,
    /// The CalDAV origin, so each row can show a URL rather than a path. A
    /// path is not something anyone can paste into a calendar client.
    #[prop(into)]
    base: Signal<String>,
    /// `true` when no healthy Notion connection exists, so the one button on
    /// this page has to go through connecting first.
    #[prop(into)]
    needs_notion: Signal<bool>,
    /// The Google account, if the deployment has Google at all and somebody
    /// has connected one.
    #[prop(into)]
    google: Signal<Option<GoogleAccount>>,
) -> impl IntoView {
    // The picker's list, and only the picker's. The link rows used to read
    // it too, to turn a calendar id into a name -- which meant a row could
    // not be drawn until Google answered, and on a slow or revoked grant the
    // whole list sat behind a spinner. The name is stored now.
    let calendars = Resource::new(|| (), |_| my_google_calendars());
    view! {
        <Show
            when=move || !links.get().is_empty()
            fallback=move || view! {
                <p class="text-body text-ink-48 mb-4">
                    {move || if needs_notion.get() {
                        "No calendars yet. Connect Notion to get started."
                    } else {
                        "No calendars yet. Add one and Notion will create the database."
                    }}
                </p>
            }
        >
            <div class="rounded-lg bg-canvas border border-hairline divide-y divide-divider-soft mb-4">
                <For each=move || links.get() key=|l| l.id let:l>
                    {
                        // The full URL, for clients that cannot walk
                        // /.well-known/caldav to the calendar home and have
                        // to be handed the collection itself. Which is
                        // exactly the kind of thing nobody retypes by hand.
                        let uri = l.uri.clone();
                        let url = Signal::derive(move || {
                            format!("{}{}", base.get().trim_end_matches('/'), uri)
                        });
                        // A Google link has no URL anyone can paste into a
                        // calendar client -- the calendar already lives in
                        // their Google account. Showing an empty CopyRow
                        // would offer a copy button for nothing.
                        let is_google = l.is_google;
                        let target_name = l.target_name.clone();
                        let notion = l.notion_url.clone();
                        let has_notion = !notion.is_empty();
                        let id = l.id;
                        // The ids, because the names can be identical. Two
                        // calendars duplicated from one Notion template
                        // inherit that template's title, and until the name
                        // is disambiguated at creation the list shows the
                        // same word twice with nothing to choose between.
                        //
                        // Database id in full, dashes and all, because that
                        // is the form Notion's own API and error messages
                        // use -- stripping them to match the URL would make
                        // it unsearchable in the place it is needed.
                        let db_id = l.notion_database_id.clone();
                        let conn_id = l.notion_connection_id;
                        let workspace = l.notion_workspace_name.clone();
                        // Per row, not per list: confirming one calendar
                        // must not arm the button on every other one.
                        let confirming = RwSignal::new(false);
                        view! {
                            <div>
                                <Show
                                    when=move || !is_google
                                    fallback={
                                        let name = l.name.clone();
                                        let target_name = target_name.clone();
                                        move || view! {
                                            <div class="px-4 py-3" data-testid="link-google">
                                                <p class="text-body">{name.clone()}</p>
                                                <p class="text-caption text-ink-48">
                                                    "Syncs into Google · "
                                                    {target_name.clone()}
                                                </p>
                                            </div>
                                        }
                                    }
                                >
                                    <CopyRow label=l.name.clone() value=url testid="link-url"/>
                                </Show>
                                <dl
                                    data-testid="link-meta"
                                    class="px-4 pb-2 -mt-1 text-caption text-ink-48
                                           grid grid-cols-[auto_1fr] gap-x-3 gap-y-0.5"
                                >
                                    // Workspace first, and named. "Connection
                                    // 2" is a number with no referent; the
                                    // workspace is what makes it obvious why
                                    // two calendars share one grant, and what
                                    // revoking it in Notion would cost.
                                    <dt>"Workspace"</dt>
                                    <dd>
                                        {workspace.clone()}
                                        <span class="text-ink-48">
                                            {format!(" (connection {conn_id})")}
                                        </span>
                                    </dd>
                                    <Show when={
                                        let has = !db_id.is_empty();
                                        move || has
                                    }>
                                        <dt>"Database"</dt>
                                        // break-all: a Notion id is 36
                                        // characters and the column is
                                        // capped at 430px, so it has to be
                                        // allowed to wrap mid-string or it
                                        // pushes the page sideways.
                                        <dd class="break-all font-mono">{db_id.clone()}</dd>
                                    </Show>
                                    <dt>"Link"</dt>
                                    <dd class="tabular-nums">{id}</dd>
                                </dl>
                                <Show when=move || has_notion>
                                    // Opens in Notion. `rel="external"` is not
                                    // needed -- the router only intercepts
                                    // same-origin anchors -- but target and rel
                                    // are: without `noopener` the opened page
                                    // gets a handle back to this one.
                                    <a
                                        href=notion.clone()
                                        target="_blank"
                                        rel="noopener noreferrer"
                                        data-testid="open-in-notion"
                                        class="px-4 pb-3 -mt-1 inline-flex items-center gap-1
                                               text-caption text-action no-underline h-11"
                                    >
                                        <span class="material-symbols-outlined text-[16px]"
                                              aria-hidden="true">"open_in_new"</span>
                                        "Open in Notion"
                                    </a>
                                </Show>
                                // Disconnect, in two steps.
                                //
                                // It deletes the calendar and every event in
                                // it, and caldav-rs has no undo -- the row and
                                // the collection both go. One stray tap on a
                                // phone is not a decision.
                                //
                                // In-page rather than `window.confirm`: that
                                // blocks the event loop, cannot be styled to
                                // say which calendar is going, and cannot be
                                // exercised by anything driving the browser.
                                //
                                // Still quiet in the first step. The scary
                                // wording belongs on the step that does the
                                // thing, not on the one that asks.
                                <Show
                                    when=move || confirming.get()
                                    fallback=move || view! {
                                        <button
                                            type="button"
                                            data-testid="unlink"
                                            on:click=move |_| confirming.set(true)
                                            class="px-4 pb-3 -mt-1 inline-flex items-center gap-1
                                                   text-caption text-ink-48 bg-transparent
                                                   border-0 h-11 cursor-pointer"
                                        >
                                            <span class="material-symbols-outlined text-[16px]"
                                                  aria-hidden="true">"link_off"</span>
                                            "Disconnect"
                                        </button>
                                    }
                                >
                                    <div data-testid="unlink-confirm" class="px-4 pb-3 -mt-1">
                                        // Says what goes and what stays. "Are
                                        // you sure?" asks a question the
                                        // reader cannot answer.
                                        <p class="text-caption text-ink mb-2">
                                            "Remove this calendar and the events in it? \
                                             The Notion database is not touched."
                                        </p>
                                        <div class="flex gap-2">
                                            <button
                                                type="button"
                                                data-testid="unlink-yes"
                                                disabled=move || disconnect.pending().get()
                                                on:click=move |_| {
                                                    disconnect.dispatch(id);
                                                }
                                                // No red. `lib.rs` sets one
                                                // accent and says it is
                                                // non-negotiable, so a
                                                // destructive colour would be
                                                // a second one. The weight is
                                                // carried by the wording and
                                                // by making this the step you
                                                // have to arrive at.
                                                class="h-11 px-4 inline-flex items-center
                                                       justify-center rounded-full border
                                                       border-hairline bg-canvas text-caption
                                                       text-action cursor-pointer
                                                       disabled:opacity-50"
                                            >
                                                {move || if disconnect.pending().get() {
                                                    "Removing…"
                                                } else {
                                                    "Remove calendar"
                                                }}
                                            </button>
                                            <button
                                                type="button"
                                                data-testid="unlink-no"
                                                on:click=move |_| confirming.set(false)
                                                class="h-11 px-4 inline-flex items-center
                                                       justify-center rounded-full
                                                       bg-transparent border-0 text-caption
                                                       text-action cursor-pointer"
                                            >
                                                "Cancel"
                                            </button>
                                        </div>
                                    </div>
                                </Show>
                            </div>
                        }
                    }
                </For>
            </div>
        </Show>
        // Straight to Notion. There is no page to pick and no screen in
        // between: Notion duplicates the calendar database during consent,
        // and the calendar exists by the time the browser comes back.
        <ServerLink
            href="/notion/connect"
            label="Add a calendar"
            testid="add-calendar"
            button=true
            class="w-full h-12 inline-flex items-center justify-center rounded-full
                   bg-action text-canvas text-body font-semibold no-underline"
        />
        {move || google_row(google.get(), calendars)}
    }
}

/// The list of Google calendars, each one a way to start a link.
///
/// Picking happens *before* Notion rather than after. Notion duplicates the
/// calendar database during consent, so by the time the browser returns there
/// is a database and nothing left to choose -- the Google calendar is the one
/// decision that has to be made first, and it rides through the round trip in
/// `notion_flow`.
///
/// A calendar already linked is still listed. Deciding otherwise would mean
/// loading the links here to compare, and the claim is guarded by a unique
/// index anyway: picking a taken one fails with a message instead of silently
/// making a second link.
fn google_picker(calendars: Resource<Result<Vec<GoogleCalendar>, ServerFnError>>) -> impl IntoView {
    view! {
            <Suspense fallback=|| view! { <p class="text-caption text-ink-48">"Loading calendars…"</p> }>
                {move || Suspend::new(async move {
                    match calendars.await {
                        Err(e) => view! {
                            <p class="text-caption text-danger">{format!("Could not read your calendars: {e}")}</p>
                        }.into_any(),
                        Ok(cs) if cs.is_empty() => view! {
                            // Not an error: an account whose every calendar is
                            // read-only has nothing to pick, and saying which is
                            // kinder than an empty box.
                            <p class="text-caption text-ink-48">
                                "No calendars you can write to."
                            </p>
                        }.into_any(),
                        Ok(cs) => view! {
                            <p class="text-caption text-ink-48 mb-2">
                                "Or add one into a Google calendar:"
                            </p>
                            <ul class="flex flex-col gap-2">
                                {cs.into_iter().map(|c| {
                                    let href = c.connect_href;
                                    view! {
                                        <li>
    <ServerLink
                                                href=href
                                                testid="pick-google-calendar"
                                                class="w-full h-11 px-4 inline-flex items-center justify-between gap-2
                                                   rounded-xl border border-hairline no-underline
                                                   hover:bg-canvas-subtle"
                                            >
                                                // The chevron, and the colour on
                                                // the name, are what say "this is
                                                // a button". Without them the row
                                                // is a bordered box that happens
                                                // to be a link, and somebody
                                                // reads it as a list of calendars
                                                // they already have.
                                                <span class="text-body text-action truncate">{c.summary}</span>
                                                <span class="inline-flex items-center gap-2 shrink-0">
                                                    <Show when=move || c.primary>
                                                        <span class="text-caption text-ink-48">"primary"</span>
                                                    </Show>
                                                    <span aria-hidden="true" class="text-ink-48">"\u{203a}"</span>
                                                </span>
                                            </ServerLink>
                                        </li>
                                    }
                                }).collect_view()}
                            </ul>
                        }.into_any(),
                    }
                })}
            </Suspense>
        }
}

/// The Google account row.
///
/// Three states and not two. "Never connected" offers the connect; "connected"
/// names the account, because somebody with two Gmail addresses cannot act on
/// the word alone; "refused" says so and offers the repair, because a grant
/// that has stopped is the failure this product is arranged against and
/// saying nothing is how it wins -- the same argument `notion_broken` makes
/// one screen up.
///
/// Reconnecting is the repair for the refused case *and* the way to switch
/// accounts, so it is one link rather than two.
fn google_row(
    google: Option<GoogleAccount>,
    calendars: Resource<Result<Vec<GoogleCalendar>, ServerFnError>>,
) -> impl IntoView {
    view! {
        <div class="mt-3">
            {match google {
                None => view! {
                    <ServerLink
                        href="/google/connect"
                        label="Connect Google Calendar"
                        testid="connect-google"
                        button=true
                        class="w-full h-12 inline-flex items-center justify-center rounded-full
                               border border-hairline text-body no-underline"
                    />
                }.into_any(),
                Some(g) if g.broken => view! {
                    <p class="text-caption text-danger mb-2">
                        "Google stopped accepting " {g.email.clone()}
                        ". Anything syncing to it has stopped."
                    </p>
                    <ServerLink
                        href="/google/connect"
                        label="Reconnect Google"
                        testid="reconnect-google"
                        button=true
                        class="w-full h-12 inline-flex items-center justify-center rounded-full
                               border border-hairline text-body no-underline"
                    />
                }.into_any(),
                Some(g) => view! {
                    <p class="text-caption text-ink-48 mb-2">
                        "Google connected as " {g.email.clone()}
                    </p>
                    {google_picker(calendars)}
                }.into_any(),
            }}
        </div>
    }
}
