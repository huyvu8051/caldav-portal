//! What the bridge did, filed under the calendar it happened to.
//!
//! Split per calendar rather than one merged timeline. A merged list answers
//! "did my edit arrive" and nothing else: a calendar that has synced nothing
//! simply has no lines in it, which looks exactly like a calendar that is
//! working and quiet. Split, silence has a heading of its own and is
//! visible.
//!
//! Every linked calendar gets a section whether or not it has any activity,
//! and each is given its own allowance of rows, so a busy calendar cannot
//! push a quiet one out of the window.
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

/// Lines per calendar. The bridge keeps 200 of them; this is one screen's
/// worth of "what just happened to *this* calendar", which is the question
/// the page is now shaped around.
const SHOWN: i64 = 50;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Line {
    pub when: String,
    /// "Notion → calendar" or "Calendar → Notion", already resolved: the
    /// stored value is an identifier and this is a page someone reads.
    pub direction: String,
    pub action: String,
    pub summary: String,
    pub detail: String,
}

/// One calendar's section.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CalendarLog {
    pub name: String,
    /// The collection's last path segment. Shown because two calendars
    /// duplicated from one template can carry the same name, and then the
    /// heading alone does not say which section is which.
    pub slug: String,
    pub lines: Vec<Line>,
}

#[server]
pub async fn recent() -> Result<Option<Vec<CalendarLog>>, ServerFnError> {
    use chrono::Utc;
    let Some((server, account_id)) = crate::pages::me::session().await? else {
        return Ok(None);
    };
    // Both, because the two answer different halves. The events say what
    // happened; the links say what *should* be happening, and a calendar
    // with no events at all only appears in the second.
    let links = server
        .db
        .pairs(account_id)
        .await
        .map_err(|e| ServerFnError::new(format!("could not list calendars: {e}")))?;
    let rows = server
        .db
        .sync_events(account_id, SHOWN)
        .await
        .map_err(|e| ServerFnError::new(format!("could not read the sync log: {e}")))?;

    let now = Utc::now();
    let lines: Vec<(String, Line)> = rows
        .into_iter()
        .map(|e| {
            (
                e.calendar_uri,
                Line {
                    when: ago(now - e.at),
                    direction: match e.direction.as_str() {
                        "calendar_to_notion" => "Calendar → Notion".into(),
                        "notion_to_calendar" => "Notion → calendar".into(),
                        // Not hidden behind a catch-all label: an unknown
                        // direction means the bridge writes something this
                        // page has not been taught, and saying so is more
                        // use than printing a confident wrong arrow.
                        other => other.to_string(),
                    },
                    action: e.action,
                    summary: e.summary.unwrap_or_default(),
                    detail: e.detail.unwrap_or_default(),
                },
            )
        })
        .collect();

    // Named by the calendar, keyed by it too. `sync_event.calendar_uri` is
    // the destination's `external_id`, which is what the bridge files every
    // row under.
    let order: Vec<(String, String)> = links
        .into_iter()
        .map(|p| {
            let name = if p.target.display_name.is_empty() {
                p.source.display_name
            } else {
                p.target.display_name
            };
            (name, p.target.external_id)
        })
        .collect();
    Ok(Some(group(&order, lines)))
}

/// Files each line under its calendar, keeping every calendar.
///
/// Split out from the server function so the grouping can be tested without
/// a database -- the empty-calendar case is the one worth a test, and it is
/// precisely the case no fixture full of events would produce.
///
/// Order follows `order`, which is `/me`'s order, so the two pages list the
/// same calendars the same way round.
#[cfg(feature = "ssr")]
fn group(order: &[(String, String)], lines: Vec<(String, Line)>) -> Vec<CalendarLog> {
    use std::collections::HashMap;
    let mut by_uri: HashMap<String, Vec<Line>> = HashMap::new();
    for (uri, line) in lines {
        by_uri.entry(uri).or_default().push(line);
    }
    order
        .iter()
        .map(|(name, uri)| CalendarLog {
            name: name.clone(),
            slug: slug(uri),
            // Absent means no activity, which is a section with nothing in
            // it rather than no section.
            lines: by_uri.remove(uri).unwrap_or_default(),
        })
        .collect()
}

