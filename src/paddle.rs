//! Paddle: config, checkout, webhook.
//!
//! Environment comes from the API key prefix (`pdl_sdbx_` -> sandbox), as in
//! the old app. The key names its own environment, so a sandbox key cannot be
//! pointed at production or the reverse.
//!
//! Unset `PADDLE_*` means no config and no routes — the portal runs without
//! billing rather than half-configured.

use hmac::{Hmac, Mac};
use sha2::Sha256;

type HmacSha256 = Hmac<Sha256>;

#[derive(Clone)]
pub struct Paddle {
    pub api_key: String,
    pub webhook_secret: String,
    /// Checkout line item, and the filter on incoming webhooks.
    pub price_id: String,
    /// Public token for Paddle.js.
    pub client_token: String,
    pub api_base: &'static str,
}

impl Paddle {
    pub fn from_env() -> Option<Self> {
        let api_key = std::env::var("PADDLE_API_KEY").ok()?;
        let webhook_secret = std::env::var("PADDLE_WEBHOOK_SECRET").ok()?;
        let price_id = std::env::var("PADDLE_PRICE_ID").ok()?;
        let client_token = std::env::var("PADDLE_CLIENT_TOKEN").ok()?;
        let sandbox = api_key.starts_with("pdl_sdbx_");
        let api_base = if sandbox {
            "https://sandbox-api.paddle.com"
        } else {
            "https://api.paddle.com"
        };
        // Logged loudly: "which environment is this talking to" must never be
        // a question answered by reading a secret.
        if sandbox {
            tracing::warn!("Paddle is in SANDBOX: no real money moves");
        } else {
            tracing::warn!("Paddle is in PRODUCTION: charges are real");
        }
        Some(Self {
            api_key,
            webhook_secret,
            price_id,
            client_token,
            api_base,
        })
    }

    pub fn is_sandbox(&self) -> bool {
        self.api_base.contains("sandbox")
    }
}

/// Paddle signs `{timestamp}:{raw_body}` — colon-joined, unlike Stripe's dot.
/// Header is `ts=...;h1=...`.
///
/// Takes the raw bytes: verifying a re-serialised body fails on any key
/// reordering or whitespace change, and the failure looks like a wrong secret.
pub fn verify_signature(secret: &str, header: &str, body: &[u8]) -> bool {
    let (mut ts, mut sig) = (None, None);
    for part in header.split(';') {
        if let Some(v) = part.strip_prefix("ts=") {
            ts = Some(v);
        } else if let Some(v) = part.strip_prefix("h1=") {
            sig = Some(v);
        }
    }
    let (Some(ts), Some(sig)) = (ts, sig) else {
        return false;
    };
    let Some(expected) = hex_decode(sig) else {
        return false;
    };
    let Ok(mut mac) = HmacSha256::new_from_slice(secret.as_bytes()) else {
        return false;
    };
    mac.update(&[ts.as_bytes(), b":", body].concat());
    mac.verify_slice(&expected).is_ok()
}

fn hex_decode(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok())
        .collect()
}

/// Whether this event concerns our price.
///
/// The old app skips this check, so with two products on one Paddle account a
/// customer subscribed to both has one customer id and either app's events
/// update the other's status. Events carrying no items — `transaction.*`
/// without line items — are not ours to act on either.
pub fn is_ours(data: &serde_json::Value, price_id: &str) -> bool {
    let Some(items) = data.get("items").and_then(|v| v.as_array()) else {
        return false;
    };
    items.iter().any(|i| {
        i.get("price")
            .and_then(|p| p.get("id"))
            .and_then(|v| v.as_str())
            == Some(price_id)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &str = "pdl_ntfset_test_secret";

    fn sign(ts: &str, body: &[u8]) -> String {
        let mut mac = HmacSha256::new_from_slice(SECRET.as_bytes()).unwrap();
        mac.update(&[ts.as_bytes(), b":", body].concat());
        format!(
            "ts={ts};h1={}",
            mac.finalize()
                .into_bytes()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        )
    }

    #[test]
    fn a_correct_signature_verifies() {
        let body = br#"{"event_type":"subscription.updated"}"#;
        assert!(verify_signature(SECRET, &sign("1700000000", body), body));
    }

    #[test]
    fn a_changed_body_does_not_verify() {
        let body = br#"{"event_type":"subscription.updated"}"#;
        let header = sign("1700000000", body);
        assert!(!verify_signature(
            SECRET,
            &header,
            br#"{"event_type":"subscription.canceled"}"#
        ));
    }

    #[test]
    fn a_changed_timestamp_does_not_verify() {
        // The timestamp is inside the signed payload, so replaying an old
        // body under a new ts must fail.
        let body = br#"{"a":1}"#;
        let header = sign("1700000000", body).replace("ts=1700000000", "ts=1700009999");
        assert!(!verify_signature(SECRET, &header, body));
    }

    #[test]
    fn a_wrong_secret_does_not_verify() {
        let body = br#"{"a":1}"#;
        assert!(!verify_signature(
            "pdl_ntfset_other",
            &sign("1700000000", body),
            body
        ));
    }

    #[test]
    fn a_malformed_header_is_refused_not_panicked_on() {
        let body = br#"{"a":1}"#;
        for header in [
            "",
            "ts=1700000000",
            "h1=deadbeef",
            "ts=1;h1=zz",  // not hex
            "ts=1;h1=abc", // odd length
            "garbage",
            ";;;",
        ] {
            assert!(!verify_signature(SECRET, header, body), "{header:?}");
        }
    }

    #[test]
    fn only_our_price_is_ours() {
        let ours = serde_json::json!({"items":[{"price":{"id":"pri_me"}}]});
        let theirs = serde_json::json!({"items":[{"price":{"id":"pri_other"}}]});
        let mixed =
            serde_json::json!({"items":[{"price":{"id":"pri_other"}},{"price":{"id":"pri_me"}}]});
        assert!(is_ours(&ours, "pri_me"));
        assert!(!is_ours(&theirs, "pri_me"));
        assert!(is_ours(&mixed, "pri_me"));
    }

    #[test]
    fn an_event_without_items_is_not_ours() {
        // The case that makes two apps on one Paddle account interfere: with
        // no price to check, acting on it means acting on the other app's
        // customer.
        for v in [
            serde_json::json!({}),
            serde_json::json!({"items": []}),
            serde_json::json!({"items": [{"price": {}}]}),
            serde_json::json!({"customer_id": "ctm_1"}),
        ] {
            assert!(!is_ours(&v, "pri_me"), "{v}");
        }
    }

    #[test]
    fn the_key_prefix_decides_the_environment() {
        let sandbox = Paddle {
            api_key: "pdl_sdbx_apikey_123".into(),
            webhook_secret: String::new(),
            price_id: String::new(),
            client_token: String::new(),
            api_base: "https://sandbox-api.paddle.com",
        };
        assert!(sandbox.is_sandbox());
        let live = Paddle {
            api_base: "https://api.paddle.com",
            ..sandbox.clone()
        };
        assert!(!live.is_sandbox());
    }
}
