//! What the bridge did, in order.
//!
//! One timeline across every calendar rather than one list per calendar:
//! somebody opening this has just edited one thing and wants to know whether
//! it arrived, not to choose which list to look in first.
//!
//! Each line says which way it went. That is the whole point -- "the page
//! changed and the calendar was written" and "the calendar changed and the
//! page was written" are different facts, and when a round trip stalls, the
//! direction of the last line is what says where.

use crate::ui::{Column, ServerLink};
use leptos::prelude::*;
use leptos_meta::Title;
use leptos_router::components::A;
use serde::{Deserialize, Serialize};

/// How many lines the page shows. The bridge keeps 200 per calendar; this is
/// one screen's worth of "what just happened", which is the question.
const SHOWN: i64 = 100;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Line {
    pub when: String,
    pub calendar: String,
    /// "Notion → calendar" or "Calendar → Notion", already resolved: the
    /// stored value is an identifier and this is a page someone reads.
    pub direction: String,
    pub action: String,
    pub summary: String,
    pub detail: String,
}

#[server]
pub async fn recent() -> Result<Option<Vec<Line>>, ServerFnError> {
    use chrono::Utc;
    let Some((server, account_id)) = crate::pages::me::session().await? else {
        return Ok(None);
    };
    let rows = server
        .db
        .sync_events(account_id, SHOWN)
        .await
        .map_err(|e| ServerFnError::new(format!("could not read the sync log: {e}")))?;

    let now = Utc::now();
    Ok(Some(
        rows.into_iter()
            .map(|e| Line {
                when: ago(now - e.at),
                calendar: e.calendar,
                direction: match e.direction.as_str() {
                    "calendar_to_notion" => "Calendar → Notion".into(),
                    "notion_to_calendar" => "Notion → calendar".into(),
                    // Not hidden behind a catch-all label: an unknown
                    // direction means the bridge writes something this page
                    // has not been taught, and saying so is more use than
                    // printing a confident wrong arrow.
                    other => other.to_string(),
                },
                action: e.action,
                summary: e.summary.unwrap_or_default(),
                detail: e.detail.unwrap_or_default(),
            })
            .collect(),
    ))
}

/// "4 minutes ago", resolved on the server.
///
/// On the server because the client has its own clock and it is frequently
/// wrong -- a phone a few minutes out would render "in 3 minutes" for a
/// thing that already happened.
#[cfg(feature = "ssr")]
fn ago(d: chrono::TimeDelta) -> String {
    let s = d.num_seconds().max(0);
    match s {
        0..=59 => "just now".to_string(),
        60..=3599 => format!("{} min ago", s / 60),
        3600..=86399 => format!("{} h ago", s / 3600),
        _ => format!("{} days ago", s / 86400),
    }
}

#[component]
pub fn SyncLog() -> impl IntoView {
    let lines = Resource::new(|| (), |_| recent());
    view! {
      <Column class="py-8">
        <Title text="Sync activity"/>
        <h1 class="text-title font-semibold mb-2">"Sync activity"</h1>
        <p class="text-body text-ink-48 mb-6">
            "The most recent changes the bridge carried, newest first."
        </p>
        <Suspense fallback=|| view! { <p class="text-body text-ink-48">"Loading…"</p> }>
            {move || Suspend::new(async move {
                match lines.await {
                    Err(e) => view! {
                        <p data-testid="error" class="text-body text-ink-48">{e.to_string()}</p>
                    }.into_any(),
                    Ok(None) => view! {
                        <ServerLink
                            href="/signin"
                            label="Sign in"
                            testid="signin"
                            button=true
                            class="w-full h-12 inline-flex items-center justify-center
                                   rounded-full bg-action text-canvas text-body
                                   font-semibold no-underline"
                        />
                    }.into_any(),
                    Ok(Some(rows)) if rows.is_empty() => view! {
                        // Says what to expect rather than only that there is
                        // nothing: an empty log on a working setup is normal
                        // and looks identical to a broken one.
                        <p data-testid="empty" class="text-body text-ink-48">
                            "Nothing yet. Edit an event in Notion or in your calendar app "
                            "and it will appear here within a minute."
                        </p>
                    }.into_any(),
                    Ok(Some(rows)) => view! {
                        <div class="rounded-lg bg-canvas border border-hairline
                                    divide-y divide-divider-soft">
                            <For each=move || rows.clone() key=|l| (l.when.clone(), l.summary.clone(), l.action.clone()) let:l>
                                <div data-testid="sync-line" class="px-4 py-3">
                                    <div class="flex items-baseline justify-between gap-3">
                                        <span class="text-body text-ink">
                                            {if l.summary.is_empty() {
                                                "(untitled)".to_string()
                                            } else {
                                                l.summary.clone()
                                            }}
                                        </span>
                                        <span class="text-fine text-ink-48 whitespace-nowrap">
                                            {l.when.clone()}
                                        </span>
                                    </div>
                                    <div class="text-caption text-ink-48">
                                        {format!("{} · {} · {}", l.direction, l.action, l.calendar)}
                                    </div>
                                    <Show when={
                                        let has = !l.detail.is_empty();
                                        move || has
                                    }>
                                        <p class="text-caption text-ink mt-1 break-words">
                                            {l.detail.clone()}
                                        </p>
                                    </Show>
                                </div>
                            </For>
                        </div>
                    }.into_any(),
                }
            })}
        </Suspense>
        <div class="mt-10">
            <A
                href="/me"
                attr:role="button"
                attr:class="w-full h-12 inline-flex items-center justify-center rounded-full
                            bg-canvas border border-hairline text-action text-body no-underline"
            >
                "Back"
            </A>
        </div>
      </Column>
    }
}

#[cfg(all(test, feature = "ssr"))]
mod tests {
    use super::ago;
    use chrono::TimeDelta;

    #[test]
    fn it_reads_as_elapsed_time() {
        assert_eq!(ago(TimeDelta::seconds(5)), "just now");
        assert_eq!(ago(TimeDelta::seconds(600)), "10 min ago");
        assert_eq!(ago(TimeDelta::seconds(7200)), "2 h ago");
        assert_eq!(ago(TimeDelta::seconds(172800)), "2 days ago");
    }

    #[test]
    fn a_clock_running_backwards_does_not_print_the_future() {
        // The portal's clock and the bridge's are different machines. A row
        // written a second in "the future" must read as just now, not as a
        // negative age.
        assert_eq!(ago(TimeDelta::seconds(-30)), "just now");
    }
}
