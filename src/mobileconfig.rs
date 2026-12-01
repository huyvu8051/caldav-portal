//! An Apple configuration profile that adds the CalDAV account in one tap.
//!
//! Adapted from `notion-ical-sync`, with four deliberate differences. Each
//! one is a thing that is wrong *here* rather than a tidy-up:
//!
//! - **No token in the URL.** The old app kept a `mobileconfig_token` column
//!   and served the profile to anyone holding it: a long-lived bearer secret
//!   living in an address bar, in history and in any log that records a
//!   path. The portal already has a session cookie, so the route is simply
//!   authenticated and there is no second credential to leak or revoke.
//! - **The host comes from config, not the `Host` header.** That app served
//!   CalDAV from its own origin so the two agreed. Here they are different
//!   machines -- the portal is notion-caldav-portal.opendiy.vn and CalDAV is
//!   caldav.opendiy.vn -- and reading the request's Host would write the
//!   portal's name into the profile and produce an account that cannot
//!   connect.
//! - **Port and TLS are parsed, not assumed.** `443` and `true` were
//!   hardcoded. Locally CalDAV is on another port, so a hardcoded profile is
//!   one that can only be tested in production.
//! - **Everything interpolated is XML-escaped.** The original formats the
//!   password and username straight into the plist. Our generated passwords
//!   use a safe alphabet, but a username is not checked for `&` by caldav-rs
//!   -- it refuses `/` and `%` only -- and one `&` makes the profile
//!   malformed, which iOS reports as an unreadable profile rather than as a
//!   bad character.

/// Host, port and whether to use TLS, from the public CalDAV URL.
///
/// `None` when the URL has no host: a profile naming an empty server is one
/// iOS accepts and then fails to use, which is worse than no button.
pub fn endpoint(caldav_public_url: &str) -> Option<(String, u16, bool)> {
    let (scheme, rest) = caldav_public_url.split_once("://")?;
    let tls = match scheme {
        "https" => true,
        "http" => false,
        _ => return None,
    };
    // Drop any path: `CalDAVHostName` is a host, and a value with a slash in
    // it is one iOS silently refuses to connect to.
    let authority = rest.split('/').next().unwrap_or_default();
    if authority.is_empty() {
        return None;
    }
    Some(match authority.rsplit_once(':') {
        Some((host, port)) => (host.to_string(), port.parse().ok()?, tls),
        None => (authority.to_string(), if tls { 443 } else { 80 }, tls),
    })
}

/// A v4-shaped UUID from the OS random source.
///
/// Not the `uuid` crate: the portal does not depend on it, and this needs
/// exactly one thing from it. Fresh per download, which is what Apple's
/// documentation asks for -- the *stable* identity of a profile is its
/// `PayloadIdentifier`, not this.
fn random_uuid() -> String {
    let h = crate::oidc::random_token();
    format!(
        "{}-{}-4{}-a{}-{}",
        &h[0..8],
        &h[8..12],
        &h[13..16],
        &h[17..20],
        &h[20..32]
    )
    .to_uppercase()
}

