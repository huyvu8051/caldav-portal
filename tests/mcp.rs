//! Integration tests for MCP OAuth 2.1 invariants and DB flows.

use caldav_portal::db::{Db, McpConsentFlow, McpOAuthCode};
use caldav_portal::mcp_oauth::{
    sha256_hex, verify_pkce_s256, ACCESS_TOKEN_TTL_SECS, DEFAULT_SCOPE, REFRESH_TOKEN_TTL_DAYS,
    SCOPE_READ,
};

async fn db() -> Db {
    let url = std::env::var("PORTAL_TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://postgres:bench@127.0.0.1:55432/caldav_portal_test".into());
    let db = Db::connect(&url).await.expect("Postgres must be running");
    migrate_once(&db).await;
    db
}

async fn migrate_once(db: &Db) {
    static ONCE: tokio::sync::OnceCell<()> = tokio::sync::OnceCell::const_new();
    ONCE.get_or_init(|| async {
        db.migrate().await.expect("migrate");
    })
    .await;
}

fn rand_id(prefix: &str) -> String {
    format!("{prefix}-{}", caldav_portal::oidc::random_token())
}

#[tokio::test]
async fn login_flow_carries_return_to_once() {
    let db = db().await;
    let state = rand_id("st");
    let ret = "/oauth/authorize?client_id=abc&response_type=code";

    db.start_login_returning(&state, "v1", "n1", Some(ret))
        .await
        .unwrap();

    let got = db.finish_login_with_return(&state).await.unwrap();
    assert_eq!(
        got,
        Some(("v1".to_string(), "n1".to_string(), Some(ret.to_string())))
    );
    assert_eq!(db.finish_login_with_return(&state).await.unwrap(), None);
}

#[tokio::test]
async fn mcp_consent_is_single_use_and_account_scoped() {
    let db = db().await;
    let a1 = db
        .upsert_account(&rand_id("sub"), "a1@example.com")
        .await
        .unwrap();
    let a2 = db
        .upsert_account(&rand_id("sub"), "a2@example.com")
        .await
        .unwrap();
    let csrf = rand_id("csrf");

    db.start_mcp_consent(&McpConsentFlow {
        csrf: csrf.clone(),
        account_id: a1,
        client_id: "mcp_test".into(),
        client_name: "ChatGPT".into(),
        redirect_uri: "https://chatgpt.com/cb".into(),
        state: Some("s1".into()),
        code_challenge: "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM".into(),
        scope: DEFAULT_SCOPE.into(),
        resource: None,
    })
    .await
    .unwrap();

    // Another account cannot consume a1's consent CSRF.
    assert!(db.finish_mcp_consent(&csrf, a2).await.unwrap().is_none());

    // Owner consumes it once; replay fails.
    let flow = db
        .finish_mcp_consent(&csrf, a1)
        .await
        .unwrap()
        .expect("owner consumes");
    assert_eq!(flow.client_name, "ChatGPT");
    assert!(db.finish_mcp_consent(&csrf, a1).await.unwrap().is_none());
}

#[tokio::test]
async fn mcp_code_is_single_use_and_pkce_binds_verifier() {
    let db = db().await;
    let acc = db
        .upsert_account(&rand_id("sub"), "pkce@example.com")
        .await
        .unwrap();
    let raw_code = rand_id("code");
    let code_hash = sha256_hex(&raw_code);
    let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
    let challenge = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";

    db.create_mcp_code(&McpOAuthCode {
        code_hash: code_hash.clone(),
        account_id: acc,
        client_id: "mcp_client".into(),
        client_name: "Claude".into(),
        redirect_uri: "https://claude.ai/api/mcp/auth_callback".into(),
        code_challenge: challenge.into(),
        scope: SCOPE_READ.into(),
        resource: Some("https://notion-caldav-portal.opendiy.vn/mcp".into()),
    })
    .await
    .unwrap();

    let consumed = db
        .consume_mcp_code(&code_hash)
        .await
        .unwrap()
        .expect("first consume");
    assert!(verify_pkce_s256(verifier, &consumed.code_challenge));
    assert!(!verify_pkce_s256(
        "wrong-verifier-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        &consumed.code_challenge
    ));

    // Replaying the same authorization code must return None.
    assert!(db.consume_mcp_code(&code_hash).await.unwrap().is_none());
}

