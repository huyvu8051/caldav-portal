//! The credentials page: what a person came here to get.

use crate::ui::{Column, CopyRow, PendingButton, ServerLink};
use leptos::prelude::*;
use leptos_meta::Title;
use leptos_router::components::A;
use leptos_router::hooks::use_query_map;
use serde::{Deserialize, Serialize};

/// One thing this account owns, on any of the three providers.
///
/// The same shape for all three, because the page treats them the same way:
/// a list you can add to and delete from, independent of whether anything
/// syncs. What differs is carried in fields rather than in types -- two
/// structs for "a calendar" and "a database" would have had to be kept in
/// step by hand for no gain.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ResourceRow {
    pub id: i64,
    pub name: String,
    /// The provider's own id: a collection path, a Notion database id, a
    /// Google calendar id. Shown where it is what somebody needs to act on.
    pub external_id: String,
    /// The full CalDAV URL, for a collection. Empty otherwise -- a Notion
    /// database and a Google calendar have no address anyone pastes into a
    /// calendar client.
    pub url: String,
    /// Where to open it at the provider, when there is somewhere. Empty for
    /// a CalDAV collection, which has no page.
    pub open_url: String,
    /// One line of context: the workspace a database came from, the account
    /// a Google calendar lives in.
    pub detail: String,
    /// How many syncs touch it. Deleting it takes them with it, and the
    /// confirmation has to be able to say how many.
    pub syncs: usize,
}

/// One row of the mapping: a source, a calendar, and the direction.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct SyncRow {
    pub id: i64,
    pub source: String,
    pub target: String,
    /// Whether events authored in the calendar flow back along this sync.
    ///
    /// Exactly one sync per calendar has it; the rest only push. Shown
    /// because a push-only sync is indistinguishable from a two-way one
    /// until somebody creates an event by hand and waits for it.
    pub receives_new: bool,
}

/// One option in the two pickers that make a new sync.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Choice {
    pub id: i64,
    pub label: String,
}

/// One Google calendar the portal does not hold yet.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct GoogleCalendar {
    pub id: String,
    pub summary: String,
    pub primary: bool,
    /// Which connected Google account it came from. Carried so adding it
    /// records the grant it is reached through, rather than guessing from
    /// whichever grant happens to be first -- the guess is wrong the moment
    /// a second account is connected.
    pub connection_id: i64,
    /// That account's address, to group the list by when there are several.
    pub email: String,
}

/// A connected Google account, as the page needs it.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct GoogleAccount {
    pub id: i64,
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
    /// Every connected Google account, not the first one. The schema has
    /// allowed several since `UNIQUE (account_id, google_sub)`; the code
    /// collapsed them to one with `LIMIT 1`, so a second connect succeeded
    /// and then showed nothing.
    pub google: Vec<GoogleAccount>,
    /// The calendars on our own server. Ours to create and destroy, and the
    /// only side of the three where "delete" means data is gone.
    pub caldav: Vec<ResourceRow>,
    /// The Notion databases this account has connected.
    pub notion: Vec<ResourceRow>,
    /// The Google calendars this account has taken into the portal.
    ///
    /// Named apart from `google`, which is the *account*. One is who is
    /// connected, the other is what of theirs the portal holds.
    ///
    /// From the database, not from Google. The rest of the account's
    /// calendars arrive separately from `my_google_calendars`, because that
    /// is a call to Google and no row on this page waits on one.
    pub google_calendars: Vec<ResourceRow>,
    /// The mapping: which source fills which calendar.
    pub syncs: Vec<SyncRow>,
    /// What the two pickers offer when making a new sync. Already-connected
    /// combinations are still listed; the insert refuses a duplicate and
    /// filtering every pair out here would mean sending the cross product.
    pub sources: Vec<Choice>,
    pub targets: Vec<Choice>,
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
        let portfolio = portfolio(&server, account_id).await?;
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
            caldav: portfolio.caldav,
            notion: portfolio.notion,
            google_calendars: portfolio.google,
            syncs: portfolio.syncs,
            sources: portfolio.sources,
            targets: portfolio.targets,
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
        let portfolio = portfolio(&server, account_id).await?;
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
            caldav: portfolio.caldav,
            notion: portfolio.notion,
            google_calendars: portfolio.google,
            syncs: portfolio.syncs,
            sources: portfolio.sources,
            targets: portfolio.targets,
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

    let portfolio = portfolio(&server, account_id).await?;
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
        caldav: portfolio.caldav,
        notion: portfolio.notion,
        google_calendars: portfolio.google,
        syncs: portfolio.syncs,
        sources: portfolio.sources,
        targets: portfolio.targets,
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

/// Everything this account owns, and the mapping between the two sides.
#[cfg(feature = "ssr")]
struct Portfolio {
    caldav: Vec<ResourceRow>,
    notion: Vec<ResourceRow>,
    google: Vec<ResourceRow>,
    syncs: Vec<SyncRow>,
    sources: Vec<Choice>,
    targets: Vec<Choice>,
}