/// XML text escaping. `"` and `'` matter only inside attributes and every
/// value here is element text, but they cost nothing and leaving them out is
/// the kind of distinction that stops being true after one edit.
fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// The profile itself.
///
/// `PayloadIdentifier` is stable per username rather than random: iOS keys
/// installed profiles on it, so a stable value means reinstalling replaces
/// the account instead of adding a second one beside it. The UUIDs are
/// random per download, which is what Apple's own documentation asks for.
pub fn build(caldav_public_url: &str, username: &str, password: &str) -> Option<String> {
    let (host, port, tls) = endpoint(caldav_public_url)?;
    let (host, user, pass) = (esc(&host), esc(username), esc(password));
    let ssl = if tls { "<true/>" } else { "<false/>" };
    Some(format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>PayloadContent</key>
    <array>
        <dict>
            <key>CalDAVAccountDescription</key>
            <string>NotionCal</string>
            <key>CalDAVHostName</key>
            <string>{host}</string>
            <key>CalDAVPassword</key>
            <string>{pass}</string>
            <key>CalDAVPort</key>
            <integer>{port}</integer>
            <key>CalDAVUseSSL</key>
            {ssl}
            <key>CalDAVUsername</key>
            <string>{user}</string>
            <key>PayloadDescription</key>
            <string>Adds a two-way CalDAV account for NotionCal.</string>
            <key>PayloadDisplayName</key>
            <string>NotionCal CalDAV Account</string>
            <key>PayloadIdentifier</key>
            <string>vn.opendiy.notion-caldav-portal.caldav.{user}</string>
            <key>PayloadType</key>
            <string>com.apple.caldav.account</string>
            <key>PayloadUUID</key>
            <string>{account_uuid}</string>
            <key>PayloadVersion</key>
            <integer>1</integer>
        </dict>
    </array>
    <key>PayloadDisplayName</key>
    <string>NotionCal</string>
    <key>PayloadDescription</key>
    <string>Connects this device to your NotionCal calendars.</string>
    <key>PayloadIdentifier</key>
    <string>vn.opendiy.notion-caldav-portal.profile.{user}</string>
    <key>PayloadRemovalDisallowed</key>
    <false/>
    <key>PayloadType</key>
    <string>Configuration</string>
    <key>PayloadUUID</key>
    <string>{profile_uuid}</string>
    <key>PayloadVersion</key>
    <integer>1</integer>
</dict>
</plist>
"#,
        account_uuid = random_uuid(),
        profile_uuid = random_uuid(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn https_without_a_port_is_443() {
        assert_eq!(
            endpoint("https://caldav.opendiy.vn"),
            Some(("caldav.opendiy.vn".into(), 443, true))
        );
    }

    #[test]
    fn a_port_is_taken_from_the_url() {
        // The local case. Hardcoding 443, as the original did, makes a
        // profile that can only be tested in production.
        assert_eq!(
            endpoint("https://macbook-pro.tail4e358c.ts.net:8443"),
            Some(("macbook-pro.tail4e358c.ts.net".into(), 8443, true))
        );
        assert_eq!(
            endpoint("http://localhost:8099"),
            Some(("localhost".into(), 8099, false))
        );
    }

    #[test]
    fn a_path_is_not_part_of_the_host() {
        // CalDAVHostName is a host. A slash in it is something iOS accepts
        // and then cannot connect with.
        assert_eq!(
            endpoint("https://caldav.opendiy.vn/dav/"),
            Some(("caldav.opendiy.vn".into(), 443, true))
        );
    }

    #[test]
    fn anything_that_is_not_an_http_url_is_refused() {
        for url in ["", "caldav.opendiy.vn", "ftp://x.example", "https://"] {
            assert_eq!(endpoint(url), None, "{url}");
        }
    }

    #[test]
    fn a_username_with_an_ampersand_does_not_break_the_plist() {
        // caldav-rs refuses `/` and `%` in a username, not `&`. Unescaped,
        // one of these makes the profile malformed, and iOS reports that as
        // an unreadable profile rather than as a bad character.
        let got = build("https://c.example", "a&b", "p<w>d").unwrap();
        assert!(got.contains("<string>a&amp;b</string>"), "{got}");
        assert!(got.contains("<string>p&lt;w&gt;d</string>"), "{got}");
        assert!(!got.contains("<string>a&b</string>"));
    }

    #[test]
    fn the_identifier_is_stable_so_reinstalling_replaces() {
        // iOS keys installed profiles on PayloadIdentifier. Random there and
        // a second install adds an account beside the first instead of
        // replacing it.
        let a = build("https://c.example", "u11", "x").unwrap();
        let b = build("https://c.example", "u11", "x").unwrap();
        let id = "<string>vn.opendiy.notion-caldav-portal.profile.u11</string>";
        assert!(a.contains(id) && b.contains(id));
        // ...while the UUIDs are fresh per download, as Apple asks.
        assert_ne!(a, b);
    }

    #[test]
    fn no_endpoint_means_no_profile() {
        assert!(build("not-a-url", "u11", "x").is_none());
    }
}
