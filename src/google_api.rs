//! Reading a Google account's calendar list, for the picker.
//!
//! The portal refreshes its own access token rather than storing one. The
//! bridge does the same and for the same reason: an access token lasts an
//! hour, so a stored one is wrong more often than right, and it would be a
//! second place to invalidate when a grant is revoked. The cost is one extra
//! request on a page nobody loads in a loop.
//!
//! Listing needs `calendar.calendarlist.readonly`. That is not a guess:
//! `calendarList` answered 403 to a token carrying only `calendar.events`
//! while the events endpoint answered 200 with the same token. The connect
//! flow asks for both. The extra scope is sensitive, which is the free
//! verification tier, so it costs a line in the consent screen and nothing
//! else -- and the alternative, making somebody type a calendar id, is a
//! worse page for the same permission.

use serde::Deserialize;

const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const CALENDAR_LIST: &str = "https://www.googleapis.com/calendar/v3/users/me/calendarList";

#[derive(Debug, Clone, PartialEq)]
pub struct Calendar {
    pub id: String,
    pub summary: String,
    /// Whether Google calls this the account's primary calendar. Shown first
    /// and labelled, because "which of these is my actual calendar" is the
    /// question a list of ids cannot answer.
    pub primary: bool,
    /// Whether the grant can write here. A read-only calendar in the list is
    /// worse than one absent: picking it would produce a link that fails on
    /// its first write, long after the choice was made.
    pub writable: bool,
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
}

#[derive(Deserialize)]
struct ListResponse {
    #[serde(default)]
    items: Vec<ListItem>,
}

#[derive(Deserialize)]
struct ListItem {
    id: String,
    #[serde(default)]
    summary: Option<String>,
    #[serde(default)]
    primary: Option<bool>,
    #[serde(default)]
    #[serde(rename = "accessRole")]
    access_role: Option<String>,
}

/// Mints an access token from the stored refresh token.
///
/// `invalid_grant` is named in the error rather than folded into a generic
/// failure, so the caller can tell "this person revoked us" from "Google is
/// having a moment" -- the first is a repair the user has to make and the
/// second is worth retrying.
pub async fn access_token(
    refresh_token: &str,
    client_id: &str,
    client_secret: &str,
) -> Result<String, String> {
    let http = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .map_err(|e| e.to_string())?;
    let res = http
        .post(TOKEN_URL)
        .form(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
            ("client_id", client_id),
            ("client_secret", client_secret),
        ])
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let status = res.status();
    let body = res.text().await.map_err(|e| e.to_string())?;
    if !status.is_success() {
        if body.contains("invalid_grant") {
            return Err("invalid_grant".into());
        }
        return Err(format!("token refresh: HTTP {status}"));
    }
    Ok(serde_json::from_str::<TokenResponse>(&body)
        .map_err(|e| format!("token response: {e}"))?
        .access_token)
}

/// The calendars this grant can write events into.
///
/// Read-only entries are dropped rather than shown greyed out. A picker that
/// offers a choice which cannot work is a worse page than one that offers
/// fewer: the failure would arrive at the first sync, with nothing on screen
/// connecting it back to the moment of choosing.
///
/// `owner` and `writer` are the two roles that permit writing events;
/// `reader` and `freeBusyReader` do not. An absent role is treated as not
/// writable -- guessing the generous way here is how an unusable calendar
/// reaches the list.
pub async fn calendars(access_token: &str) -> Result<Vec<Calendar>, String> {
    let http = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .map_err(|e| e.to_string())?;
    let res = http
        .get(CALENDAR_LIST)
        .bearer_auth(access_token)
        .query(&[("minAccessRole", "writer"), ("maxResults", "250")])
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let status = res.status();
    let body = res.text().await.map_err(|e| e.to_string())?;
    if !status.is_success() {
        return Err(format!("calendarList: HTTP {status}: {body}"));
    }
    parse_calendars(&body)
}

/// Split from the request so the shapes Google returns can be tested without
/// a network: the mapping from `accessRole` to "can this be picked" is the
/// part that is wrong silently.
fn parse_calendars(body: &str) -> Result<Vec<Calendar>, String> {
    let list: ListResponse =
        serde_json::from_str(body).map_err(|e| format!("calendarList: {e}"))?;
    let mut out: Vec<Calendar> = list
        .items
        .into_iter()
        .map(|i| {
            let writable = matches!(i.access_role.as_deref(), Some("owner") | Some("writer"));
            Calendar {
                summary: i.summary.unwrap_or_else(|| i.id.clone()),
                id: i.id,
                primary: i.primary.unwrap_or(false),
                writable,
            }
        })
        .filter(|c| c.writable)
        .collect();
    // Primary first, then by name. Google returns them in no order anybody
    // can predict, and the one somebody wants is almost always the first one.
    out.sort_by(|a, b| b.primary.cmp(&a.primary).then(a.summary.cmp(&b.summary)));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const BODY: &str = r#"{"items":[
        {"id":"z@group.calendar.google.com","summary":"Zebra","accessRole":"writer"},
        {"id":"me@gmail.com","summary":"Me","primary":true,"accessRole":"owner"},
        {"id":"a@group.calendar.google.com","summary":"Alpha","accessRole":"writer"},
        {"id":"ro@group.calendar.google.com","summary":"Holidays","accessRole":"reader"},
        {"id":"fb@group.calendar.google.com","summary":"Busy","accessRole":"freeBusyReader"},
        {"id":"unknown@group.calendar.google.com","summary":"Odd"}
    ]}"#;

    #[test]
    fn only_writable_calendars_can_be_picked() {
        let cs = parse_calendars(BODY).unwrap();
        let ids: Vec<&str> = cs.iter().map(|c| c.id.as_str()).collect();
        assert!(!ids.contains(&"ro@group.calendar.google.com"), "{ids:?}");
        assert!(!ids.contains(&"fb@group.calendar.google.com"), "{ids:?}");
    }

    #[test]
    fn a_calendar_with_no_role_is_not_assumed_writable() {
        // Guessing generously here is how a calendar that cannot be written
        // reaches the picker, and the failure then arrives at the first sync
        // with nothing on screen tying it back to this choice.
        let cs = parse_calendars(BODY).unwrap();
        assert!(!cs.iter().any(|c| c.id.starts_with("unknown@")));
    }

    #[test]
    fn the_primary_calendar_comes_first_then_names() {
        let cs = parse_calendars(BODY).unwrap();
        assert_eq!(cs[0].id, "me@gmail.com");
        assert!(cs[0].primary);
        assert_eq!(cs[1].summary, "Alpha");
        assert_eq!(cs[2].summary, "Zebra");
    }

    #[test]
    fn a_calendar_without_a_name_falls_back_to_its_id() {
        // Rather than an empty row somebody cannot tell from another empty
        // row.
        let cs = parse_calendars(r#"{"items":[{"id":"x@g.com","accessRole":"owner"}]}"#).unwrap();
        assert_eq!(cs[0].summary, "x@g.com");
    }

    #[test]
    fn an_empty_list_is_not_an_error() {
        assert!(parse_calendars(r#"{}"#).unwrap().is_empty());
    }
}