/// Reads the three resource lists and the syncs between them.
///
/// Resources first and syncs second, not the other way round. Listing from
/// `sync_pair` would make a calendar with nothing in it invisible, which is
/// exactly the thing the page now has to be able to show: a calendar exists
/// whether or not anything fills it.
///
/// No provider call. Every name comes out of `resource`.
#[cfg(feature = "ssr")]
async fn portfolio(
    server: &crate::state::ServerState,
    account_id: i64,
) -> Result<Portfolio, ServerFnError> {
    use crate::db::Kind;
    use std::collections::HashMap;

    let fail = |what: &str| {
        let what = what.to_string();
        move |e: sqlx::Error| ServerFnError::new(format!("could not list {what}: {e}"))
    };
    let collections = server
        .db
        .resources(account_id, Kind::CaldavCalendar)
        .await
        .map_err(fail("calendars"))?;
    let databases = server
        .db
        .resources(account_id, Kind::NotionDatabase)
        .await
        .map_err(fail("databases"))?;
    let gcals = server
        .db
        .resources(account_id, Kind::GoogleCalendar)
        .await
        .map_err(fail("google calendars"))?;
    let pairs = server.db.pairs(account_id).await.map_err(fail("syncs"))?;

    // Which workspace each database came from, and which account each Google
    // calendar lives in. One query each, not one per row.
    let workspaces: HashMap<i64, String> = server
        .db
        .notion_connections(account_id)
        .await
        .map_err(fail("connections"))?
        .into_iter()
        .map(|c| (c.id, c.workspace_name))
        .collect();
    // Which account each Google calendar lives in. A map, not one address:
    // a person can connect several, and labelling every calendar with the
    // first one would be wrong for all but one of them.
    let google_email: HashMap<i64, String> = server
        .db
        .google_connections(account_id)
        .await
        .map_err(fail("the google connections"))?
        .into_iter()
        .map(|c| (c.id, c.email))
        .collect();

    let mut touched: HashMap<i64, usize> = HashMap::new();
    for p in &pairs {
        *touched.entry(p.source.id).or_default() += 1;
        *touched.entry(p.target.id).or_default() += 1;
    }
    let touches = |id: i64| touched.get(&id).copied().unwrap_or(0);

    let caldav: Vec<ResourceRow> = collections
        .iter()
        .map(|c| ResourceRow {
            id: c.id,
            name: c.display_name.clone(),
            external_id: c.external_id.clone(),
            url: format!(
                "{}{}",
                server.caldav_public_url.trim_end_matches('/'),
                c.external_id
            ),
            open_url: String::new(),
            detail: String::new(),
            syncs: touches(c.id),
        })
        .collect();

    let notion: Vec<ResourceRow> = databases
        .iter()
        .map(|d| ResourceRow {
            id: d.id,
            name: d.display_name.clone(),
            // notion.so accepts the id with the dashes stripped, which is the
            // form Notion's own links use. The id itself is shown with them,
            // because that is the form Notion's API and error messages use.
            open_url: format!("https://notion.so/{}", d.external_id.replace('-', "")),
            external_id: d.external_id.clone(),
            url: String::new(),
            detail: d
                .notion_connection_id
                .and_then(|id| workspaces.get(&id).cloned())
                .unwrap_or_default(),
            syncs: touches(d.id),
        })
        .collect();

    let google: Vec<ResourceRow> = gcals
        .iter()
        .map(|g| ResourceRow {
            id: g.id,
            name: g.display_name.clone(),
            external_id: g.external_id.clone(),
            url: String::new(),
            open_url: String::new(),
            detail: g
                .google_connection_id
                .and_then(|id| google_email.get(&id).cloned())
                .unwrap_or_default(),
            syncs: touches(g.id),
        })
        .collect();

    let label = |kind: Kind, name: &str| match kind {
        Kind::NotionDatabase => format!("Notion · {name}"),
        Kind::CaldavCalendar => format!("Your server · {name}"),
        Kind::GoogleCalendar => format!("Google · {name}"),
    };

    let syncs = pairs
        .iter()
        .map(|p| SyncRow {
            id: p.id,
            source: label(p.source.kind, &p.source.display_name),
            target: label(p.target.kind, &p.target.display_name),
            receives_new: p.receives_new,
        })
        .collect();

    // A Google calendar is on both lists on purpose: the bridge carries
    // Notion into Google today, and Google out of a calendar is the shape
    // the schema allows for when it can. Offering it in the picker and
    // having the bridge skip it would be worse than not offering it, so the
    // page says which combinations are carried -- see `SyncTable`.
    let sources = databases
        .iter()
        .map(|d| Choice {
            id: d.id,
            label: label(Kind::NotionDatabase, &d.display_name),
        })
        .chain(gcals.iter().map(|g| Choice {
            id: g.id,
            label: label(Kind::GoogleCalendar, &g.display_name),
        }))
        .collect();
    let targets = collections
        .iter()
        .map(|c| Choice {
            id: c.id,
            label: label(Kind::CaldavCalendar, &c.display_name),
        })
        .chain(gcals.iter().map(|g| Choice {
            id: g.id,
            label: label(Kind::GoogleCalendar, &g.display_name),
        }))
        .collect();

    Ok(Portfolio {
        caldav,
        notion,
        google,
        syncs,
        sources,
        targets,
    })
}

/// The connected Google account and whether its grant was refused.
#[cfg(feature = "ssr")]
async fn google_state(
    server: &crate::state::ServerState,
    account_id: i64,
) -> Result<Vec<GoogleAccount>, ServerFnError> {
    Ok(server
        .db
        .google_connections(account_id)
        .await
        .map_err(|e| ServerFnError::new(format!("could not read the google connections: {e}")))?
        .into_iter()
        .map(|c| GoogleAccount {
            id: c.id,
            email: c.email,
            broken: c.broken,
        })
        .collect())
}

/// The Google calendars the portal does not hold yet, across every connected
/// account.
///
/// Every account, not the first one. Reading one grant and stopping is what
/// this did, and with a second account connected the picker simply never
/// showed its calendars -- the account was listed, the connect had worked,
/// and nothing of theirs was offered.
///
/// A dead grant among several is skipped rather than fatal: the others still
/// have calendars to offer, and the page says which one needs repairing.
#[server]
pub async fn my_google_calendars() -> Result<Vec<GoogleCalendar>, ServerFnError> {
    let Some((server, account_id)) = session().await? else {
        return Ok(Vec::new());
    };
    let Some(google) = server.google.as_ref() else {
        return Ok(Vec::new());
    };
    let grants = server
        .db
        .google_grants(account_id)
        .await
        .map_err(|e| ServerFnError::new(format!("could not read the google grants: {e}")))?;
    // Which address each grant belongs to. The picker has to say so once
    // there are two accounts: a row called "Work" in both is otherwise two
    // identical rows, and picking the wrong one is only discovered later.
    let addresses: std::collections::HashMap<i64, String> = server
        .db
        .google_connections(account_id)
        .await
        .map_err(|e| ServerFnError::new(format!("could not read the google accounts: {e}")))?
        .into_iter()
        .map(|c| (c.id, c.email))
        .collect();

    let held: Vec<String> = server
        .db
        .resources(account_id, crate::db::Kind::GoogleCalendar)
        .await
        .map_err(|e| ServerFnError::new(format!("could not list calendars: {e}")))?
        .into_iter()
        .map(|r| r.external_id)
        .collect();

    let mut free = Vec::new();
    for (connection_id, refresh_token) in grants {
        let token = match crate::google_api::access_token(
            &refresh_token,
            &google.client_id,
            google.refresh_secret(),
        )
        .await
        {
            Ok(t) => t,
            // A revoked grant is recorded where the page can show it, not
            // only logged: this is the portal's own chance to discover it,
            // and without this the bridge would be the only one to find out.
            //
            // Marked against *this* connection. Marking by account was
            // correct while there could only be one and became a bug the
            // moment there could be two -- one refusal would have stopped
            // every account this person had connected.
            Err(e) if e == "invalid_grant" => {
                let _ = server
                    .db
                    .mark_google_invalid(account_id, connection_id)
                    .await;
                continue;
            }
            Err(e) => return Err(ServerFnError::new(format!("google token: {e}"))),
        };

        let listed = crate::google_api::calendars(&token)
            .await
            .map_err(|e| ServerFnError::new(format!("google calendars: {e}")))?;

        // Google's names are in hand, so the cached ones catch up here.
        //
        // This is the only place the portal learns that a calendar was
        // renamed, and it costs no request of its own -- the list was
        // fetched for the picker either way. Failing to write them back is
        // not worth failing the page for: the rows keep the name they had.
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

        free.extend(free_calendars(
            listed,
            &held,
            connection_id,
            addresses
                .get(&connection_id)
                .map(String::as_str)
                .unwrap_or(""),
        ));
    }
    Ok(free)
}

/// Takes one Google calendar into the portal.
///
/// This is all it does. Clicking a calendar used to navigate to Notion's
/// consent screen, because the only way to make a link once was: Notion
/// duplicates a database, then that database is paired with the chosen
/// calendar. The resource model removed that coupling and the picker kept
/// the old href, so picking a calendar sent somebody to a different
/// provider's permission screen with no explanation.
///
/// Now it records the calendar, with the grant it is reached through, and
/// the Syncs list is where it gets connected to something. That also settles
/// which account a calendar belongs to once there are two -- the connection
/// is on the row rather than guessed from whichever grant came first.
#[server]
pub async fn add_google_calendar(
    connection_id: i64,
    calendar_id: String,
    name: String,
) -> Result<Credentials, ServerFnError> {
    let Some((server, account_id)) = session().await? else {
        return Err(ServerFnError::new("not signed in"));
    };
    // Scoped by account: a guessed connection id must not attach somebody
    // else's grant to a calendar here.
    if !server
        .db
        .google_connections(account_id)
        .await
        .map_err(|e| ServerFnError::new(e.to_string()))?
        .iter()
        .any(|c| c.id == connection_id)
    {
        return Err(ServerFnError::new("that Google account is not yours"));
    }
    server
        .db
        .put_resource(
            account_id,
            crate::db::Kind::GoogleCalendar,
            &calendar_id,
            &name,
            Some(connection_id),
        )
        .await
        .map_err(|e| ServerFnError::new(format!("could not add that calendar: {e}")))?;
    fresh(&server, account_id).await
}

