//! What the handlers and server functions need, in one place.

use crate::caldav_admin::CaldavAdmin;
use crate::db::Db;
use crate::google_oauth::GoogleOauth;
use crate::notion_oauth::NotionOauth;
use crate::oidc::Oidc;
use crate::paddle::Paddle;

#[derive(Clone)]
pub struct ServerState {
    pub db: Db,
    pub oidc: Oidc,
    pub caldav: CaldavAdmin,
    pub notion: NotionOauth,
    /// `None` when GOOGLE_* is unset: the portal runs without the Google
    /// destination rather than half-configured, the same shape as `paddle`.
    pub google: Option<GoogleOauth>,
    /// The CalDAV URL shown to a person to type into their phone. Not derived
    /// from the admin URL: that one points at a port on a loopback or cluster
    /// address, and is never reachable from a phone.
    pub caldav_public_url: String,
    /// CalDAV origin used by server-side requests (`/mcp`). Defaults to
    /// `caldav_public_url` unless `CALDAV_INTERNAL_URL` is set.
    pub caldav_internal_url: String,
    /// The web calendar to hand somebody over to, if one is deployed.
    ///
    /// `None` and the button does not appear -- the same shape as the Paddle
    /// config: a half-wired feature that renders a link to nowhere is worse
    /// than one that is absent.
    pub webcaldav_url: Option<String>,
    /// Whether to mark the session cookie `Secure`. False over plain HTTP in
    /// development, where marking it would have the browser drop it and the
    /// login would silently never stick.
    /// This portal's own externally reachable origin. Keycloak sends the
    /// browser here after ending the session, and it has to match one of the
    /// client's registered post-logout redirect URIs exactly.
    pub base_url: String,
    pub secure_cookies: bool,
    /// `None` when PADDLE_* is unset: the portal runs without billing rather
    /// than half-configured.
    pub paddle: Option<Paddle>,
}
