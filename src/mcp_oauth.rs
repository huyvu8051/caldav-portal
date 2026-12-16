//! OAuth 2.1 authorization server for `/mcp` (RFC 9728, 8414, 7591, 7009 + CIMD).
//!
//! Delegates user authentication to the portal's existing Keycloak session,
//! then issues opaque tokens scoped to `/mcp`.

use axum::extract::{Extension, Form, OriginalUri, Query};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::Json;
use axum_extra::extract::cookie::CookieJar;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::db::{McpConsentFlow, McpOAuthClient, McpOAuthCode};
use crate::routes::SESSION_COOKIE;
use crate::state::ServerState;

pub const ACCESS_TOKEN_TTL_SECS: i64 = 3600;
pub const REFRESH_TOKEN_TTL_DAYS: i64 = 30;
pub const SCOPE_READ: &str = "calendars:read";
pub const SCOPE_WRITE: &str = "calendars:write";
pub const DEFAULT_SCOPE: &str = "calendars:read calendars:write";

pub fn sha256_hex(input: &str) -> String {
    let digest = Sha256::digest(input.as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn verify_pkce_s256(verifier: &str, challenge: &str) -> bool {
    if verifier.len() < 43 || verifier.len() > 128 {
        return false;
    }
    let digest = Sha256::digest(verifier.as_bytes());
    let computed = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest);
    computed.as_bytes().ct_eq(challenge.as_bytes()).into()
}

fn cors_json<T: Serialize>(status: StatusCode, body: T) -> Response {
    let mut res = (status, Json(body)).into_response();
    attach_cors(res.headers_mut());
    res
}

pub fn attach_cors(headers: &mut HeaderMap) {
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET, POST, DELETE, OPTIONS"),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static(
            "Authorization, Content-Type, Accept, Mcp-Session-Id, MCP-Protocol-Version",
        ),
    );
    headers.insert(
        header::ACCESS_CONTROL_EXPOSE_HEADERS,
        HeaderValue::from_static("Mcp-Session-Id, WWW-Authenticate"),
    );
}

pub async fn cors_preflight() -> Response {
    let mut res = StatusCode::NO_CONTENT.into_response();
    attach_cors(res.headers_mut());
    res
}

fn origin(state: &ServerState) -> String {
    state.base_url.trim_end_matches('/').to_string()
}

pub fn protected_resource_metadata_url(base_url: &str) -> String {
    format!(
        "{}/.well-known/oauth-protected-resource",
        base_url.trim_end_matches('/')
    )
}

/// RFC 9728 Protected Resource Metadata (`/.well-known/oauth-protected-resource`
/// and `/.well-known/oauth-protected-resource/mcp`).
pub async fn protected_resource_metadata(Extension(state): Extension<ServerState>) -> Response {
    let base = origin(&state);
    cors_json(
        StatusCode::OK,
        serde_json::json!({
            "resource": format!("{base}/mcp"),
            "authorization_servers": [base],
            "scopes_supported": [SCOPE_READ, SCOPE_WRITE],
            "bearer_methods_supported": ["header"],
        }),
    )
}

/// RFC 8414 Authorization Server Metadata (`/.well-known/oauth-authorization-server`).
pub async fn authorization_server_metadata(Extension(state): Extension<ServerState>) -> Response {
    let base = origin(&state);
    cors_json(
        StatusCode::OK,
        serde_json::json!({
            "issuer": base,
            "authorization_endpoint": format!("{base}/oauth/authorize"),
            "token_endpoint": format!("{base}/oauth/token"),
            "registration_endpoint": format!("{base}/oauth/register"),
            "revocation_endpoint": format!("{base}/oauth/revoke"),
            "response_types_supported": ["code"],
            "grant_types_supported": ["authorization_code", "refresh_token"],
            "code_challenge_methods_supported": ["S256"],
            "token_endpoint_auth_methods_supported": ["none", "client_secret_post", "client_secret_basic"],
            "scopes_supported": [SCOPE_READ, SCOPE_WRITE],
            "client_id_metadata_document_supported": true,
        }),
    )
}

// ---- Dynamic Client Registration (RFC 7591) ----

