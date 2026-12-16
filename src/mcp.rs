//! Streamable HTTP MCP server at `/mcp` for ChatGPT, Claude, and other remote clients.
//!
//! Stateless JSON-RPC 2.0 over HTTP POST authenticated by OAuth 2.1 Bearer tokens
//! issued by `mcp_oauth`. Talks to `caldav-rs` over CalDAV as the authenticated user.

use axum::extract::Extension;
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::caldav_client::{
    build_vevent, parse_vevents, patch_vevent, to_ical_utc, CaldavClient, CalendarInfo, EventPatch,
    NewEvent,
};
use crate::db::McpTokenPrincipal;
use crate::mcp_oauth::{
    attach_cors, protected_resource_metadata_url, sha256_hex, SCOPE_READ, SCOPE_WRITE,
};
use crate::state::ServerState;

const SUPPORTED_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];

pub async fn mcp_get() -> Response {
    let mut res = (StatusCode::METHOD_NOT_ALLOWED, "Use POST /mcp").into_response();
    attach_cors(res.headers_mut());
    res
}

pub async fn mcp_delete() -> Response {
    let mut res = StatusCode::NO_CONTENT.into_response();
    attach_cors(res.headers_mut());
    res
}

fn unauthorized(state: &ServerState) -> Response {
    let meta = protected_resource_metadata_url(&state.base_url);
    let mut res = (
        StatusCode::UNAUTHORIZED,
        Json(json!({
            "error": "unauthorized",
            "error_description": "Valid Bearer token required",
        })),
    )
        .into_response();
    attach_cors(res.headers_mut());
    if let Ok(val) = HeaderValue::from_str(&format!(
        "Bearer resource_metadata=\"{meta}\", scope=\"{SCOPE_READ} {SCOPE_WRITE}\""
    )) {
        res.headers_mut().insert(header::WWW_AUTHENTICATE, val);
    }
    res
}

fn json_resp(status: StatusCode, body: Value) -> Response {
    let mut res = (status, Json(body)).into_response();
    attach_cors(res.headers_mut());
    res
}

fn rpc_ok(id: Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn rpc_err(id: Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message }
    })
}

fn tool_ok(text: String) -> Value {
    json!({
        "content": [{ "type": "text", "text": text }],
        "isError": false
    })
}

fn tool_err(message: impl Into<String>) -> Value {
    json!({
        "content": [{ "type": "text", "text": message.into() }],
        "isError": true
    })
}

#[derive(Deserialize)]
struct RpcRequest {
    #[allow(dead_code)]
    jsonrpc: Option<String>,
    id: Option<Value>,
    method: String,
    #[serde(default)]
    params: Value,
}

pub async fn mcp_post(
    Extension(state): Extension<ServerState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let Some(token) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .filter(|s| !s.is_empty())
    else {
        return unauthorized(&state);
    };

    let Ok(Some(principal)) = state.db.lookup_mcp_access_token(&sha256_hex(token)).await else {
        return unauthorized(&state);
    };

    let req: RpcRequest = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(_) => {
            return json_resp(
                StatusCode::BAD_REQUEST,
                rpc_err(Value::Null, -32700, "Parse error"),
            );
        }
    };

    // Notifications carry no `id` and expect 202 Accepted with no body.
    let Some(id) = req.id else {
        let mut res = StatusCode::ACCEPTED.into_response();
        attach_cors(res.headers_mut());
        return res;
    };

    let payload = match req.method.as_str() {
        "initialize" => {
            let requested = req
                .params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or(SUPPORTED_VERSIONS[0]);
            let version = if SUPPORTED_VERSIONS.contains(&requested) {
                requested
            } else {
                SUPPORTED_VERSIONS[0]
            };
            rpc_ok(
                id,
                json!({
                    "protocolVersion": version,
                    "capabilities": {
                        "tools": { "listChanged": false }
                    },
                    "serverInfo": {
                        "name": "notioncal-mcp",
                        "version": env!("CARGO_PKG_VERSION"),
                    },
                    "instructions": "Manage calendars and events on the user's CalDAV account. Always call list_calendars first if you do not know which calendar to use. Provide ISO-8601 datetimes with a timezone offset (e.g. 2026-12-20T09:00:00+07:00), or YYYY-MM-DD with all_day=true.",
                }),
            )
        }
        "ping" => rpc_ok(id, json!({})),
        "tools/list" => rpc_ok(id, json!({ "tools": tool_definitions(&principal) })),
        "tools/call" => {
            let name = req.params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = req
                .params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            let result = dispatch_tool(&state, &principal, name, args).await;
            rpc_ok(id, result)
        }
        _ => rpc_err(id, -32601, "Method not found"),
    };

    json_resp(StatusCode::OK, payload)
}

