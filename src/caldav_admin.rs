//! Client for caldav-rs's provisioning listener.
//!
//! Two calls, matching the two routes that exist there. The endpoint is on a
//! port the Ingress does not route, so this URL is always an in-cluster one
//! (or, in development, loopback).

#[derive(Clone)]
pub struct CaldavAdmin {
    base: String,
    token: String,
    http: reqwest::Client,
}

#[derive(Debug)]
pub enum Error {
    /// The username is taken. Distinguished from every other failure because
    /// it is the one the caller can do something about.
    Conflict,
    NotFound,
    Other(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Conflict => write!(f, "username already taken"),
            Error::NotFound => write!(f, "no such principal"),
            Error::Other(s) => write!(f, "{s}"),
        }
    }
}

impl CaldavAdmin {
    pub fn new(base: &str, token: &str) -> Self {
        CaldavAdmin {
            base: base.trim_end_matches('/').to_string(),
            token: token.to_string(),
            // A provisioning call that hangs would hang the sign-in page with
            // it; the portal would rather show an error than a spinner that
            // never resolves.
            http: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(10))
                .build()
                .expect("reqwest client builds"),
        }
    }

    pub async fn create_principal(
        &self,
        username: &str,
        password: &str,
        display_name: &str,
    ) -> Result<(), Error> {
        let res = self
            .http
            .post(format!("{}/admin/principals", self.base))
            .bearer_auth(&self.token)
            .json(&serde_json::json!({
                "username": username,
                "password": password,
                "display_name": display_name,
            }))
            .send()
            .await
            .map_err(|e| Error::Other(e.to_string()))?;
        match res.status().as_u16() {
            201 => Ok(()),
            409 => Err(Error::Conflict),
            s => Err(Error::Other(format!("create_principal: HTTP {s}"))),
        }
    }

    pub async fn set_password(&self, username: &str, password: &str) -> Result<(), Error> {
        let res = self
            .http
            .post(format!(
                "{}/admin/principals/{username}/password",
                self.base
            ))
            .bearer_auth(&self.token)
            .json(&serde_json::json!({ "password": password }))
            .send()
            .await
            .map_err(|e| Error::Other(e.to_string()))?;
        match res.status().as_u16() {
            204 => Ok(()),
            404 => Err(Error::NotFound),
            s => Err(Error::Other(format!("set_password: HTTP {s}"))),
        }
    }

    /// How many calendars and events this principal has.
    ///
    /// `Ok(None)` for a principal caldav-rs has never heard of, which is not
    /// an error: an account that signed in but has not opened `/me` yet has
    /// no CalDAV identity, and asking what it is using is answered by
    /// "nothing" rather than by a failure. Returning `NotFound` here would
    /// make every caller handle a case that is simply zero.
    pub async fn usage(&self, username: &str) -> Result<Option<(i64, i64)>, Error> {
        #[derive(serde::Deserialize)]
        struct Body {
            calendars: i64,
            objects: i64,
        }
        let res = self
            .http
            .get(format!("{}/admin/principals/{username}/usage", self.base))
            .bearer_auth(&self.token)
            .send()
            .await
            .map_err(|e| Error::Other(e.to_string()))?;
        match res.status().as_u16() {
            200 => res
                .json::<Body>()
                .await
                .map(|b| Some((b.calendars, b.objects)))
                .map_err(|e| Error::Other(format!("usage: bad body: {e}"))),
            404 => Ok(None),
            s => Err(Error::Other(format!("usage: HTTP {s}"))),
        }
    }

    /// Read the password back.
    ///
    /// caldav-rs is the only place it is stored; the portal keeps none of its
    /// own, so `/me` and the MKCALENDAR path both come through here. That is
    /// the trade the single copy bought: no drift, at the cost of a network
    /// call on a page that used to read a local column.
    ///
    /// The value is never logged, and the error paths deliberately carry only
    /// the status -- a failure here is the one place a stray `{:?}` would put
    /// every user's password into the log.
    pub async fn password(&self, username: &str) -> Result<String, Error> {
        #[derive(serde::Deserialize)]
        struct Body {
            password: String,
        }
        let res = self
            .http
            .get(format!(
                "{}/admin/principals/{username}/password",
                self.base
            ))
            .bearer_auth(&self.token)
            .send()
            .await
            .map_err(|e| Error::Other(e.to_string()))?;
        match res.status().as_u16() {
            200 => res
                .json::<Body>()
                .await
                .map(|b| b.password)
                .map_err(|e| Error::Other(format!("password: bad body: {e}"))),
            404 => Err(Error::NotFound),
            s => Err(Error::Other(format!("password: HTTP {s}"))),
        }
    }
}