#[derive(Deserialize)]
pub struct RegisterRequest {
    pub client_name: Option<String>,
    pub redirect_uris: Vec<String>,
    pub token_endpoint_auth_method: Option<String>,
    pub grant_types: Option<Vec<String>>,
    pub response_types: Option<Vec<String>>,
}

pub fn is_allowed_redirect_uri(uri: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(uri) else {
        return false;
    };
    if parsed.fragment().is_some() {
        return false;
    }
    match parsed.scheme() {
        "https" => parsed.host_str().is_some(),
        "http" => matches!(parsed.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")),
        _ => false,
    }
}

pub async fn register_client(
    Extension(state): Extension<ServerState>,
    Json(req): Json<RegisterRequest>,
) -> Response {
    if req.redirect_uris.is_empty() || req.redirect_uris.len() > 10 {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_redirect_uri",
            "redirect_uris must contain between 1 and 10 URIs",
        );
    }
    for u in &req.redirect_uris {
        if !is_allowed_redirect_uri(u) {
            return oauth_error(
                StatusCode::BAD_REQUEST,
                "invalid_redirect_uri",
                "redirect URIs must use https or loopback http with no fragment",
            );
        }
    }

    let auth_method = match req.token_endpoint_auth_method.as_deref() {
        None | Some("none") => "none",
        Some("client_secret_post") => "client_secret_post",
        Some("client_secret_basic") => "client_secret_basic",
        Some(_) => {
            return oauth_error(
                StatusCode::BAD_REQUEST,
                "invalid_client_metadata",
                "unsupported token_endpoint_auth_method",
            );
        }
    };

    let client_name = req
        .client_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(80).collect::<String>())
        .unwrap_or_else(|| "MCP Client".to_string());

    let client_id = format!("mcp_{}", &crate::oidc::random_token()[..32]);
    let (client_secret, secret_hash) = if auth_method == "none" {
        (None, None)
    } else {
        let raw = crate::oidc::random_token();
        let hash = sha256_hex(&raw);
        (Some(raw), Some(hash))
    };

    if let Err(e) = state
        .db
        .create_mcp_client(
            &client_id,
            secret_hash.as_deref(),
            &client_name,
            &req.redirect_uris,
            auth_method,
        )
        .await
    {
        tracing::error!(error = %e, "could not register oauth client");
        return oauth_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "server_error",
            "could not register client",
        );
    }

    let issued_at = chrono::Utc::now().timestamp();
    let mut resp = serde_json::json!({
        "client_id": client_id,
        "client_id_issued_at": issued_at,
        "client_name": client_name,
        "redirect_uris": req.redirect_uris,
        "grant_types": req.grant_types.unwrap_or_else(|| vec!["authorization_code".into(), "refresh_token".into()]),
        "response_types": req.response_types.unwrap_or_else(|| vec!["code".into()]),
        "token_endpoint_auth_method": auth_method,
    });
    if let Some(secret) = client_secret {
        resp["client_secret"] = serde_json::Value::String(secret);
        resp["client_secret_expires_at"] = serde_json::Value::from(0);
    }
    cors_json(StatusCode::CREATED, resp)
}

// ---- Client ID Metadata Document (CIMD) ----

#[derive(Deserialize)]
struct CimdDocument {
    client_id: String,
    client_name: Option<String>,
    redirect_uris: Vec<String>,
}

fn is_safe_cimd_url(raw: &str) -> bool {
    let Ok(u) = reqwest::Url::parse(raw) else {
        return false;
    };
    if u.scheme() != "https" || !u.username().is_empty() || u.password().is_some() {
        return false;
    }
    if u.path().is_empty() || u.path() == "/" {
        return false;
    }
    let Some(host) = u.host_str() else {
        return false;
    };
    let trimmed = host.trim_matches(|c| c == '[' || c == ']');
    if trimmed.parse::<std::net::IpAddr>().is_ok() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    lower != "localhost"
        && !lower.ends_with(".localhost")
        && !lower.ends_with(".local")
        && !lower.ends_with(".internal")
        && !lower.ends_with(".svc")
        && !lower.ends_with(".cluster.local")
        && lower.contains('.')
}