fn can_write(principal: &McpTokenPrincipal) -> bool {
    principal.scope.split_whitespace().any(|s| s == SCOPE_WRITE)
}

pub fn tool_definitions(principal: &McpTokenPrincipal) -> Value {
    let mut tools = vec![
        json!({
            "name": "list_calendars",
            "description": "List all CalDAV calendars belonging to the signed-in account.",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            },
            "annotations": {
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false
            }
        }),
        json!({
            "name": "list_events",
            "description": "List calendar events overlapping a time window. Recurring events are expanded into individual occurrences.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "start": {
                        "type": "string",
                        "description": "Window start in ISO-8601 with timezone offset or Z (e.g. 2026-12-20T00:00:00+07:00)."
                    },
                    "end": {
                        "type": "string",
                        "description": "Window end in ISO-8601 with timezone offset or Z."
                    },
                    "calendar": {
                        "type": "string",
                        "description": "Optional calendar href, slug, or display name from list_calendars. Omit to query all calendars."
                    }
                },
                "required": ["start", "end"],
                "additionalProperties": false
            },
            "annotations": {
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false
            }
        }),
        json!({
            "name": "get_free_busy",
            "description": "Return merged busy time intervals across one or all calendars in a time window.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "start": {
                        "type": "string",
                        "description": "Window start in ISO-8601 with timezone offset or Z."
                    },
                    "end": {
                        "type": "string",
                        "description": "Window end in ISO-8601 with timezone offset or Z."
                    },
                    "calendar": {
                        "type": "string",
                        "description": "Optional calendar href, slug, or display name. Omit to check all calendars."
                    }
                },
                "required": ["start", "end"],
                "additionalProperties": false
            },
            "annotations": {
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false
            }
        }),
    ];

    if can_write(principal) {
        tools.push(json!({
            "name": "create_event",
            "description": "Create a new calendar event. Events created in a calendar synced with Notion will flow to Notion automatically.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "summary": { "type": "string", "description": "Event title." },
                    "start": {
                        "type": "string",
                        "description": "ISO-8601 datetime with offset (e.g. 2026-12-20T09:00:00+07:00), or YYYY-MM-DD when all_day is true."
                    },
                    "end": {
                        "type": "string",
                        "description": "ISO-8601 datetime with offset, or exclusive end date YYYY-MM-DD when all_day is true."
                    },
                    "calendar": {
                        "type": "string",
                        "description": "Calendar href, slug, or display name from list_calendars. Optional if the account has only one calendar."
                    },
                    "all_day": { "type": "boolean", "description": "Set true for all-day events using YYYY-MM-DD dates." },
                    "description": { "type": "string", "description": "Optional event notes." },
                    "location": { "type": "string", "description": "Optional location." },
                    "rrule": { "type": "string", "description": "Optional RFC 5545 RRULE (e.g. FREQ=WEEKLY;BYDAY=MO,WE;COUNT=10)." },
                    "reminder_minutes": { "type": "integer", "minimum": 0, "description": "Optional alert trigger minutes before start." }
                },
                "required": ["summary", "start", "end"],
                "additionalProperties": false
            },
            "annotations": {
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": false,
                "openWorldHint": false
            }
        }));
        tools.push(json!({
            "name": "update_event",
            "description": "Update an existing event by UID. Only supplied fields are changed; alarms and other properties are preserved.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "uid": { "type": "string", "description": "Event UID from list_events or create_event." },
                    "calendar": { "type": "string", "description": "Optional calendar href, slug, or display name." },
                    "summary": { "type": "string" },
                    "start": { "type": "string" },
                    "end": { "type": "string" },
                    "all_day": { "type": "boolean" },
                    "description": { "type": "string" },
                    "location": { "type": "string" },
                    "rrule": { "type": "string" }
                },
                "required": ["uid"],
                "additionalProperties": false
            },
            "annotations": {
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false
            }
        }));
        tools.push(json!({
            "name": "delete_event",
            "description": "Permanently delete a calendar event by UID.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "uid": { "type": "string", "description": "Event UID from list_events." },
                    "calendar": { "type": "string", "description": "Optional calendar href, slug, or display name." }
                },
                "required": ["uid"],
                "additionalProperties": false
            },
            "annotations": {
                "readOnlyHint": false,
                "destructiveHint": true,
                "idempotentHint": false,
                "openWorldHint": false
            }
        }));
    }

    Value::Array(tools)
}