/// Forgets one Google account and everything reached through it.
///
/// Nothing in Google is touched. The grant stays live on Google's side
/// until it is revoked at myaccount.google.com/permissions, which the
/// privacy policy says and this button does not do -- it only stops the
/// portal using it.
#[server]
pub async fn forget_google_account(connection_id: i64) -> Result<Credentials, ServerFnError> {
    let Some((server, account_id)) = session().await? else {
        return Err(ServerFnError::new("not signed in"));
    };
    server
        .db
        .delete_google_connection(account_id, connection_id)
        .await
        .map_err(|e| ServerFnError::new(e.to_string()))?;
    fresh(&server, account_id).await
}

/// The calendars the portal does not already hold.
///
/// Split from the request so the rule can be tested without a network. It
/// is one `contains`, and getting it wrong is how the same calendar ends up
/// listed twice on one screen.
#[cfg(feature = "ssr")]
fn free_calendars(
    listed: Vec<crate::google_api::Calendar>,
    held: &[String],
    connection_id: i64,
    email: &str,
) -> Vec<GoogleCalendar> {
    let held: std::collections::HashSet<&str> = held.iter().map(String::as_str).collect();
    listed
        .into_iter()
        .filter(|c| !held.contains(c.id.as_str()))
        .map(|c| GoogleCalendar {
            id: c.id,
            summary: c.summary,
            primary: c.primary,
            connection_id,
            email: email.to_string(),
        })
        .collect()
}

#[cfg(all(test, feature = "ssr"))]
mod picker_tests {
    use super::*;
    use crate::google_api::Calendar;

    fn cal(id: &str) -> Calendar {
        Calendar {
            id: id.into(),
            summary: id.into(),
            primary: false,
            writable: true,
        }
    }

    #[test]
    fn a_calendar_the_portal_already_holds_is_not_offered_again() {
        // The bug this closes was visible on one screen: the Google section
        // listed "Personal", and the picker offered "Personal" directly
        // underneath it.
        let free = free_calendars(
            vec![cal("me@gmail.com"), cal("family@group.calendar.google.com")],
            &["me@gmail.com".to_string()],
            7,
            "me@gmail.com",
        );
        let ids: Vec<&str> = free.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["family@group.calendar.google.com"]);
    }

    #[test]
    fn holding_none_offers_everything() {
        assert_eq!(
            free_calendars(vec![cal("a"), cal("b")], &[], 1, "x@y.z").len(),
            2
        );
    }

    #[test]
    fn every_offered_calendar_carries_the_account_it_came_from() {
        // The field that makes two Google accounts work. Without it a
        // calendar is recorded against whichever grant happened to be
        // first, and a token is then minted for an account that cannot see
        // it -- which surfaces as a revoked grant on a connection that is
        // perfectly fine.
        let free = free_calendars(vec![cal("a"), cal("b")], &[], 42, "two@gmail.com");
        assert!(free.iter().all(|c| c.connection_id == 42), "{free:?}");
        // And the address, because two accounts can hold a calendar with
        // the same name and the row is the only place that can tell them
        // apart.
        assert!(free.iter().all(|c| c.email == "two@gmail.com"), "{free:?}");
    }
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

    let portfolio = portfolio(&server, account_id).await?;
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
        caldav: portfolio.caldav,
        notion: portfolio.notion,
        google_calendars: portfolio.google,
        syncs: portfolio.syncs,
        sources: portfolio.sources,
        targets: portfolio.targets,
        plan: plan_line(&level),
        plan_over: !level.has_room(),
        can_subscribe: level.can_subscribe(),
    })
}

/// Everything a page needs after a change, without the caller assembling it.
///
/// Each of the actions below ends by handing back the whole account, so the
/// page redraws from one source rather than patching a row it hopes matches.
#[cfg(feature = "ssr")]
async fn fresh(
    server: &crate::state::ServerState,
    account_id: i64,
) -> Result<Credentials, ServerFnError> {
    let account = server
        .db
        .account(account_id)
        .await
        .map_err(|e| ServerFnError::new(e.to_string()))?
        .ok_or_else(|| ServerFnError::new("session points at no account"))?;
    let username = account
        .caldav_username
        .clone()
        .ok_or_else(|| ServerFnError::new("no CalDAV credential"))?;
    let password = server
        .caldav
        .password(&username)
        .await
        .map_err(|e| ServerFnError::new(format!("could not read the credential: {e}")))?;
    let level = crate::billing::access_for(server, &account)
        .await
        .map_err(ServerFnError::new)?;
    let portfolio = portfolio(server, account_id).await?;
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
        notion_broken: notion_broken(server, account_id).await?,
        google: google_state(server, account_id).await?,
        caldav: portfolio.caldav,
        notion: portfolio.notion,
        google_calendars: portfolio.google,
        syncs: portfolio.syncs,
        sources: portfolio.sources,
        targets: portfolio.targets,
        plan: plan_line(&level),
        plan_over: !level.has_room(),
        can_subscribe: level.can_subscribe(),
    })
}

/// Removes one sync. Both sides stay exactly as they were.
///
/// This used to be half of a button that also deleted a calendar, and
/// separating them is the whole point: a sync is a thing you can remove
/// without losing either end of it. The calendar keeps its events and its
/// subscribers; the Notion database keeps everything; only the arrow
/// between them goes.
#[server]
pub async fn remove_sync(pair_id: i64) -> Result<Credentials, ServerFnError> {
    let Some((server, account_id)) = session().await? else {
        return Err(ServerFnError::new("not signed in"));
    };
    server
        .db
        .unpair(account_id, pair_id)
        .await
        .map_err(|e| ServerFnError::new(e.to_string()))?;
    fresh(&server, account_id).await
}

/// Removes one resource, and with it every sync it took part in.
///
/// What that destroys depends on what the resource is, and the difference
/// is not cosmetic:
///
/// - A **CalDAV calendar** is ours. The collection and the events in it are
///   deleted from caldav-rs, and caldav-rs has no undo.
/// - A **Notion database** and a **Google calendar** are not. Nothing is
///   deleted at the provider; the portal forgets the row and stops offering
///   it. The data stays where its owner put it.
///
/// The collection goes first and the row second. The row is the only record
/// of which collection this is, so dropping it first and failing on the
/// DELETE would leave a calendar nothing can name, let alone remove.
/// Failing the other way round costs a retry: `delete_calendar` treats 404
/// as success, so the second attempt gets past the step that already
/// happened.
#[server]
pub async fn delete_resource(resource_id: i64) -> Result<Credentials, ServerFnError> {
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
    // nothing rather than deleting their calendar. `delete_resource` scopes
    // again; this read is what decides whether a collection has to go first.
    let mut found = None;
    for kind in [
        crate::db::Kind::CaldavCalendar,
        crate::db::Kind::NotionDatabase,
        crate::db::Kind::GoogleCalendar,
    ] {
        if let Some(r) = server
            .db
            .resources(account_id, kind)
            .await
            .map_err(|e| ServerFnError::new(e.to_string()))?
            .into_iter()
            .find(|r| r.id == resource_id)
        {
            found = Some(r);
            break;
        }
    }
    let resource = found.ok_or_else(|| ServerFnError::new("no such calendar"))?;

    if resource.kind == crate::db::Kind::CaldavCalendar {
        let username = account
            .caldav_username
            .clone()
            .ok_or_else(|| ServerFnError::new("no CalDAV credential"))?;
        let password = server
            .caldav
            .password(&username)
            .await
            .map_err(|e| ServerFnError::new(format!("could not read the credential: {e}")))?;
        crate::caldav_client::CaldavClient::new(&server.caldav_public_url)
            .delete_calendar(&username, &password, &resource.external_id)
            .await
            .map_err(|e| ServerFnError::new(format!("could not remove the calendar: {e}")))?;
    }

    server
        .db
        .delete_resource(account_id, resource_id)
        .await
        .map_err(|e| ServerFnError::new(e.to_string()))?;
    fresh(&server, account_id).await
}