async fn resolve_client(state: &ServerState, client_id: &str) -> Result<McpOAuthClient, String> {
    if let Some(client) = state
        .db
        .mcp_client(client_id)
        .await
        .map_err(|e| format!("client lookup failed: {e}"))?
    {
        return Ok(client);
    }

    if !client_id.starts_with("https://") {
        return Err("unknown client_id".into());
    }
    if !is_safe_cimd_url(client_id) {
        return Err("invalid client_id metadata URL".into());
    }

    let http = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(5))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| e.to_string())?;
    let res = http
        .get(client_id)
        .header(header::ACCEPT, "application/json")
        .send()
        .await
        .map_err(|_| "could not fetch client metadata document".to_string())?;
    if !res.status().is_success() {
        return Err("client metadata document returned non-200".into());
    }
    let bytes = res
        .bytes()
        .await
        .map_err(|_| "could not read client metadata document".to_string())?;
    if bytes.len() > 65_536 {
        return Err("client metadata document too large".into());
    }
    let doc: CimdDocument = serde_json::from_slice(&bytes)
        .map_err(|_| "invalid client metadata document JSON".to_string())?;
    if doc.client_id != client_id || doc.redirect_uris.is_empty() {
        return Err("client metadata document mismatch".into());
    }
    if !doc.redirect_uris.iter().all(|u| is_allowed_redirect_uri(u)) {
        return Err("client metadata contains disallowed redirect URI".into());
    }
    let name = doc
        .client_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(80).collect::<String>())
        .unwrap_or_else(|| client_id.to_string());

    Ok(McpOAuthClient {
        client_id: doc.client_id,
        client_secret_hash: None,
        client_name: name,
        redirect_uris: doc.redirect_uris,
        auth_method: "none".into(),
    })
}

// ---- Authorization endpoint ----

#[derive(Deserialize)]
pub struct AuthorizeQuery {
    pub response_type: Option<String>,
    pub client_id: Option<String>,
    pub redirect_uri: Option<String>,
    pub state: Option<String>,
    pub scope: Option<String>,
    pub code_challenge: Option<String>,
    pub code_challenge_method: Option<String>,
    pub resource: Option<String>,
}

pub fn normalize_scope(raw: Option<&str>) -> String {
    let Some(s) = raw else {
        return DEFAULT_SCOPE.to_string();
    };
    let tokens: Vec<&str> = s.split_whitespace().collect();
    let has_read = tokens.contains(&SCOPE_READ);
    let has_write = tokens.contains(&SCOPE_WRITE);
    match (has_read, has_write) {
        (true, false) => SCOPE_READ.to_string(),
        _ => DEFAULT_SCOPE.to_string(),
    }
}

pub fn is_safe_oauth_return_path(path: &str) -> bool {
    path.starts_with("/oauth/authorize?") && !path.contains('\r') && !path.contains('\n')
}

