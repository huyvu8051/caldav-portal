//! Google's OAuth, which differs from both neighbours in ways that fail
//! quietly if they are got wrong.
//!
//! - **`access_type=offline` is not optional.** Without it Google returns an
//!   access token and no refresh token. The connect appears to succeed, the
//!   first sync works, and an hour later the link stops with nothing to
//!   refresh from.
//! - **`prompt=consent` is not optional either, and this is the subtler
//!   one.** Google issues a refresh token only the *first* time a person
//!   approves an app. Reconnecting without forcing the consent screen
//!   returns a grant with `refresh_token` absent -- so the repair flow, the
//!   one somebody reaches for precisely because their connection is broken,
//!   would store an empty token and leave it broken. `prompt=consent` makes
//!   every approval issue one.
//! - **Form-encoded token exchange**, not JSON, and the client secret goes in
//!   the body rather than in a Basic header.
//!
//! `openid` and `email` ride along with the calendar scope. They are
//! non-sensitive, so they cost nothing at verification, and they are what
//! answers "which Google account is this" -- without that, reconnecting a
//! second account would look like the same one and overwrite it.

use serde::Deserialize;

const AUTHORIZE: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const TOKEN: &str = "https://oauth2.googleapis.com/token";
const USERINFO: &str = "https://www.googleapis.com/oauth2/v3/userinfo";

/// What the bridge needs, what the picker needs, plus the two that name the
/// account.
///
/// `calendar.events` rather than `calendar`: it is sensitive, which is the
/// free verification tier, while `calendar` is restricted and drags in a paid
/// security assessment. `calendar.app.created` sounds narrower still and is
/// also restricted -- see `notion/calendar-sync.md` in market-research.
///
/// `calendar.calendarlist.readonly` is here because `calendar.events` does
/// not grant it: `calendarList` answered 403 to a token carrying only the
/// events scope, while the events endpoint answered 200 with that same
/// token. Measured, not assumed. It is also sensitive, so the picker costs a
/// line on the consent screen rather than a tier of review.
const SCOPES: &str = "openid email \
https://www.googleapis.com/auth/calendar.events \
https://www.googleapis.com/auth/calendar.calendarlist.readonly";

#[derive(Clone)]
pub struct GoogleOauth {
    pub client_id: String,
    client_secret: String,
    pub redirect_uri: String,
    http: reqwest::Client,
}

#[derive(Debug, Deserialize)]
pub struct Grant {
    pub access_token: String,
    /// Absent whenever `prompt=consent` was not sent and the person had
    /// already approved. Treated as a failure rather than stored empty: a
    /// connection without one cannot outlive the hour.
    #[serde(default)]
    pub refresh_token: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct Who {
    pub sub: String,
    #[serde(default)]
    pub email: Option<String>,
}

impl GoogleOauth {
    pub fn new(client_id: String, client_secret: String, redirect_uri: String) -> Self {
        GoogleOauth {
            client_id,
            client_secret,
            redirect_uri,
            http: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(15))
                .build()
                .expect("reqwest client builds"),
        }
    }

    /// The client secret, for the one caller that has to refresh outside
    /// this type: the portal mints an access token to list calendars.
    ///
    /// Named rather than made `pub`, so the field stays unreachable by
    /// accident and every use of it is one that had to say so.
    pub fn refresh_secret(&self) -> &str {
        &self.client_secret
    }

    pub fn authorize_url(&self, state: &str) -> String {
        let q = [
            ("client_id", self.client_id.as_str()),
            ("response_type", "code"),
            ("redirect_uri", self.redirect_uri.as_str()),
            ("scope", SCOPES),
            ("access_type", "offline"),
            ("prompt", "consent"),
            ("include_granted_scopes", "true"),
            ("state", state),
        ];
        let query: Vec<String> = q
            .iter()
            .map(|(k, v)| format!("{k}={}", crate::notion_oauth::urlencode(v)))
            .collect();
        format!("{AUTHORIZE}?{}", query.join("&"))
    }

