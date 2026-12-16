#![recursion_limit = "1024"]

#[cfg(feature = "ssr")]
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    use axum::Router;
    use leptos_axum::{generate_route_list, LeptosRoutes};
    use std::env;

    // Bound, not dropped: this guard flushes whatever the batch processors
    // still hold when `main` returns. `let _ = ` would drop it here and the
    // process would export nothing at all.
    let _otel = caldav_portal::telemetry::init();

    caldav_portal::init_executor();

    let port = env::var("PORT").unwrap_or_else(|_| "8091".to_string());
    for (key, default) in [
        ("LEPTOS_OUTPUT_NAME", "caldav-portal"),
        ("LEPTOS_SITE_ROOT", "."),
        ("LEPTOS_SITE_PKG_DIR", "pkg"),
        ("LEPTOS_SITE_ADDR", &format!("127.0.0.1:{port}")),
        ("LEPTOS_RELOAD_PORT", "3013"),
    ] {
        if env::var(key).is_err() {
            env::set_var(key, default);
        }
    }
    let leptos_options = leptos::config::get_configuration(None)
        .expect("failed to load leptos config")
        .leptos_options;

    // Everything the handlers and server functions need. Built before the
    // router so a misconfiguration is a refusal to start rather than a 500 on
    // the first person who tries to sign in.
    let database_url =
        env::var("DATABASE_URL").map_err(|_| anyhow::anyhow!("DATABASE_URL is not set"))?;
    let db = caldav_portal::db::Db::connect(&database_url).await?;
    db.migrate().await?;

    let base_url = env::var("PORTAL_BASE_URL").map_err(|_| {
        anyhow::anyhow!("PORTAL_BASE_URL is not set (the externally reachable origin)")
    })?;
    let oidc = caldav_portal::oidc::connect(
        &env::var("KEYCLOAK_ISSUER_URL")
            .map_err(|_| anyhow::anyhow!("KEYCLOAK_ISSUER_URL is not set"))?,
        &env::var("KEYCLOAK_CLIENT_ID").unwrap_or_else(|_| "caldav-portal-app".into()),
        &env::var("KEYCLOAK_CLIENT_SECRET")
            .map_err(|_| anyhow::anyhow!("KEYCLOAK_CLIENT_SECRET is not set"))?,
        &format!("{}/callback", base_url.trim_end_matches('/')),
    )
    .await?;
    let notion = caldav_portal::notion_oauth::NotionOauth::new(
        env::var("NOTION_CLIENT_ID").map_err(|_| anyhow::anyhow!("NOTION_CLIENT_ID is not set"))?,
        env::var("NOTION_CLIENT_SECRET")
            .map_err(|_| anyhow::anyhow!("NOTION_CLIENT_SECRET is not set"))?,
        // Not derived from PORTAL_BASE_URL: Notion matches the redirect
        // against its registered list byte for byte, and the registered one
        // is `http://localhost:8091/...` while the base URL a phone uses is
        // not. One is what Notion must see; the other is where people browse.
        env::var("NOTION_REDIRECT_URI")
            .map_err(|_| anyhow::anyhow!("NOTION_REDIRECT_URI is not set"))?,
    );
    // All three or none: a client id without a secret, or without the
    // redirect Google matches byte for byte, fails at the first connect with
    // an error that names Google rather than this configuration.
    let google = match (
        env::var("GOOGLE_CLIENT_ID"),
        env::var("GOOGLE_CLIENT_SECRET"),
        env::var("GOOGLE_REDIRECT_URI"),
    ) {
        (Ok(id), Ok(secret), Ok(redirect))
            if !id.is_empty() && !secret.is_empty() && !redirect.is_empty() =>
        {
            Some(caldav_portal::google_oauth::GoogleOauth::new(
                id, secret, redirect,
            ))
        }
        _ => {
            tracing::info!("GOOGLE_* unset: the google destination is off");
            None
        }
    };
    let caldav = caldav_portal::caldav_admin::CaldavAdmin::new(
        &env::var("CALDAV_ADMIN_URL")
            .map_err(|_| anyhow::anyhow!("CALDAV_ADMIN_URL is not set"))?,
        &env::var("CALDAV_ADMIN_TOKEN")
            .map_err(|_| anyhow::anyhow!("CALDAV_ADMIN_TOKEN is not set"))?,
    );
    let paddle = caldav_portal::paddle::Paddle::from_env();
    if paddle.is_none() {
        tracing::info!("PADDLE_* unset: billing routes are not mounted");
    }
    let caldav_public_url = env::var("CALDAV_PUBLIC_URL")
        .map_err(|_| anyhow::anyhow!("CALDAV_PUBLIC_URL is not set (what a phone types in)"))?;
    let caldav_internal_url = env::var("CALDAV_INTERNAL_URL")
        .ok()
        .map(|u| u.trim().to_string())
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| caldav_public_url.clone());
    let server_state = caldav_portal::state::ServerState {
        db,
        oidc,
        caldav,
        notion,
        google,
        caldav_public_url,
        caldav_internal_url,
        // Optional: without it `/me` simply does not offer the web calendar.
        webcaldav_url: env::var("WEBCALDAV_URL")
            .ok()
            .map(|u| u.trim_end_matches('/').to_string())
            .filter(|u| !u.is_empty()),
        // Driven by the origin rather than guessed: marking the cookie Secure
        // over plain http has the browser drop it, and the login then fails
        // by silently never sticking.
        base_url: base_url.clone(),
        paddle,
        secure_cookies: base_url.starts_with("https://"),
    };

    let routes = generate_route_list(caldav_portal::App);

    let app = Router::new()
        // Split for the reason caldav-rs splits them: a liveness probe that
        // fails on a dependency hiccup has the kubelet restart a healthy pod
        // and turns a brief outage into a restart loop that outlasts it.
        .route("/signin", axum::routing::get(caldav_portal::routes::signin))
        .route("/signup", axum::routing::get(caldav_portal::routes::signup))
        .route(
            "/paddle/webhook",
            axum::routing::post(caldav_portal::routes::paddle_webhook),
        )
        .route(
            "/me/caldav.mobileconfig",
            axum::routing::get(caldav_portal::routes::mobileconfig),
        )
        .route(
            "/billing/checkout",
            axum::routing::get(caldav_portal::routes::checkout),
        )
        .route(
            "/callback",
            axum::routing::get(caldav_portal::routes::callback),
        )
        .route(
            "/signout",
            axum::routing::get(caldav_portal::routes::signout),
        )
        .route(
            "/notion/connect",
            axum::routing::get(caldav_portal::routes::notion_connect),
        )
        .route(
            "/notion/callback",
            axum::routing::get(caldav_portal::routes::notion_callback),
        )
        .route(
            "/google/connect",
            axum::routing::get(caldav_portal::routes::google_connect),
        )
        .route(
            "/google/callback",
            axum::routing::get(caldav_portal::routes::google_callback),
        )
        .route(
            "/.well-known/oauth-protected-resource",
            axum::routing::get(caldav_portal::mcp_oauth::protected_resource_metadata)
                .options(caldav_portal::mcp_oauth::cors_preflight),
        )
        .route(
            "/.well-known/oauth-protected-resource/mcp",
            axum::routing::get(caldav_portal::mcp_oauth::protected_resource_metadata)
                .options(caldav_portal::mcp_oauth::cors_preflight),
        )
        .route(
            "/.well-known/oauth-authorization-server",
            axum::routing::get(caldav_portal::mcp_oauth::authorization_server_metadata)
                .options(caldav_portal::mcp_oauth::cors_preflight),
        )
        .route(
            "/oauth/register",
            axum::routing::post(caldav_portal::mcp_oauth::register_client)
                .options(caldav_portal::mcp_oauth::cors_preflight),
        )
        .route(
            "/oauth/authorize",
            axum::routing::get(caldav_portal::mcp_oauth::authorize_get)
                .post(caldav_portal::mcp_oauth::authorize_post),
        )
        .route(
            "/oauth/token",
            axum::routing::post(caldav_portal::mcp_oauth::token_exchange)
                .options(caldav_portal::mcp_oauth::cors_preflight),
        )
        .route(
            "/oauth/revoke",
            axum::routing::post(caldav_portal::mcp_oauth::revoke_token)
                .options(caldav_portal::mcp_oauth::cors_preflight),
        )
        .route(
            "/mcp",
            axum::routing::post(caldav_portal::mcp::mcp_post)
                .get(caldav_portal::mcp::mcp_get)
                .delete(caldav_portal::mcp::mcp_delete)
                .options(caldav_portal::mcp_oauth::cors_preflight),
        )
        .leptos_routes(&leptos_options, routes, {
            let options = leptos_options.clone();
            move || caldav_portal::shell(options.clone())
        })
        .fallback(leptos_axum::file_and_error_handler(caldav_portal::shell))
        // One line per request: method, path, status, duration.
        //
        // The path only -- never the query. `/callback?code=...` carries a
        // live OAuth authorization code and `/notion/callback?code=...` the
        // same for Notion; both are credentials for the few minutes they are
        // valid, and an access log is the one place they would sit in plain
        // text on disk and in Loki.
        //
        // Worth having at all because this is the layer where a wrong answer
        // is invisible from inside the app: a link the client router
        // swallowed never arrives here, so an empty log for a click someone
        // swears they made is itself the diagnosis.
        .layer(
            tower_http::trace::TraceLayer::new_for_http()
                .make_span_with(|req: &axum::http::Request<_>| {
                    tracing::info_span!(
                        "http",
                        method = %req.method(),
                        path = %req.uri().path(),
                    )
                })
                .on_request(|_: &axum::http::Request<_>, _: &tracing::Span| {
                    tracing::info!("request");
                })
                .on_response(
                    |res: &axum::http::Response<_>,
                     latency: std::time::Duration,
                     _: &tracing::Span| {
                        tracing::info!(
                            status = res.status().as_u16(),
                            ms = latency.as_millis() as u64,
                            "response"
                        );
                    },
                ),
        )
        // An Extension rather than axum state: `with_state` is already spoken
        // for by LeptosOptions, and server functions reach this through
        // `leptos_axum::extract`, which sees extensions.
        // Registered after the TraceLayer above, which is what keeps them
        // out of the access log: axum applies a layer to the routes already
        // on the router, not to ones added afterwards.
        //
        // Measured before this moved: 498 of 500 log lines were these two
        // probes. The split between them still matters -- see the note at
        // the top -- but neither needs to be written down every two seconds.
        .route("/healthz", axum::routing::get(|| async { "ok" }))
        .route("/readyz", axum::routing::get(|| async { "ok" }))
        .layer(axum::Extension(server_state))
        .with_state(leptos_options.clone());

    // 0.0.0.0 rather than the LEPTOS_SITE_ADDR loopback: in a container the
    // kubelet's probes arrive from off-host, and on a laptop this is what
    // makes the phone on the same wifi able to open it.
    let addr: std::net::SocketAddr = format!("0.0.0.0:{port}").parse()?;
    tracing::info!("caldav-portal listening on {addr}");
    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, app).await?;
    Ok(())
}

#[cfg(not(feature = "ssr"))]
pub fn main() {
    // No client-side main; see lib.rs's hydrate() instead.
}