pub async fn authorize_get(
    Extension(state): Extension<ServerState>,
    jar: CookieJar,
    OriginalUri(orig_uri): OriginalUri,
    Query(q): Query<AuthorizeQuery>,
) -> Response {
    let Some(client_id) = q.client_id.as_deref().filter(|s| !s.is_empty()) else {
        return bad_authorize_page("Missing client_id.");
    };
    let Some(redirect_uri) = q.redirect_uri.as_deref().filter(|s| !s.is_empty()) else {
        return bad_authorize_page("Missing redirect_uri.");
    };

    let client = match resolve_client(&state, client_id).await {
        Ok(c) => c,
        Err(msg) => return bad_authorize_page(&msg),
    };
    if !client.redirect_uris.iter().any(|u| u == redirect_uri) {
        return bad_authorize_page("Redirect URI does not match this client.");
    }

    // After client & redirect_uri are verified, errors redirect back per RFC 6749.
    if q.response_type.as_deref() != Some("code") {
        return redirect_with_error(
            redirect_uri,
            "unsupported_response_type",
            "Only response_type=code is supported.",
            q.state.as_deref(),
        );
    }
    if q.code_challenge_method.as_deref() != Some("S256") {
        return redirect_with_error(
            redirect_uri,
            "invalid_request",
            "PKCE S256 is required.",
            q.state.as_deref(),
        );
    }
    let Some(code_challenge) = q
        .code_challenge
        .as_deref()
        .filter(|c| c.len() >= 43 && c.len() <= 128)
    else {
        return redirect_with_error(
            redirect_uri,
            "invalid_request",
            "Missing or invalid code_challenge.",
            q.state.as_deref(),
        );
    };

    let account_id = match jar.get(SESSION_COOKIE) {
        Some(c) => state.db.session_account(c.value()).await.ok().flatten(),
        None => None,
    };

    let Some(account_id) = account_id else {
        let return_to = orig_uri
            .path_and_query()
            .map(|pq| pq.as_str().to_string())
            .unwrap_or_default();
        let return_opt = is_safe_oauth_return_path(&return_to).then_some(return_to.as_str());
        let (url, csrf, verifier, nonce) = crate::oidc::start(&state.oidc);
        if let Err(e) = state
            .db
            .start_login_returning(&csrf, &verifier, &nonce, return_opt)
            .await
        {
            tracing::error!(error = %e, "could not start login for oauth authorize");
            return bad_authorize_page("Sign-in is temporarily unavailable.");
        }
        return Redirect::to(&url).into_response();
    };

    let account = match state.db.account(account_id).await {
        Ok(Some(a)) => a,
        _ => return bad_authorize_page("Account not found."),
    };

    let scope = normalize_scope(q.scope.as_deref());
    let csrf = crate::oidc::random_token();
    let flow = McpConsentFlow {
        csrf: csrf.clone(),
        account_id,
        client_id: client.client_id.clone(),
        client_name: client.client_name.clone(),
        redirect_uri: redirect_uri.to_string(),
        state: q.state.clone(),
        code_challenge: code_challenge.to_string(),
        scope: scope.clone(),
        resource: q.resource.clone(),
    };
    if let Err(e) = state.db.start_mcp_consent(&flow).await {
        tracing::error!(error = %e, "could not record consent flow");
        return bad_authorize_page("Could not start authorization. Try again.");
    }

    Html(render_consent_page(
        &client.client_name,
        &account.email,
        &scope,
        &csrf,
    ))
    .into_response()
}

#[derive(Deserialize)]
pub struct AuthorizePostForm {
    pub csrf: String,
    pub decision: String,
}

pub async fn authorize_post(
    Extension(state): Extension<ServerState>,
    jar: CookieJar,
    Form(form): Form<AuthorizePostForm>,
) -> Response {
    let account_id = match jar.get(SESSION_COOKIE) {
        Some(c) => state.db.session_account(c.value()).await.ok().flatten(),
        None => None,
    };
    let Some(account_id) = account_id else {
        return bad_authorize_page("Your session expired. Close this tab and try again.");
    };

    let Ok(Some(flow)) = state.db.finish_mcp_consent(&form.csrf, account_id).await else {
        return bad_authorize_page("This authorization request expired. Try again.");
    };

    if form.decision != "allow" {
        return redirect_with_error(
            &flow.redirect_uri,
            "access_denied",
            "The user denied the request.",
            flow.state.as_deref(),
        );
    }

    let raw_code = crate::oidc::random_token();
    let code_row = McpOAuthCode {
        code_hash: sha256_hex(&raw_code),
        account_id: flow.account_id,
        client_id: flow.client_id,
        client_name: flow.client_name,
        redirect_uri: flow.redirect_uri.clone(),
        code_challenge: flow.code_challenge,
        scope: flow.scope,
        resource: flow.resource,
    };
    if let Err(e) = state.db.create_mcp_code(&code_row).await {
        tracing::error!(error = %e, "could not persist authorization code");
        return redirect_with_error(
            &flow.redirect_uri,
            "server_error",
            "Could not issue authorization code.",
            flow.state.as_deref(),
        );
    }

    let mut url = match reqwest::Url::parse(&flow.redirect_uri) {
        Ok(u) => u,
        Err(_) => return bad_authorize_page("Invalid redirect_uri."),
    };
    {
        let mut qp = url.query_pairs_mut();
        qp.append_pair("code", &raw_code);
        if let Some(st) = flow.state.as_deref() {
            qp.append_pair("state", st);
        }
    }
    Redirect::to(url.as_str()).into_response()
}