#[tokio::test]
async fn mcp_token_rotation_and_revocation_invalidate_old_tokens() {
    let db = db().await;
    let a1 = db
        .upsert_account(&rand_id("sub"), "tok1@example.com")
        .await
        .unwrap();
    let a2 = db
        .upsert_account(&rand_id("sub"), "tok2@example.com")
        .await
        .unwrap();
    let client_id = rand_id("cid");

    let access1 = rand_id("at1");
    let refresh1 = rand_id("rt1");
    let token_id = db
        .create_mcp_token(
            a1,
            &client_id,
            "ChatGPT",
            DEFAULT_SCOPE,
            None,
            &sha256_hex(&access1),
            &sha256_hex(&refresh1),
            ACCESS_TOKEN_TTL_SECS,
            REFRESH_TOKEN_TTL_DAYS,
        )
        .await
        .unwrap();

    // Access token resolves to a1 and appears in /me connection list.
    let p = db
        .lookup_mcp_access_token(&sha256_hex(&access1))
        .await
        .unwrap()
        .expect("access1 valid");
    assert_eq!(p.account_id, a1);
    assert_eq!(db.list_mcp_connections(a1).await.unwrap().len(), 1);

    // Rotate refresh token: old access & old refresh stop working; new access works.
    let access2 = rand_id("at2");
    let refresh2 = rand_id("rt2");
    let rotated = db
        .rotate_mcp_refresh_token(
            &sha256_hex(&refresh1),
            &client_id,
            &sha256_hex(&access2),
            &sha256_hex(&refresh2),
            ACCESS_TOKEN_TTL_SECS,
            REFRESH_TOKEN_TTL_DAYS,
        )
        .await
        .unwrap()
        .expect("rotation succeeds");
    assert_eq!(rotated.account_id, a1);

    assert!(db
        .lookup_mcp_access_token(&sha256_hex(&access1))
        .await
        .unwrap()
        .is_none());
    assert!(db
        .lookup_mcp_access_token(&sha256_hex(&access2))
        .await
        .unwrap()
        .is_some());
    assert!(db
        .rotate_mcp_refresh_token(
            &sha256_hex(&refresh1),
            &client_id,
            &sha256_hex(&rand_id("at3")),
            &sha256_hex(&rand_id("rt3")),
            ACCESS_TOKEN_TTL_SECS,
            REFRESH_TOKEN_TTL_DAYS,
        )
        .await
        .unwrap()
        .is_none());

    // Another account cannot revoke a1's connection.
    db.revoke_mcp_connection(a2, token_id).await.unwrap();
    assert!(db
        .lookup_mcp_access_token(&sha256_hex(&access2))
        .await
        .unwrap()
        .is_some());

    // Owner revokes it: token immediately fails and disappears from /me list.
    db.revoke_mcp_connection(a1, token_id).await.unwrap();
    assert!(db
        .lookup_mcp_access_token(&sha256_hex(&access2))
        .await
        .unwrap()
        .is_none());
    assert!(db.list_mcp_connections(a1).await.unwrap().is_empty());
}

#[tokio::test]
async fn dcr_client_persists_and_loads() {
    let db = db().await;
    let cid = rand_id("dcr");
    let uris = vec!["https://chatgpt.com/connector_platform_oauth_redirect".to_string()];
    db.create_mcp_client(&cid, None, "ChatGPT", &uris, "none")
        .await
        .unwrap();

    let loaded = db.mcp_client(&cid).await.unwrap().expect("client stored");
    assert_eq!(loaded.client_name, "ChatGPT");
    assert_eq!(loaded.redirect_uris, uris);
    assert_eq!(loaded.auth_method, "none");
}