/// Makes a calendar on our own server, with nothing syncing into it.
///
/// The piece that makes CalDAV an independent side rather than a by-product
/// of connecting Notion. A calendar can exist first, be subscribed to on a
/// phone, and be given a source later -- or never.
///
/// The collection path is generated rather than taken from the name. A name
/// is somebody's words, it can repeat, and it can be edited; the path is an
/// identity that every client caches and every row the bridge writes is
/// keyed by.
#[server]
pub async fn create_calendar(name: String) -> Result<Credentials, ServerFnError> {
    let Some((server, account_id)) = session().await? else {
        return Err(ServerFnError::new("not signed in"));
    };
    let name = name.trim().to_string();
    if name.is_empty() {
        return Err(ServerFnError::new("the calendar needs a name"));
    }
    let account = server
        .db
        .account(account_id)
        .await
        .map_err(|e| ServerFnError::new(e.to_string()))?
        .ok_or_else(|| ServerFnError::new("session points at no account"))?;
    let username = account
        .caldav_username
        .clone()
        .ok_or_else(|| ServerFnError::new("no CalDAV credential"))?;
    let password = server
        .caldav
        .password(&username)
        .await
        .map_err(|e| ServerFnError::new(format!("could not read the credential: {e}")))?;

    let collection = format!("/calendars/{username}/cal-{}/", crate::oidc::random_token());
    crate::caldav_client::CaldavClient::new(&server.caldav_public_url)
        .make_calendar(&username, &password, &collection, &name)
        .await
        .map_err(|e| ServerFnError::new(format!("could not create the calendar: {e}")))?;
    server
        .db
        .put_resource(
            account_id,
            crate::db::Kind::CaldavCalendar,
            &collection,
            &name,
            None,
        )
        .await
        .map_err(|e| ServerFnError::new(e.to_string()))?;
    fresh(&server, account_id).await
}