// ---- Token & Revocation endpoints ----

#[derive(Deserialize)]
pub struct TokenForm {
    pub grant_type: String,
    pub code: Option<String>,
    pub redirect_uri: Option<String>,
    pub client_id: Option<String>,
    pub client_secret: Option<String>,
    pub code_verifier: Option<String>,
    pub refresh_token: Option<String>,
}

fn parse_basic_auth(headers: &HeaderMap) -> Option<(String, String)> {
    let raw = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let b64 = raw.strip_prefix("Basic ")?;
    let decoded = base64::engine::general_purpose::STANDARD.decode(b64).ok()?;
    let s = String::from_utf8(decoded).ok()?;
    let (id, secret) = s.split_once(':')?;
    Some((id.to_string(), secret.to_string()))
}

async fn verify_client_secret_if_confidential(
    state: &ServerState,
    client_id: &str,
    presented_secret: Option<&str>,
) -> Result<(), Response> {
    let Ok(Some(client)) = state.db.mcp_client(client_id).await else {
        // CIMD clients are public (no secret stored in DB).
        return Ok(());
    };
    let Some(expected_hash) = client.client_secret_hash.as_deref() else {
        return Ok(());
    };
    let Some(secret) = presented_secret else {
        return Err(oauth_error(
            StatusCode::UNAUTHORIZED,
            "invalid_client",
            "client_secret is required",
        ));
    };
    let got_hash = sha256_hex(secret);
    if !bool::from(got_hash.as_bytes().ct_eq(expected_hash.as_bytes())) {
        return Err(oauth_error(
            StatusCode::UNAUTHORIZED,
            "invalid_client",
            "invalid client_secret",
        ));
    }
    Ok(())
}

pub async fn token_exchange(
    Extension(state): Extension<ServerState>,
    headers: HeaderMap,
    Form(form): Form<TokenForm>,
) -> Response {
    let basic = parse_basic_auth(&headers);
    let client_id = form
        .client_id
        .clone()
        .or_else(|| basic.as_ref().map(|(id, _)| id.clone()));
    let client_secret = form
        .client_secret
        .clone()
        .or_else(|| basic.as_ref().map(|(_, s)| s.clone()));

    let Some(client_id) = client_id.as_deref().filter(|s| !s.is_empty()) else {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "missing client_id",
        );
    };

    if let Err(resp) =
        verify_client_secret_if_confidential(&state, client_id, client_secret.as_deref()).await
    {
        return resp;
    }

    match form.grant_type.as_str() {
        "authorization_code" => {
            let (Some(code), Some(redirect_uri), Some(verifier)) = (
                form.code.as_deref(),
                form.redirect_uri.as_deref(),
                form.code_verifier.as_deref(),
            ) else {
                return oauth_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_request",
                    "code, redirect_uri, and code_verifier are required",
                );
            };

            let Ok(Some(saved)) = state.db.consume_mcp_code(&sha256_hex(code)).await else {
                return oauth_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "authorization code is invalid or expired",
                );
            };

            if saved.client_id != client_id || saved.redirect_uri != redirect_uri {
                return oauth_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "client_id or redirect_uri mismatch",
                );
            }
            if !verify_pkce_s256(verifier, &saved.code_challenge) {
                return oauth_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "PKCE code_verifier check failed",
                );
            }

            let access = crate::oidc::random_token();
            let refresh = crate::oidc::random_token();
            if let Err(e) = state
                .db
                .create_mcp_token(
                    saved.account_id,
                    &saved.client_id,
                    &saved.client_name,
                    &saved.scope,
                    saved.resource.as_deref(),
                    &sha256_hex(&access),
                    &sha256_hex(&refresh),
                    ACCESS_TOKEN_TTL_SECS,
                    REFRESH_TOKEN_TTL_DAYS,
                )
                .await
            {
                tracing::error!(error = %e, "could not persist mcp token");
                return oauth_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "server_error",
                    "could not issue token",
                );
            }

            token_response(&access, &refresh, &saved.scope)
        }
        "refresh_token" => {
            let Some(refresh_token) = form.refresh_token.as_deref() else {
                return oauth_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_request",
                    "refresh_token is required",
                );
            };

            let new_access = crate::oidc::random_token();
            let new_refresh = crate::oidc::random_token();
            let Ok(Some(rotated)) = state
                .db
                .rotate_mcp_refresh_token(
                    &sha256_hex(refresh_token),
                    client_id,
                    &sha256_hex(&new_access),
                    &sha256_hex(&new_refresh),
                    ACCESS_TOKEN_TTL_SECS,
                    REFRESH_TOKEN_TTL_DAYS,
                )
                .await
            else {
                return oauth_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "refresh token is invalid, expired, or revoked",
                );
            };

            token_response(&new_access, &new_refresh, &rotated.scope)
        }
        _ => oauth_error(
            StatusCode::BAD_REQUEST,
            "unsupported_grant_type",
            "only authorization_code and refresh_token are supported",
        ),
    }
}