    pub async fn exchange(&self, code: &str) -> Result<Grant, String> {
        let res = self
            .http
            .post(TOKEN)
            .form(&[
                ("grant_type", "authorization_code"),
                ("code", code),
                ("client_id", self.client_id.as_str()),
                ("client_secret", self.client_secret.as_str()),
                ("redirect_uri", self.redirect_uri.as_str()),
            ])
            .send()
            .await
            .map_err(|e| e.to_string())?;

        let status = res.status();
        let body = res.text().await.map_err(|e| e.to_string())?;
        if !status.is_success() {
            // The body carries Google's own error code, which is what
            // separates "the user cancelled" from "redirect_uri_mismatch" --
            // and the second is a configuration error that would otherwise
            // look like the first.
            return Err(format!("token exchange: HTTP {status}: {body}"));
        }
        serde_json::from_str::<Grant>(&body).map_err(|e| format!("token response: {e}"))
    }

    /// Which Google account approved this.
    ///
    /// The userinfo endpoint rather than decoding the `id_token`: the answer
    /// is the same and this needs no JWT parsing, no base64 of something that
    /// looks like a credential, and no judgement call about verifying a
    /// signature on a document that arrived over TLS from the issuer itself.
    pub async fn whoami(&self, access_token: &str) -> Result<Who, String> {
        let res = self
            .http
            .get(USERINFO)
            .bearer_auth(access_token)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        let status = res.status();
        let body = res.text().await.map_err(|e| e.to_string())?;
        if !status.is_success() {
            return Err(format!("userinfo: HTTP {status}: {body}"));
        }
        serde_json::from_str::<Who>(&body).map_err(|e| format!("userinfo: {e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn o() -> GoogleOauth {
        GoogleOauth::new("cid".into(), "sup3rs3cret".into(), "http://x/cb".into())
    }

    #[test]
    fn the_authorize_url_asks_for_a_refresh_token_and_forces_consent() {
        let url = o().authorize_url("st");
        // Without offline there is no refresh token at all; without consent
        // there is none on a *re*-connect, which is the flow somebody reaches
        // for because their link is already broken.
        assert!(url.contains("access_type=offline"), "{url}");
        assert!(url.contains("prompt=consent"), "{url}");
        assert!(url.contains("state=st"), "{url}");
    }

    #[test]
    fn the_scopes_stay_on_the_free_verification_tier() {
        let url = o().authorize_url("st");
        assert!(url.contains("calendar.events"), "{url}");
        // `calendar` and `calendar.app.created` are both restricted, which
        // means a paid CASA assessment. Reaching for either by accident would
        // not fail here -- it would fail months later, at verification.
        assert!(!url.contains("auth%2Fcalendar&"), "{url}");
        assert!(!url.contains("calendar.app.created"), "{url}");
    }

    #[test]
    fn the_client_secret_never_reaches_the_url() {
        assert!(!o().authorize_url("st").contains("sup3rs3cret"));
    }

    #[test]
    fn the_redirect_uri_is_encoded() {
        let o = GoogleOauth::new("cid".into(), "s".into(), "http://a:1/b?c=d".into());
        let url = o.authorize_url("st");
        assert!(
            url.contains("redirect_uri=http%3A%2F%2Fa%3A1%2Fb%3Fc%3Dd"),
            "{url}"
        );
        // A raw `?` would start a second query string and Google would read
        // what follows as its own parameters.
        assert_eq!(url.matches('?').count(), 1, "{url}");
    }

    #[test]
    fn a_grant_without_a_refresh_token_parses_as_absent_rather_than_empty() {
        // The shape Google returns when consent was not forced. It has to be
        // distinguishable from a real one, because storing "" would produce a
        // connection that works for an hour and then cannot be repaired
        // except by disconnecting first.
        let g: Grant = serde_json::from_str(r#"{"access_token":"ya29.x"}"#).unwrap();
        assert!(g.refresh_token.is_none());
        let g: Grant =
            serde_json::from_str(r#"{"access_token":"ya29.x","refresh_token":"1//y"}"#).unwrap();
        assert_eq!(g.refresh_token.as_deref(), Some("1//y"));
    }
}