async fn ensure_caldav_credentials(
    state: &ServerState,
    account_id: i64,
) -> Result<(String, String), String> {
    let account = state
        .db
        .account(account_id)
        .await
        .map_err(|e| format!("account lookup failed: {e}"))?
        .ok_or_else(|| "account not found".to_string())?;

    if let Some(username) = account.caldav_username {
        let password = state
            .caldav
            .password(&username)
            .await
            .map_err(|e| format!("could not read CalDAV credentials: {e}"))?;
        return Ok((username, password));
    }

    let username = format!("u{account_id}");
    let password = crate::oidc::readable_password();
    let claimed = state
        .db
        .claim_credential(account_id, &username)
        .await
        .map_err(|e| format!("could not claim CalDAV username: {e}"))?;

    if !claimed {
        let again = state
            .db
            .account(account_id)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "account vanished".to_string())?;
        let u = again.caldav_username.ok_or("missing CalDAV username")?;
        let p = state
            .caldav
            .password(&u)
            .await
            .map_err(|e| format!("could not read CalDAV credentials: {e}"))?;
        return Ok((u, p));
    }

    match state
        .caldav
        .create_principal(&username, &password, &account.email)
        .await
    {
        Ok(()) => Ok((username, password)),
        Err(crate::caldav_admin::Error::Conflict) => {
            state
                .caldav
                .set_password(&username, &password)
                .await
                .map_err(|e| format!("could not reconcile CalDAV principal: {e}"))?;
            Ok((username, password))
        }
        Err(e) => Err(format!("could not provision CalDAV account: {e}")),
    }
}

fn match_calendar<'a>(calendars: &'a [CalendarInfo], query: &str) -> Option<&'a CalendarInfo> {
    let q = query.trim();
    if q.is_empty() {
        return None;
    }
    let q_norm = q.trim_end_matches('/');
    calendars.iter().find(|c| {
        let h = c.href.trim_end_matches('/');
        let slug = h.rsplit('/').next().unwrap_or("");
        h == q_norm
            || q_norm.ends_with(h)
            || slug.eq_ignore_ascii_case(q_norm)
            || c.display_name.eq_ignore_ascii_case(q)
    })
}