#[derive(Deserialize)]
pub struct RevokeForm {
    pub token: String,
}

pub async fn revoke_token(
    Extension(state): Extension<ServerState>,
    Form(form): Form<RevokeForm>,
) -> Response {
    let _ = state
        .db
        .revoke_mcp_token_by_hash(&sha256_hex(&form.token))
        .await;
    let mut res = StatusCode::OK.into_response();
    attach_cors(res.headers_mut());
    res
}

fn token_response(access: &str, refresh: &str, scope: &str) -> Response {
    let mut res = cors_json(
        StatusCode::OK,
        serde_json::json!({
            "access_token": access,
            "token_type": "Bearer",
            "expires_in": ACCESS_TOKEN_TTL_SECS,
            "refresh_token": refresh,
            "scope": scope,
        }),
    );
    res.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res.headers_mut()
        .insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
    res
}

fn oauth_error(status: StatusCode, code: &str, description: &str) -> Response {
    let mut res = cors_json(
        status,
        serde_json::json!({
            "error": code,
            "error_description": description,
        }),
    );
    res.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

fn redirect_with_error(
    redirect_uri: &str,
    code: &str,
    description: &str,
    state: Option<&str>,
) -> Response {
    let Ok(mut url) = reqwest::Url::parse(redirect_uri) else {
        return bad_authorize_page(description);
    };
    {
        let mut qp = url.query_pairs_mut();
        qp.append_pair("error", code);
        qp.append_pair("error_description", description);
        if let Some(s) = state {
            qp.append_pair("state", s);
        }
    }
    Redirect::to(url.as_str()).into_response()
}

fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn bad_authorize_page(message: &str) -> Response {
    let html = format!(
        r#"<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>Authorization error</title>
  <style>
    body {{ margin:0; background:#f5f5f7; color:#1d1d1f; font:17px/1.47 -apple-system,BlinkMacSystemFont,system-ui,sans-serif; }}
    main {{ max-width:430px; margin:0 auto; padding:48px 20px; }}
    h1 {{ font-size:28px; line-height:1.14; font-weight:600; margin:0 0 12px; }}
    p {{ color:#6e6e73; margin:0 0 24px; }}
    a {{ color:#0066cc; text-decoration:none; }}
  </style>
</head>
<body>
  <main>
    <h1>Cannot connect</h1>
    <p>{}</p>
    <a href="/me">Back to your calendars</a>
  </main>
</body>
</html>"#,
        escape_html(message)
    );
    (StatusCode::BAD_REQUEST, Html(html)).into_response()
}

fn render_consent_page(client_name: &str, email: &str, scope: &str, csrf: &str) -> String {
    let can_write = scope.split_whitespace().any(|s| s == SCOPE_WRITE);
    let perms = if can_write {
        "<li>List your CalDAV calendars and check free/busy times</li>\
         <li>Read, create, update, and delete events in your calendars</li>"
    } else {
        "<li>List your CalDAV calendars and check free/busy times</li>\
         <li>Read events in your calendars (read-only)</li>"
    };

    format!(
        r#"<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>Authorize {client}</title>
  <style>
    * {{ box-sizing: border-box; }}
    body {{ margin:0; background:#f5f5f7; color:#1d1d1f; font:17px/1.47 -apple-system,BlinkMacSystemFont,system-ui,sans-serif; }}
    main {{ max-width:430px; margin:0 auto; padding:40px 20px; }}
    h1 {{ font-size:28px; line-height:1.14; font-weight:600; margin:0 0 8px; letter-spacing:-0.28px; }}
    .sub {{ color:#6e6e73; margin:0 0 24px; }}
    .card {{ background:#ffffff; border:1px solid #e0e0e0; border-radius:18px; padding:18px; margin-bottom:24px; }}
    .label {{ font-size:12px; color:#6e6e73; margin:0 0 6px; }}
    ul {{ margin:0; padding-left:20px; font-size:15px; line-height:1.5; }}
    li + li {{ margin-top:6px; }}
    .btn {{ display:flex; align-items:center; justify-content:center; width:100%; height:48px; border-radius:9999px; font:600 17px/1 -apple-system,BlinkMacSystemFont,system-ui,sans-serif; cursor:pointer; border:1px solid transparent; }}
    .primary {{ background:#0066cc; color:#ffffff; }}
    .secondary {{ background:#ffffff; color:#0066cc; border-color:#e0e0e0; margin-top:12px; font-weight:400; }}
    .fine {{ font-size:12px; color:#6e6e73; margin-top:16px; }}
  </style>
</head>
<body>
  <main>
    <h1>Connect {client}</h1>
    <p class="sub">Signed in as {email}</p>
    <div class="card">
      <p class="label">This app is asking to</p>
      <ul>{perms}</ul>
    </div>
    <form method="post" action="/oauth/authorize">
      <input type="hidden" name="csrf" value="{csrf}">
      <button type="submit" name="decision" value="allow" class="btn primary">Allow access</button>
      <button type="submit" name="decision" value="deny" class="btn secondary">Cancel</button>
    </form>
    <p class="fine">You can revoke access at any time from Your calendars.</p>
  </main>
</body>
</html>"#,
        client = escape_html(client_name),
        email = escape_html(email),
        perms = perms,
        csrf = escape_html(csrf),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_s256_accepts_matching_verifier_and_rejects_wrong_one() {
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        let challenge = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
        assert!(verify_pkce_s256(verifier, challenge));
        assert!(!verify_pkce_s256(
            "wrong-verifier-that-is-still-43-characters-long",
            challenge
        ));
        assert!(!verify_pkce_s256("short", challenge));
    }

    #[test]
    fn redirect_uri_rules_allow_https_and_loopback_only() {
        assert!(is_allowed_redirect_uri(
            "https://chatgpt.com/connector_platform_oauth_redirect"
        ));
        assert!(is_allowed_redirect_uri(
            "http://127.0.0.1:6274/oauth/callback"
        ));
        assert!(is_allowed_redirect_uri("http://localhost:8080/cb"));
        assert!(!is_allowed_redirect_uri("http://example.com/cb"));
        assert!(!is_allowed_redirect_uri("https://example.com/cb#frag"));
        assert!(!is_allowed_redirect_uri("javascript:alert(1)"));
    }

    #[test]
    fn cimd_url_blocks_ssrf_targets() {
        assert!(is_safe_cimd_url("https://chatgpt.com/oauth/client.json"));
        assert!(!is_safe_cimd_url("http://chatgpt.com/oauth/client.json"));
        assert!(!is_safe_cimd_url("https://127.0.0.1/client.json"));
        assert!(!is_safe_cimd_url("https://localhost/client.json"));
        assert!(!is_safe_cimd_url(
            "https://caldav.caldav.svc.cluster.local/c.json"
        ));
        assert!(!is_safe_cimd_url("https://chatgpt.com/"));
    }

    #[test]
    fn oauth_return_path_rejects_open_redirects() {
        assert!(is_safe_oauth_return_path("/oauth/authorize?client_id=abc"));
        assert!(!is_safe_oauth_return_path(
            "https://evil.example/oauth/authorize?x=1"
        ));
        assert!(!is_safe_oauth_return_path(
            "//evil.example/oauth/authorize?x=1"
        ));
        assert!(!is_safe_oauth_return_path("/me"));
    }
}