/// The collection's last path segment.
///
/// `/calendars/u11/notion-abc123/` -> `notion-abc123`. Trailing slash
/// tolerated because caldav-rs writes collection URIs with one and the
/// portal stores what it was given.
#[cfg(feature = "ssr")]
fn slug(uri: &str) -> String {
    let trimmed = uri.trim_end_matches('/');
    // rsplit always yields at least once, so the fallback is unreachable --
    // it is there so this cannot panic on a URI shape nobody predicted.
    trimmed.rsplit('/').next().unwrap_or(trimmed).to_string()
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
            "The most recent changes the bridge carried, newest first, per calendar."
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
                    // No calendars at all is a different fact from
                    // calendars with no activity, and only the first means
                    // there is nothing to set up yet.
                    Ok(Some(cals)) if cals.is_empty() => view! {
                        <p data-testid="empty" class="text-body text-ink-48">
                            "No calendars linked yet. Connect a Notion database "
                            "and its activity will appear here."
                        </p>
                    }.into_any(),
                    Ok(Some(cals)) => view! {
                        <div class="flex flex-col gap-8">
                            <For each=move || cals.clone() key=|c| c.slug.clone() let:c>
                                <section data-testid="calendar-section">
                                    <h2 class="text-body font-semibold text-ink px-1">
                                        {c.name.clone()}
                                    </h2>
                                    // The slug, because two calendars
                                    // duplicated from one template share a
                                    // name and the heading alone would not
                                    // say which section is which.
                                    <p class="text-caption text-ink-48 px-1 mb-2 break-all
                                              font-mono">
                                        {c.slug.clone()}
                                    </p>
                                    {if c.lines.is_empty() {
                                        view! {
                                            // Says what to expect rather than
                                            // only that there is nothing: a
                                            // quiet calendar that works looks
                                            // identical to a broken one.
                                            <p
                                                data-testid="calendar-empty"
                                                class="text-caption text-ink-48 px-1"
                                            >
                                                "Nothing yet. Edit an event here or in Notion "
                                                "and it will appear within a minute."
                                            </p>
                                        }.into_any()
                                    } else {
                                        view! {
                                            <div class="rounded-lg bg-canvas border border-hairline
                                                        divide-y divide-divider-soft">
                                                <For
                                                    each={
                                                        let lines = c.lines.clone();
                                                        move || lines.clone()
                                                    }
                                                    key=|l| (
                                                        l.when.clone(),
                                                        l.summary.clone(),
                                                        l.action.clone(),
                                                    )
                                                    let:l
                                                >
                                                    <div data-testid="sync-line" class="px-4 py-3">
                                                        <div class="flex items-baseline
                                                                    justify-between gap-3">
                                                            <span class="text-body text-ink">
                                                                {if l.summary.is_empty() {
                                                                    "(untitled)".to_string()
                                                                } else {
                                                                    l.summary.clone()
                                                                }}
                                                            </span>
                                                            <span class="text-fine text-ink-48
                                                                         whitespace-nowrap">
                                                                {l.when.clone()}
                                                            </span>
                                                        </div>
                                                        // The calendar's name is gone from
                                                        // here: the heading above says it,
                                                        // and repeating it on every line
                                                        // crowds out the two facts that do
                                                        // vary.
                                                        <div class="text-caption text-ink-48">
                                                            {format!("{} · {}", l.direction, l.action)}
                                                        </div>
                                                        <Show when={
                                                            let has = !l.detail.is_empty();
                                                            move || has
                                                        }>
                                                            <p class="text-caption text-ink mt-1
                                                                      break-words">
                                                                {l.detail.clone()}
                                                            </p>
                                                        </Show>
                                                    </div>
                                                </For>
                                            </div>
                                        }.into_any()
                                    }}
                                </section>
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
mod grouping {
    use super::{group, slug, CalendarLog, Line};

    fn line(summary: &str) -> Line {
        Line {
            when: "just now".into(),
            direction: "Notion → calendar".into(),
            action: "updated".into(),
            summary: summary.into(),
            detail: String::new(),
        }
    }

    fn order(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(n, u)| (n.to_string(), u.to_string()))
            .collect()
    }

    fn summaries(c: &CalendarLog) -> Vec<String> {
        c.lines.iter().map(|l| l.summary.clone()).collect()
    }

    #[test]
    fn each_line_is_filed_under_its_own_calendar() {
        let got = group(
            &order(&[("Work", "/c/u1/work/"), ("Home", "/c/u1/home/")]),
            vec![
                ("/c/u1/home/".into(), line("groceries")),
                ("/c/u1/work/".into(), line("standup")),
                ("/c/u1/home/".into(), line("bins")),
            ],
        );
        assert_eq!(got.len(), 2);
        assert_eq!(summaries(&got[0]), ["standup"]);
        assert_eq!(summaries(&got[1]), ["groceries", "bins"]);
    }

    #[test]
    fn a_calendar_with_no_activity_still_gets_a_section() {
        // The reason the page is split. Merged, a calendar that has never
        // synced is indistinguishable from one that is working and quiet;
        // here it is a heading with nothing under it, which is the fact.
        let got = group(
            &order(&[("Busy", "/c/u1/busy/"), ("Silent", "/c/u1/silent/")]),
            vec![("/c/u1/busy/".into(), line("standup"))],
        );
        assert_eq!(got.len(), 2);
        assert_eq!(got[1].name, "Silent");
        assert!(got[1].lines.is_empty());
    }

    #[test]
    fn calendars_keep_the_order_they_were_given() {
        // `/me` lists by created_at. Re-sorting here -- by name, or by
        // whichever synced last -- would make the two pages disagree about
        // which calendar is which while someone is comparing them.
        let got = group(
            &order(&[("Zulu", "/c/u1/z/"), ("Alpha", "/c/u1/a/")]),
            vec![],
        );
        assert_eq!(
            got.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
            ["Zulu", "Alpha"]
        );
    }

    #[test]
    fn two_calendars_sharing_a_name_stay_apart() {
        // A template duplicated twice. The name is not the key; the
        // collection is, and the slug is what tells the sections apart.
        let got = group(
            &order(&[("Tasks", "/c/u1/one/"), ("Tasks", "/c/u1/two/")]),
            vec![
                ("/c/u1/two/".into(), line("second")),
                ("/c/u1/one/".into(), line("first")),
            ],
        );
        assert_eq!(summaries(&got[0]), ["first"]);
        assert_eq!(summaries(&got[1]), ["second"]);
        assert_ne!(got[0].slug, got[1].slug);
    }

    #[test]
    fn the_slug_is_the_collection_segment() {
        assert_eq!(slug("/calendars/u11/notion-abc123/"), "notion-abc123");
        assert_eq!(slug("/calendars/u11/notion-abc123"), "notion-abc123");
        assert_eq!(slug("solo"), "solo");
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