async fn dispatch_tool(
    state: &ServerState,
    principal: &McpTokenPrincipal,
    name: &str,
    args: Value,
) -> Value {
    let (username, password) = match ensure_caldav_credentials(state, principal.account_id).await {
        Ok(c) => c,
        Err(e) => return tool_err(e),
    };
    let client = CaldavClient::new(&state.caldav_internal_url);

    match name {
        "list_calendars" => match client.list_calendars(&username, &password).await {
            Ok(cals) => {
                if cals.is_empty() {
                    return tool_ok(
                        json!({
                            "calendars": [],
                            "note": format!("No calendars yet. Create one or connect Notion at {}/me.", state.base_url.trim_end_matches('/'))
                        })
                        .to_string(),
                    );
                }
                let list: Vec<Value> = cals
                    .into_iter()
                    .map(|c| {
                        json!({
                            "calendar": c.href,
                            "name": c.display_name,
                            "ctag": c.ctag,
                        })
                    })
                    .collect();
                tool_ok(json!({ "calendars": list }).to_string())
            }
            Err(e) => tool_err(format!("list_calendars failed: {e}")),
        },

        "list_events" => {
            let Some(start) = args.get("start").and_then(Value::as_str) else {
                return tool_err("start is required");
            };
            let Some(end) = args.get("end").and_then(Value::as_str) else {
                return tool_err("end is required");
            };
            let (start_utc, end_utc) = match (to_ical_utc(start), to_ical_utc(end)) {
                (Ok(s), Ok(e)) => (s, e),
                (Err(e), _) | (_, Err(e)) => return tool_err(e),
            };
            let cals = match client.list_calendars(&username, &password).await {
                Ok(c) => c,
                Err(e) => return tool_err(format!("could not list calendars: {e}")),
            };
            let targets: Vec<&CalendarInfo> = match args.get("calendar").and_then(Value::as_str) {
                Some(q) => match match_calendar(&cals, q) {
                    Some(c) => vec![c],
                    None => return tool_err(format!("calendar not found: {q}")),
                },
                None => cals.iter().collect(),
            };

            let mut out = Vec::new();
            for cal in targets {
                match client
                    .query_events(&username, &password, &cal.href, &start_utc, &end_utc)
                    .await
                {
                    Ok(objs) => {
                        for obj in objs {
                            for ev in parse_vevents(&obj.ical) {
                                out.push(json!({
                                    "calendar": cal.href,
                                    "calendar_name": cal.display_name,
                                    "uid": ev.uid,
                                    "summary": ev.summary,
                                    "start": ev.start,
                                    "end": ev.end,
                                    "all_day": ev.all_day,
                                    "description": ev.description,
                                    "location": ev.location,
                                    "rrule": ev.rrule,
                                    "recurrence_id": ev.recurrence_id,
                                    "status": ev.status,
                                }));
                            }
                        }
                    }
                    Err(e) => return tool_err(format!("list_events failed on {}: {e}", cal.href)),
                }
            }
            tool_ok(json!({ "events": out }).to_string())
        }

        "get_free_busy" => {
            let Some(start) = args.get("start").and_then(Value::as_str) else {
                return tool_err("start is required");
            };
            let Some(end) = args.get("end").and_then(Value::as_str) else {
                return tool_err("end is required");
            };
            let (start_utc, end_utc) = match (to_ical_utc(start), to_ical_utc(end)) {
                (Ok(s), Ok(e)) => (s, e),
                (Err(e), _) | (_, Err(e)) => return tool_err(e),
            };
            let cals = match client.list_calendars(&username, &password).await {
                Ok(c) => c,
                Err(e) => return tool_err(format!("could not list calendars: {e}")),
            };
            let targets: Vec<&CalendarInfo> = match args.get("calendar").and_then(Value::as_str) {
                Some(q) => match match_calendar(&cals, q) {
                    Some(c) => vec![c],
                    None => return tool_err(format!("calendar not found: {q}")),
                },
                None => cals.iter().collect(),
            };

            let mut busy = Vec::new();
            for cal in targets {
                match client
                    .free_busy(&username, &password, &cal.href, &start_utc, &end_utc)
                    .await
                {
                    Ok(periods) => {
                        for p in periods {
                            busy.push(json!({
                                "calendar": cal.href,
                                "calendar_name": cal.display_name,
                                "start": p.start,
                                "end": p.end,
                            }));
                        }
                    }
                    Err(e) => {
                        return tool_err(format!("get_free_busy failed on {}: {e}", cal.href))
                    }
                }
            }
            tool_ok(json!({ "busy": busy }).to_string())
        }

        "create_event" => {
            if !can_write(principal) {
                return tool_err("this token is read-only");
            }
            let Some(summary) = args.get("summary").and_then(Value::as_str) else {
                return tool_err("summary is required");
            };
            let Some(start) = args.get("start").and_then(Value::as_str) else {
                return tool_err("start is required");
            };
            let Some(end) = args.get("end").and_then(Value::as_str) else {
                return tool_err("end is required");
            };
            let all_day = args
                .get("all_day")
                .and_then(Value::as_bool)
                .unwrap_or(false);

            let cals = match client.list_calendars(&username, &password).await {
                Ok(c) => c,
                Err(e) => return tool_err(format!("could not list calendars: {e}")),
            };
            let target = match args.get("calendar").and_then(Value::as_str) {
                Some(q) => match match_calendar(&cals, q) {
                    Some(c) => c,
                    None => return tool_err(format!("calendar not found: {q}")),
                },
                None if cals.len() == 1 => &cals[0],
                None if cals.is_empty() => {
                    return tool_err(format!(
                        "no calendars exist yet; create one or connect Notion at {}/me",
                        state.base_url.trim_end_matches('/')
                    ));
                }
                None => {
                    let names: Vec<String> = cals
                        .iter()
                        .map(|c| format!("{} ({})", c.display_name, c.href))
                        .collect();
                    return tool_err(format!(
                        "multiple calendars exist; specify `calendar`: {}",
                        names.join(", ")
                    ));
                }
            };

            let uid = uuid::Uuid::new_v4().to_string();
            let ical = match build_vevent(&NewEvent {
                uid: uid.clone(),
                summary: summary.to_string(),
                start: start.to_string(),
                end: end.to_string(),
                all_day,
                description: args
                    .get("description")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                location: args
                    .get("location")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                rrule: args
                    .get("rrule")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                reminder_minutes: args
                    .get("reminder_minutes")
                    .and_then(Value::as_u64)
                    .and_then(|v| u32::try_from(v).ok()),
            }) {
                Ok(i) => i,
                Err(e) => return tool_err(e),
            };

            let href = format!("{}/{uid}.ics", target.href.trim_end_matches('/'));
            match client
                .put_event(&username, &password, &href, &ical, None, true)
                .await
            {
                Ok(_) => tool_ok(
                    json!({
                        "uid": uid,
                        "calendar": target.href,
                        "calendar_name": target.display_name,
                        "summary": summary.trim(),
                        "start": start,
                        "end": end,
                        "all_day": all_day,
                    })
                    .to_string(),
                ),
                Err(e) => tool_err(format!("create_event failed: {e}")),
            }
        }

        "update_event" => {
            if !can_write(principal) {
                return tool_err("this token is read-only");
            }
            let Some(uid) = args.get("uid").and_then(Value::as_str) else {
                return tool_err("uid is required");
            };
            let cals = match client.list_calendars(&username, &password).await {
                Ok(c) => c,
                Err(e) => return tool_err(format!("could not list calendars: {e}")),
            };
            let search: Vec<&CalendarInfo> = match args.get("calendar").and_then(Value::as_str) {
                Some(q) => match match_calendar(&cals, q) {
                    Some(c) => vec![c],
                    None => return tool_err(format!("calendar not found: {q}")),
                },
                None => cals.iter().collect(),
            };

            let mut found = None;
            for cal in search {
                match client
                    .find_event_by_uid(&username, &password, &cal.href, uid)
                    .await
                {
                    Ok(Some(obj)) => {
                        found = Some((cal, obj));
                        break;
                    }
                    Ok(None) => {}
                    Err(e) => return tool_err(format!("lookup failed on {}: {e}", cal.href)),
                }
            }
            let Some((cal, obj)) = found else {
                return tool_err(format!("event not found: {uid}"));
            };

            let patch = EventPatch {
                summary: args
                    .get("summary")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                start: args
                    .get("start")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                end: args.get("end").and_then(Value::as_str).map(str::to_string),
                all_day: args.get("all_day").and_then(Value::as_bool),
                description: args
                    .get("description")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                location: args
                    .get("location")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                rrule: args
                    .get("rrule")
                    .and_then(Value::as_str)
                    .map(str::to_string),
            };
            let updated_ical = match patch_vevent(&obj.ical, &patch) {
                Ok(i) => i,
                Err(e) => return tool_err(e),
            };

            match client
                .put_event(
                    &username,
                    &password,
                    &obj.href,
                    &updated_ical,
                    obj.etag.as_deref(),
                    false,
                )
                .await
            {
                Ok(_) => {
                    let parsed = parse_vevents(&updated_ical).into_iter().next();
                    tool_ok(
                        json!({
                            "updated": true,
                            "calendar": cal.href,
                            "event": parsed,
                        })
                        .to_string(),
                    )
                }
                Err(e) => tool_err(format!("update_event failed: {e}")),
            }
        }

        "delete_event" => {
            if !can_write(principal) {
                return tool_err("this token is read-only");
            }
            let Some(uid) = args.get("uid").and_then(Value::as_str) else {
                return tool_err("uid is required");
            };
            let cals = match client.list_calendars(&username, &password).await {
                Ok(c) => c,
                Err(e) => return tool_err(format!("could not list calendars: {e}")),
            };
            let search: Vec<&CalendarInfo> = match args.get("calendar").and_then(Value::as_str) {
                Some(q) => match match_calendar(&cals, q) {
                    Some(c) => vec![c],
                    None => return tool_err(format!("calendar not found: {q}")),
                },
                None => cals.iter().collect(),
            };

            let mut found = None;
            for cal in search {
                match client
                    .find_event_by_uid(&username, &password, &cal.href, uid)
                    .await
                {
                    Ok(Some(obj)) => {
                        found = Some((cal, obj));
                        break;
                    }
                    Ok(None) => {}
                    Err(e) => return tool_err(format!("lookup failed on {}: {e}", cal.href)),
                }
            }
            let Some((cal, obj)) = found else {
                return tool_err(format!("event not found: {uid}"));
            };

            match client
                .delete_event(&username, &password, &obj.href, obj.etag.as_deref())
                .await
            {
                Ok(()) => tool_ok(
                    json!({
                        "deleted": true,
                        "uid": uid,
                        "calendar": cal.href,
                    })
                    .to_string(),
                ),
                Err(e) => tool_err(format!("delete_event failed: {e}")),
            }
        }

        other => tool_err(format!("unknown tool: {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn match_calendar_accepts_href_slug_or_display_name() {
        let cals = vec![CalendarInfo {
            href: "/calendars/u1/work/".into(),
            display_name: "Team Work".into(),
            ctag: None,
        }];
        assert!(match_calendar(&cals, "/calendars/u1/work/").is_some());
        assert!(match_calendar(&cals, "/calendars/u1/work").is_some());
        assert!(match_calendar(&cals, "https://caldav.opendiy.vn/calendars/u1/work/").is_some());
        assert!(match_calendar(&cals, "work").is_some());
        assert!(match_calendar(&cals, "team work").is_some());
        assert!(match_calendar(&cals, "other").is_none());
    }

    #[test]
    fn read_only_token_hides_write_tools() {
        let ro = McpTokenPrincipal {
            token_id: 1,
            account_id: 1,
            client_id: "c".into(),
            scope: SCOPE_READ.into(),
        };
        let defs = tool_definitions(&ro);
        let names: Vec<&str> = defs
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t.get("name").and_then(Value::as_str))
            .collect();
        assert_eq!(
            names,
            vec!["list_calendars", "list_events", "get_free_busy"]
        );
    }
}