/// Connects one source to one calendar.
///
/// Both already exist, so this writes a row and nothing else -- no round
/// trip to a provider, no calendar created. That is what having resources
/// and syncs as separate things buys: connecting is cheap and reversible,
/// and it does not drag an OAuth consent screen behind it.
#[server]
pub async fn connect_sync(source_id: i64, target_id: i64) -> Result<Credentials, ServerFnError> {
    let Some((server, account_id)) = session().await? else {
        return Err(ServerFnError::new("not signed in"));
    };
    // `None` means the row was already there. Returning the page unchanged
    // would redraw something identical, which is indistinguishable from a
    // button that did nothing -- the failure this whole page has kept
    // running into.
    if server
        .db
        .pair_resources(account_id, source_id, target_id)
        .await
        .map_err(|e| ServerFnError::new(format!("could not connect those: {e}")))?
        .is_none()
    {
        return Err(ServerFnError::new("those two are already connected"));
    }
    fresh(&server, account_id).await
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
                    // Refused before Notion was asked, which is the point:
                    // consent duplicates a database, so letting the round
                    // trip run would have made one nobody wanted and then
                    // refused to use it.
                    "already-filled" => (
                        "note",
                        "That calendar already has a source. Remove the sync first, or                          connect another database to it from the Syncs list -- connecting                          through Notion here would duplicate a second database for it.",
                    ),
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
    // `(pair, delete the calendar)`. The second half is the difference
    // between stopping a sync and destroying a calendar, and it is a
    // decision the row makes per provider -- so it travels with the id
    // rather than being a second action that would have to be kept in step.
    // Four actions, because there are four different things a person can
    // do and they used to be two buttons doing six. Each returns the whole
    // account so the page redraws from one source.
    let drop_sync = Action::new(|id: &i64| {
        let id = *id;
        async move { remove_sync(id).await }
    });
    let drop_resource = Action::new(|id: &i64| {
        let id = *id;
        async move { delete_resource(id).await }
    });
    let new_calendar = Action::new(|name: &String| {
        let name = name.clone();
        async move { create_calendar(name).await }
    });
    let link_up = Action::new(|(s, t): &(i64, i64)| {
        let (s, t) = (*s, *t);
        async move { connect_sync(s, t).await }
    });
    let forget_account = Action::new(|id: &i64| {
        let id = *id;
        async move { forget_google_account(id).await }
    });
    let take_calendar = Action::new(|(conn, id, name): &(i64, String, String)| {
        let (conn, id, name) = (*conn, id.clone(), name.clone());
        async move { add_google_calendar(conn, id, name).await }
    });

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
                        // Every action answers with a whole Credentials, and
                        // the card has to show whichever *finished* last.
                        //
                        // Comparing `version()` across the actions is what
                        // this used to do, and it is wrong: each Action
                        // counts its own dispatches, so three removals and
                        // then one connect compares 3 against 1 and the page
                        // redraws the state from before the connect. The
                        // row went into the database and the screen did not
                        // move -- which reads as a dead button.
                        //
                        // One signal, written by whichever action completed.
                        // Effects fire in completion order, so the last
                        // write is the newest answer by construction rather
                        // than by arithmetic on unrelated counters.
                        let newest = RwSignal::new(None::<Credentials>);
                        for value in [
                            rotated,
                            drop_sync.value(),
                            drop_resource.value(),
                            new_calendar.value(),
                            link_up.value(),
                            forget_account.value(),
                            take_calendar.value(),
                        ] {
                            Effect::new(move |_| {
                                if let Some(Ok(fresh)) = value.get() {
                                    newest.set(Some(fresh));
                                }
                            });
                        }
                        let shown = Signal::derive(move || {
                            newest.get().unwrap_or_else(|| c.clone())
                        });
                        view! {
                            <CredentialCard
                                credentials=shown
                                rotate=rotate
                                drop_sync=drop_sync
                                drop_resource=drop_resource
                                new_calendar=new_calendar
                                link_up=link_up
                                forget_account=forget_account
                                take_calendar=take_calendar
                            />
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
    drop_sync: Action<i64, Result<Credentials, ServerFnError>>,
    drop_resource: Action<i64, Result<Credentials, ServerFnError>>,
    new_calendar: Action<String, Result<Credentials, ServerFnError>>,
    link_up: Action<(i64, i64), Result<Credentials, ServerFnError>>,
    forget_account: Action<i64, Result<Credentials, ServerFnError>>,
    take_calendar: Action<(i64, String, String), Result<Credentials, ServerFnError>>,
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
            <h2 class="text-tagline font-semibold">"Your stuff"</h2>
            // Next to the calendars, not in the footer: it is about these,
            // and somebody looking for it has just looked at one of them.
            <A href="/sync" attr:data-testid="sync-log"
               attr:class="text-caption text-action no-underline">
                "Sync activity"
            </A>
        </div>

        // One place for every failure these buttons can produce. Inline,
        // not `ErrorBox`: that one is the whole-page "Something went wrong"
        // with a way back, and the page is fine -- one button is not.
        //
        // A failed action used to show nothing at all: `shown` keeps the
        // last good Credentials and drops the Err, so the row stayed put and
        // the button read as dead. The calendar server answering 405 looked
        // exactly like a missed tap.
        <ActionError action=drop_sync what="The sync was not removed"/>
        <ActionError action=drop_resource what="It was not deleted"/>
        <ActionError action=new_calendar what="The calendar was not created"/>
        <ActionError action=link_up what="They were not connected"/>
        <ActionError action=forget_account what="The account was not disconnected"/>
        <ActionError action=take_calendar what="The calendar was not added"/>

        // Three lists and a mapping, which is what the account actually is.
        //
        // The page used to be a list of links, so a calendar existed only as
        // a by-product of connecting Notion and could not be seen, made or
        // kept on its own. Here each side is managed by itself and the
        // connection between them is a third thing with its own row and its
        // own delete -- which is also what lets one calendar be filled by
        // several sources, and one source feed several calendars.
        <CalendarSection
            rows=Signal::derive(move || credentials.get().caldav)
            drop_resource=drop_resource
            new_calendar=new_calendar
        />
        <NotionSection
            rows=Signal::derive(move || credentials.get().notion)
            drop_resource=drop_resource
            broken=Signal::derive(move || credentials.get().notion_broken)
        />
        <GoogleSection
            accounts=Signal::derive(move || credentials.get().google)
            rows=Signal::derive(move || credentials.get().google_calendars)
            drop_resource=drop_resource
            forget_account=forget_account
            take_calendar=take_calendar
        />
        <SyncTable
            rows=Signal::derive(move || credentials.get().syncs)
            sources=Signal::derive(move || credentials.get().sources)
            targets=Signal::derive(move || credentials.get().targets)
            drop_sync=drop_sync
            link_up=link_up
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

/// One action's error, said where the action is.
///
/// Generic over the action's input so each of the four gets the same
/// treatment without four copies of this block drifting apart.
#[component]
fn ActionError<I>(
    action: Action<I, Result<Credentials, ServerFnError>>,
    #[prop(into)] what: String,
) -> impl IntoView
where
    I: Send + Sync + 'static,
{
    view! {
        <Show when=move || action.value().get().is_some_and(|r| r.is_err())>
            <div
                data-testid="action-error"
                class="rounded-lg bg-canvas border border-hairline p-4 mb-4 text-caption"
            >
                {
                    let what = what.clone();
                    move || {
                        action
                            .value()
                            .get()
                            .and_then(|r| r.err())
                            // `ServerFnError`'s Display prefixes every
                            // message with "error running server function:",
                            // which is true and is not for the reader --
                            // "They were not connected: error running server
                            // function: those two are already connected" is
                            // one sentence of ours wrapped around one of
                            // theirs. The prefix is stripped where it is
                            // shown rather than avoided at every call site.
                            .map(|e| {
                                let e = e.to_string();
                                let bare = e
                                    .strip_prefix("error running server function: ")
                                    .unwrap_or(&e);
                                format!("{what}: {bare}")
                            })
                            .unwrap_or_default()
                    }
                }
            </div>
        </Show>
    }
}

/// A two-step delete, worded by the caller.
///
/// Per row, not per list: confirming one must not arm the button on every
/// other one. In-page rather than `window.confirm`, which blocks the whole
/// tab and reads as a browser warning rather than as part of this page.
#[component]
fn ConfirmButton(
    #[prop(into)] label: String,
    #[prop(into)] question: String,
    #[prop(into)] confirm: String,
    #[prop(into)] testid: String,
    #[prop(into)] pending: Signal<bool>,
    on_confirm: Callback<()>,
) -> impl IntoView {
    let arming = RwSignal::new(false);
    view! {
        <Show
            when=move || !arming.get()
            fallback={
                let question = question.clone();
                let confirm = confirm.clone();
                move || {
                    let confirm = confirm.clone();
                    view! {
                        <div class="pt-1">
                            // Says what goes and what stays. "Are you sure?"
                            // asks a question the reader cannot answer.
                            <p class="text-caption text-ink mb-2">{question.clone()}</p>
                            <div class="flex flex-wrap gap-2">
                                <button
                                    type="button"
                                    data-testid="confirm-yes"
                                    disabled=move || pending.get()
                                    on:click=move |_| on_confirm.run(())
                                    // No red. `lib.rs` sets one accent and
                                    // says it is non-negotiable, so a
                                    // destructive colour would be a second
                                    // one. The weight is carried by the
                                    // wording and by making this the step
                                    // you have to arrive at.
                                    class="h-11 px-4 inline-flex items-center justify-center
                                           rounded-full border border-hairline bg-canvas
                                           text-caption text-action cursor-pointer
                                           disabled:opacity-50"
                                >
                                    {
                                        let confirm = confirm.clone();
                                        move || if pending.get() {
                                            "Working…".to_string()
                                        } else {
                                            confirm.clone()
                                        }
                                    }
                                </button>
                                <button
                                    type="button"
                                    data-testid="confirm-no"
                                    on:click=move |_| arming.set(false)
                                    class="h-11 px-4 inline-flex items-center justify-center
                                           rounded-full bg-transparent border-0 text-caption
                                           text-action cursor-pointer"
                                >
                                    "Cancel"
                                </button>
                            </div>
                        </div>
                    }
                }
            }
        >
            <button
                type="button"
                data-testid=testid.clone()
                on:click=move |_| arming.set(true)
                class="inline-flex items-center gap-1 text-caption text-action
                       bg-transparent border-0 cursor-pointer h-11 p-0"
            >
                {label.clone()}
            </button>
        </Show>
    }
}

/// The calendars on our own server.
///
/// The only one of the three where the portal owns what it is listing, and
/// the only one where "delete" destroys anything. It is also the only one
/// that can be created here: a Notion database arrives with an OAuth
/// consent and a Google calendar is made in Google.
#[component]
fn CalendarSection(
    #[prop(into)] rows: Signal<Vec<ResourceRow>>,
    drop_resource: Action<i64, Result<Credentials, ServerFnError>>,
    new_calendar: Action<String, Result<Credentials, ServerFnError>>,
) -> impl IntoView {
    let name = RwSignal::new(String::new());
    let submit = move || {
        let wanted = name.get_untracked().trim().to_string();
        if !wanted.is_empty() {
            name.set(String::new());
            new_calendar.dispatch(wanted);
        }
    };
    view! {
        <section class="mb-8" data-testid="section-caldav">
            <h3 class="text-caption font-semibold text-ink-48 mb-2">"Your calendars"</h3>
            <Show
                when=move || !rows.get().is_empty()
                fallback=|| view! {
                    <p class="text-caption text-ink-48 mb-2">
                        "No calendars yet. Make one, then connect a source to it."
                    </p>
                }
            >
                <div class="rounded-lg bg-canvas border border-hairline
                            divide-y divide-divider-soft mb-3">
                    // Keyed by everything the row draws, not by the id.
                    // `For` reuses the view of any item whose key is
                    // unchanged, so an id-only key leaves a row showing the
                    // count it had when it was first rendered -- which is
                    // how a calendar that had just been connected went on
                    // saying "Nothing syncs into this yet", and offered the
                    // confirmation worded for a calendar with no syncs.
                    <For
                        each=move || rows.get()
                        key=|r| (r.id, r.name.clone(), r.syncs)
                        let:r
                    >
                        {
                            let id = r.id;
                            let url = r.url.clone();
                            let syncs = r.syncs;
                            view! {
                                <div class="pb-2" data-testid="calendar-row">
                                    <CopyRow
                                        label=r.name.clone()
                                        value=Signal::derive(move || url.clone())
                                        testid="calendar-url"
                                    />
                                    <div class="px-4">
                                        <p class="text-caption text-ink-48">
                                            {move || match syncs {
                                                0 => "Nothing syncs into this yet.".to_string(),
                                                1 => "1 sync".to_string(),
                                                n => format!("{n} syncs"),
                                            }}
                                        </p>
                                        <ConfirmButton
                                            label="Delete calendar"
                                            testid="delete-calendar"
                                            // Names the number, because the
                                            // syncs go with it and the row
                                            // above is the only place that
                                            // said how many.
                                            question=match syncs {
                                                0 => "Delete this calendar and the events \
                                                      in it? This cannot be undone."
                                                    .to_string(),
                                                1 => "Delete this calendar and the events \
                                                      in it? Its 1 sync goes too. This \
                                                      cannot be undone."
                                                    .to_string(),
                                                n => format!(
                                                    "Delete this calendar and the events in \
                                                     it? Its {n} syncs go too. This cannot \
                                                     be undone."
                                                ),
                                            }
                                            confirm="Delete calendar"
                                            pending=Signal::derive(move || {
                                                drop_resource.pending().get()
                                            })
                                            on_confirm=Callback::new(move |()| {
                                                drop_resource.dispatch(id);
                                            })
                                        />
                                    </div>
                                </div>
                            }
                        }
                    </For>
                </div>
            </Show>
            // A calendar of its own, with nothing attached. This is what
            // makes the CalDAV side independent rather than a by-product:
            // it can exist, be subscribed to on a phone, and be given a
            // source later -- or never.
            <div class="flex flex-wrap gap-2">
                <input
                    type="text"
                    data-testid="new-calendar-name"
                    placeholder="New calendar name"
                    prop:value=move || name.get()
                    on:input=move |e| name.set(event_target_value(&e))
                    on:keydown=move |e| if e.key() == "Enter" { submit() }
                    class="flex-1 min-w-[12rem] h-11 px-4 rounded-full bg-pearl
                           border border-hairline text-body"
                />
                <PendingButton
                    pending=new_calendar.pending()
                    label="Add calendar"
                    busy="Creating"
                    testid="new-calendar"
                    class="h-11 px-5 inline-flex items-center justify-center rounded-full
                           bg-canvas border border-hairline text-action text-body
                           disabled:opacity-40 disabled:cursor-not-allowed"
                    on_click=Callback::new(move |()| submit())
                />
            </div>
        </section>
    }
}

/// The Notion databases this account has connected.
///
/// Nothing here creates one: Notion duplicates the calendar template during
/// consent, so a database arrives with a grant and never any other way.
/// "Add" is therefore a workspace, not a table.
#[component]
fn NotionSection(
    #[prop(into)] rows: Signal<Vec<ResourceRow>>,
    #[prop(into)] broken: Signal<bool>,
    drop_resource: Action<i64, Result<Credentials, ServerFnError>>,
) -> impl IntoView {
    view! {
        <section class="mb-8" data-testid="section-notion">
            <h3 class="text-caption font-semibold text-ink-48 mb-2">"Notion"</h3>
            <Show when=move || broken.get()>
                <p class="text-caption text-danger mb-2" data-testid="needs-reconnect">
                    "Notion refused a connection. Anything syncing through it has stopped."
                </p>
            </Show>
            <Show
                when=move || !rows.get().is_empty()
                fallback=|| view! {
                    <p class="text-caption text-ink-48 mb-2">
                        "No databases yet. Connecting a workspace brings one with it."
                    </p>
                }
            >
                <div class="rounded-lg bg-canvas border border-hairline
                            divide-y divide-divider-soft mb-3">
                    <For
                        each=move || rows.get()
                        key=|r| (r.id, r.name.clone(), r.detail.clone())
                        let:r
                    >
                        {
                            let id = r.id;
                            let open = r.open_url.clone();
                            let detail = r.detail.clone();
                            let db_id = r.external_id.clone();
                            view! {
                                <div class="px-4 py-3" data-testid="notion-row">
                                    <p class="text-body">{r.name.clone()}</p>
                                    <dl class="mt-1 text-caption text-ink-48
                                               grid grid-cols-[auto_1fr] gap-x-3 gap-y-0.5">
                                        <Show when={
                                            let any = !detail.is_empty();
                                            move || any
                                        }>
                                            <dt>"Workspace"</dt>
                                            <dd>{detail.clone()}</dd>
                                        </Show>
                                        <dt>"Database"</dt>
                                        // break-all: a Notion id is 36
                                        // characters and the column is capped
                                        // at 430px, so it has to be allowed
                                        // to wrap mid-string or it pushes the
                                        // page sideways.
                                        <dd class="break-all font-mono">{db_id.clone()}</dd>
                                    </dl>
                                    <div class="flex flex-wrap items-center gap-4">
                                        // Opens in Notion. `rel="external"`
                                        // is not needed -- the router only
                                        // intercepts same-origin anchors --
                                        // but target and rel are: without
                                        // `noopener` the opened page gets a
                                        // handle back to this one.
                                        <a
                                            href=open.clone()
                                            target="_blank"
                                            rel="noopener noreferrer"
                                            data-testid="open-in-notion"
                                            class="inline-flex items-center gap-1 text-caption
                                                   text-action no-underline h-11"
                                        >
                                            <span class="material-symbols-outlined text-[16px]"
                                                  aria-hidden="true">"open_in_new"</span>
                                            "Open in Notion"
                                        </a>
                                        <ConfirmButton
                                            label="Remove from portal"
                                            testid="forget-notion"
                                            // The distinction that matters.
                                            // The portal did not make this
                                            // database and will not unmake
                                            // it; a button that quietly
                                            // deleted somebody's Notion data
                                            // would be unforgivable.
                                            question="Stop managing this database here? \
                                                      Its syncs go. Nothing in Notion is \
                                                      deleted."
                                            confirm="Remove from portal"
                                            pending=Signal::derive(move || {
                                                drop_resource.pending().get()
                                            })
                                            on_confirm=Callback::new(move |()| {
                                                drop_resource.dispatch(id);
                                            })
                                        />
                                    </div>
                                </div>
                            }
                        }
                    </For>
                </div>
            </Show>
            <ServerLink
                href="/notion/connect"
                label="Connect a Notion workspace"
                testid="add-calendar"
                button=true
                class="w-full h-11 inline-flex items-center justify-center rounded-full
                       bg-canvas border border-hairline text-action text-body no-underline"
            />
        </section>
    }
}

/// The Google accounts, each with its calendars -- the ones the portal holds
/// and the ones it could.
///
/// One block per account, and everything about that account inside it. The
/// held calendars and the offered ones used to be two lists with two shapes:
/// held rows printed the raw Google calendar id, offered rows printed a name
/// and sometimes an address. Side by side in one section that reads as two
/// unrelated things.
///
/// The id was the worse half. Nobody pastes a Google calendar id anywhere --
/// unlike a CalDAV collection, which is a URL somebody really does hand to a
/// client -- and for a *primary* calendar the id is the account's own email,
/// so the row repeated the block heading directly above it. `google_api.rs`
/// says this about the id in so many words; the row printed it anyway.
///
/// So every row here is now just a name, and which account it belongs to is
/// the block it sits in.
///
/// Three states per account and not two. "Refused" is per account as well:
/// with two connected, one can be dead while the other works, and a single
/// banner would send somebody to repair a connection that is fine.
#[component]
fn GoogleSection(
    #[prop(into)] accounts: Signal<Vec<GoogleAccount>>,
    #[prop(into)] rows: Signal<Vec<ResourceRow>>,
    drop_resource: Action<i64, Result<Credentials, ServerFnError>>,
    forget_account: Action<i64, Result<Credentials, ServerFnError>>,
    take_calendar: Action<(i64, String, String), Result<Credentials, ServerFnError>>,
) -> impl IntoView {
    // One load for every account, read in each block. It is a call to Google
    // -- once per connected account -- so it stays behind its own `Suspense`
    // and nothing above it waits.
    let free = Resource::new(|| (), |_| my_google_calendars());
    view! {
        <section class="mb-8" data-testid="section-google">
            <h3 class="text-caption font-semibold text-ink-48 mb-2">"Google"</h3>

            <For each=move || accounts.get() key=|a| (a.id, a.broken) let:a>
                {
                    let id = a.id;
                    let email = a.email.clone();
                    let broken = a.broken;
                    // This account's held calendars. Matched on the address
                    // the portfolio put on the row.
                    let mine = {
                        let email = email.clone();
                        Signal::derive(move || {
                            rows.get()
                                .into_iter()
                                .filter(|r| r.detail == email)
                                .collect::<Vec<_>>()
                        })
                    };
                    view! {
                        <div class="mb-5" data-testid="google-account">
                            <p class="text-caption text-ink-48 mb-1">{email.clone()}</p>
                            <Show when=move || broken>
                                <p class="text-caption text-danger mb-2">
                                    "Google stopped accepting this account. Anything syncing "
                                    "through it has stopped."
                                </p>
                                <ServerLink
                                    href="/google/connect"
                                    label="Reconnect this account"
                                    testid="reconnect-google"
                                    class="inline-flex items-center text-caption text-action
                                           no-underline h-11"
                                />
                            </Show>

                            // One card, every calendar of this account in
                            // it, all the same shape: name on the left,
                            // what you can do with it on the right. Held
                            // and offered rows used to be a bordered list
                            // and a row of pill buttons -- two shapes for
                            // one kind of thing, in one section.
                            //
                            // Held rows render immediately and the offered
                            // ones arrive inside the `Suspense`. Putting
                            // the whole card behind it would read better
                            // for a tenth of a second and then hide
                            // calendars the database already knows about
                            // whenever Google is slow -- including the
                            // button that removes them.
                            <div class="rounded-lg bg-canvas border border-hairline
                                        divide-y divide-divider-soft mb-2">
                                <For
                                    each=move || mine.get()
                                    key=|r| (r.id, r.name.clone())
                                    let:r
                                >
                                    {
                                        let rid = r.id;
                                        view! {
                                            <div
                                                class="px-4 py-2 flex items-center
                                                       justify-between gap-3"
                                                data-testid="google-row"
                                            >
                                                <span class="flex flex-col min-w-0">
                                                    <span class="text-body truncate">
                                                        {r.name.clone()}
                                                    </span>
                                                    // What being "in the portal" is *for*.
                                                    // Without it a held calendar and one
                                                    // that is merely listed look identical
                                                    // and only the verb on the right
                                                    // differs -- which describes the
                                                    // action, not the state. Same words as
                                                    // the CalDAV section, because it is the
                                                    // same fact.
                                                    <span class="text-caption text-ink-48">
                                                        {match r.syncs {
                                                            0 => "Added · nothing syncs here \
                                                                  yet".to_string(),
                                                            1 => "Added · 1 sync".to_string(),
                                                            n => format!("Added · {n} syncs"),
                                                        }}
                                                    </span>
                                                </span>
                                                <ConfirmButton
                                                    label="Remove"
                                                    testid="forget-google"
                                                    question="Stop managing this calendar \
                                                              here? Its syncs go. Nothing \
                                                              in Google is deleted."
                                                    confirm="Remove from portal"
                                                    pending=Signal::derive(move || {
                                                        drop_resource.pending().get()
                                                    })
                                                    on_confirm=Callback::new(move |()| {
                                                        drop_resource.dispatch(rid);
                                                    })
                                                />
                                            </div>
                                        }
                                    }
                                </For>
                                {offerings(free, id, take_calendar)}
                            </div>

                            <ConfirmButton
                                label="Disconnect this account"
                                testid="forget-google-account"
                                question="Stop using this Google account? Its calendars and \
                                          their syncs go from the portal. Nothing in Google \
                                          is deleted, and the grant stays live until you \
                                          revoke it at myaccount.google.com/permissions."
                                confirm="Disconnect"
                                pending=Signal::derive(move || forget_account.pending().get())
                                on_confirm=Callback::new(move |()| {
                                    forget_account.dispatch(id);
                                })
                            />
                        </div>
                    }
                }
            </For>

            <ServerLink
                href="/google/connect"
                // Worded to read the same whether this is the first account
                // or the fourth. The button used to disappear once one was
                // connected, which is exactly the moment somebody wants to
                // add the next.
                label="Connect a Google account"
                testid="connect-google"
                button=true
                class="w-full h-11 inline-flex items-center justify-center rounded-full
                       bg-canvas border border-hairline text-action text-body no-underline"
            />
        </section>
    }
}

/// One account's calendars that the portal does not hold yet.
///
/// Adding one records it and nothing else. These rows used to be links to
/// Notion's consent screen, because the only way to make a link once was to
/// have Notion duplicate a database and pair it with the chosen calendar --
/// so clicking a calendar navigated to a different provider's permission
/// page with nothing on screen explaining why. Connecting it to something is
/// the Syncs list's job now, and needs no round trip at all.
fn offerings(
    free: Resource<Result<Vec<GoogleCalendar>, ServerFnError>>,
    connection_id: i64,
    take_calendar: Action<(i64, String, String), Result<Credentials, ServerFnError>>,
) -> impl IntoView {
    view! {
        <Suspense fallback=|| view! {
            <p class="text-caption text-ink-48 mb-2">"Loading calendars…"</p>
        }>
            {move || Suspend::new(async move {
                match free.await {
                    Err(e) => view! {
                        <p class="text-caption text-danger mb-2">
                            {format!("Could not read your calendars: {e}")}
                        </p>
                    }.into_any(),
                    Ok(all) => {
                        let mine: Vec<GoogleCalendar> = all
                            .into_iter()
                            .filter(|c| c.connection_id == connection_id)
                            .collect();
                        if mine.is_empty() {
                            // Not an error, and two different facts worth
                            // not collapsing: the portal holds every
                            // calendar of this account already, or every
                            // remaining one is read-only. Either way there
                            // is nothing to offer.
                            return view! {
                                <p class="px-4 py-2 text-caption text-ink-48">
                                    "No other calendars you can write to."
                                </p>
                            }.into_any();
                        }
                        mine.into_iter().map(|c| {
                            let (conn, id, name) = (c.connection_id, c.id, c.summary);
                            let label = name.clone();
                            let primary = c.primary;
                            view! {
                                <div
                                    class="px-4 py-2 flex items-center justify-between gap-3"
                                    data-testid="google-row"
                                >
                                    <span class="flex flex-col min-w-0">
                                        <span class="flex items-center gap-2 min-w-0">
                                            <span class="text-body truncate">{label}</span>
                                            // Google's own word for the calendar that came
                                            // with the account. Its id is the address, so
                                            // without the badge it is indistinguishable
                                            // from a secondary one somebody happened to
                                            // name after an email.
                                            <Show when=move || primary>
                                                <span class="text-caption text-ink-48 shrink-0">
                                                    "primary"
                                                </span>
                                            </Show>
                                        </span>
                                        // The other half of the pair above. "Add" says what
                                        // the button does; this says why the row is not
                                        // like the ones over it, and what adding it buys --
                                        // only a calendar the portal holds can be picked in
                                        // the Syncs list.
                                        <span class="text-caption text-ink-48">
                                            "Not added · cannot be synced yet"
                                        </span>
                                    </span>
                                    <button
                                        type="button"
                                        data-testid="pick-google-calendar"
                                        disabled=move || take_calendar.pending().get()
                                        on:click=move |_| {
                                            take_calendar
                                                .dispatch((conn, id.clone(), name.clone()));
                                        }
                                        class="shrink-0 inline-flex items-center text-caption
                                               text-action bg-transparent border-0
                                               cursor-pointer h-11 p-0 disabled:opacity-50"
                                    >
                                        "Add"
                                    </button>
                                </div>
                            }
                        }).collect_view().into_any()
                    }
                }
            })}
        </Suspense>
    }
}

/// The mapping: which source fills which calendar.
///
/// Its own section, because a sync is its own object now. Removing one takes
/// neither side with it, which is what makes "several sources into one
/// calendar" and "one source into several calendars" ordinary rather than
/// special.
///
/// The direction label is not decoration. Exactly one sync per calendar
/// carries events *back* out of it -- see `sync_pair_inbox` -- and the
/// others only push. Without saying so, a push-only sync is
/// indistinguishable from a two-way one until somebody creates an event by
/// hand and waits for it to arrive.
#[component]
fn SyncTable(
    #[prop(into)] rows: Signal<Vec<SyncRow>>,
    #[prop(into)] sources: Signal<Vec<Choice>>,
    #[prop(into)] targets: Signal<Vec<Choice>>,
    drop_sync: Action<i64, Result<Credentials, ServerFnError>>,
    link_up: Action<(i64, i64), Result<Credentials, ServerFnError>>,
) -> impl IntoView {
    let source = RwSignal::new(0i64);
    let target = RwSignal::new(0i64);
    view! {
        <section class="mb-8" data-testid="section-syncs">
            <h3 class="text-caption font-semibold text-ink-48 mb-2">"Syncs"</h3>
            <Show
                when=move || !rows.get().is_empty()
                fallback=|| view! {
                    <p class="text-caption text-ink-48 mb-2">
                        "Nothing is connected yet."
                    </p>
                }
            >
                <div class="rounded-lg bg-canvas border border-hairline
                            divide-y divide-divider-soft mb-3">
                    <For
                        each=move || rows.get()
                        key=|r| (r.id, r.receives_new)
                        let:r
                    >
                        {
                            let id = r.id;
                            view! {
                                <div class="px-4 py-3" data-testid="sync-row">
                                    <p class="text-body">
                                        {r.source.clone()}
                                        <span class="text-ink-48">" → "</span>
                                        {r.target.clone()}
                                    </p>
                                    <p class=move || if r.receives_new {
                                        "text-caption text-ink-48"
                                    } else {
                                        "text-caption text-danger"
                                    }>
                                        {if r.receives_new {
                                            "Two-way. Events made in the calendar come back \
                                             to the source."
                                        } else {
                                            // Not a lesser mode -- not running.
                                            // The bridge keys its state by the
                                            // calendar, so a second source on one
                                            // calendar would share a cursor and
                                            // copy the first one's events back.
                                            // Recorded and inert beats recorded
                                            // and corrupting, and saying which is
                                            // the only thing that stops somebody
                                            // waiting for it.
                                            "Not running yet. This calendar is already \
                                             filled by another source, and the bridge \
                                             carries one per calendar."
                                        }}
                                    </p>
                                    <ConfirmButton
                                        label="Remove sync"
                                        testid="remove-sync"
                                        question="Stop syncing these two? Both of them stay \
                                                  exactly as they are."
                                        confirm="Remove sync"
                                        pending=Signal::derive(move || drop_sync.pending().get())
                                        on_confirm=Callback::new(move |()| {
                                            drop_sync.dispatch(id);
                                        })
                                    />
                                </div>
                            }
                        }
                    </For>
                </div>
            </Show>

            <Show when=move || !sources.get().is_empty() && !targets.get().is_empty()>
                <div class="flex flex-wrap items-center gap-2">
                    <select
                        data-testid="sync-source"
                        on:change=move |e| {
                            source.set(event_target_value(&e).parse().unwrap_or(0))
                        }
                        class="flex-1 min-w-[10rem] h-11 px-3 rounded-full bg-pearl
                               border border-hairline text-body"
                    >
                        <option value="0">"Choose a source"</option>
                        <For each=move || sources.get() key=|c| c.id let:c>
                            <option value=c.id.to_string()>{c.label.clone()}</option>
                        </For>
                    </select>
                    <span aria-hidden="true" class="text-ink-48">"→"</span>
                    <select
                        data-testid="sync-target"
                        on:change=move |e| {
                            target.set(event_target_value(&e).parse().unwrap_or(0))
                        }
                        class="flex-1 min-w-[10rem] h-11 px-3 rounded-full bg-pearl
                               border border-hairline text-body"
                    >
                        <option value="0">"Choose a calendar"</option>
                        <For each=move || targets.get() key=|c| c.id let:c>
                            <option value=c.id.to_string()>{c.label.clone()}</option>
                        </For>
                    </select>
                    // Disabled until both are chosen, rather than silently
                    // doing nothing on click. The guard inside stays as
                    // well -- the disabled state is what the person sees,
                    // the check is what makes a stale signal harmless.
                    <PendingButton
                        pending=link_up.pending()
                        disabled=Signal::derive(move || source.get() == 0 || target.get() == 0)
                        label="Connect"
                        busy="Connecting"
                        testid="connect-sync"
                        class="h-11 px-5 inline-flex items-center justify-center rounded-full
                               bg-canvas border border-hairline text-action text-body
                               disabled:opacity-40 disabled:cursor-not-allowed"
                        on_click=Callback::new(move |()| {
                            let (s, t) = (source.get_untracked(), target.get_untracked());
                            if s != 0 && t != 0 {
                                link_up.dispatch((s, t));
                            }
                        })
                    />
                </div>
                // Said once, here, rather than discovered later. The bridge
                // carries Notion out of a database and into a calendar; it
                // has no adapter that reads one calendar and writes another,
                // so a Google-to-calendar row would sit in this table
                // looking connected while nothing moved.
                <p class="mt-2 text-fine text-ink-48">
                    "Two limits worth knowing before you connect: a Google calendar as the "
                    "source is not carried yet, and a calendar that already has a source "
                    "will record a second one without running it."
                </p>
            </Show>
        </section>
    }
}
