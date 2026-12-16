//! The setup guide.
//!
//! Adapted from `notion-ical-sync`'s `guide.rs`, which has eight steps. Three
//! of them describe things this portal does not do, and were dropped rather
//! than reworded:
//!
//! - **"Choose which columns to sync."** That app lets you point an existing
//!   Notion database at the service and then say which column is the date,
//!   which is the title, and so on. This one creates the database from a
//!   template, so the columns are already the right ones and there is nothing
//!   to map. Keeping the step would describe a screen that does not exist.
//! - **"Or just use the built-in calendar."** There is no browser calendar
//!   here.
//! - The old step 1 says you pick a database on Notion's page. Here Notion
//!   duplicates a template and the portal links what comes back, which is a
//!   different interaction and reads wrong if copied.
//!
//! No screenshots. The old guide embeds eight images from `/static/guide/`;
//! none of them show this product, and a guide illustrated with pictures of a
//! different app is worse than one with none.

use crate::ui::{Column, ServerLink};
use leptos::prelude::*;
use leptos_meta::Title;
use leptos_router::components::A;

#[component]
fn Step(number: u8, #[prop(into)] title: String, children: Children) -> impl IntoView {
    view! {
        <section class="mb-10">
            <h2 class="text-headline font-semibold mb-3 flex items-center gap-3">
                <span class="inline-flex items-center justify-center w-7 h-7 shrink-0
                             rounded-full bg-action text-canvas text-caption font-semibold">
                    {number.to_string()}
                </span>
                {title}
            </h2>
            <div class="text-body space-y-3">{children()}</div>
        </section>
    }
}

/// A setting whose exact value matters, called out so it is not skimmed past.
#[component]
fn Note(children: Children) -> impl IntoView {
    view! {
        <p class="rounded-lg bg-parchment p-4 text-caption text-ink-48">{children()}</p>
    }
}

#[component]
pub fn Guide() -> impl IntoView {
    view! {
        <Column class="py-8">
            <Title text="Setup guide"/>
            <h1 class="text-title font-semibold mb-2">"Setup guide"</h1>
            <p class="text-body text-ink-48 mb-10">
                "From a Notion database to events on your phone, step by step."
            </p>

            <Step number=1 title="Sign in">
                <p>
                    "Use "
                    <ServerLink
                        href="/signin"
                        label="Log in / Sign up"
                        testid="guide-signin"
                        class="text-action no-underline"
                    />
                    ". Accounts are created on the same screen — there is no separate
                     sign-up to find."
                </p>
            </Step>

            <Step number=2 title="Connect Notion">
                <p>
                    "On "
                    <A href="/me" attr:class="text-action no-underline">"Your calendars"</A>
                    ", choose to connect a database. Notion asks you to confirm, then
                     duplicates a calendar template into your workspace and hands it back."
                </p>
                <p>
                    "You do not pick an existing database. The template already has the
                     columns this service reads, which is why there is nothing to configure
                     afterwards."
                </p>
                <p>
                    "Each database you connect becomes its own calendar. Connect as many as
                     you like; they share one set of credentials."
                </p>
            </Step>

            <Step number=3 title="Copy your CalDAV details">
                <p>
                    <A href="/me" attr:class="text-action no-underline">"Your calendars"</A>
                    " shows three things: a server address, a username, and a password. Each
                     has a copy button, because every one of them gets typed into a phone."
                </p>
                <p>
                    "The password is shown every time you return, so there is nothing to
                     write down. If you ever need a different one, rotate it from that page
                     — the old one stops working immediately."
                </p>
            </Step>

            <Step number=4 title="Apple: iPhone, iPad, Mac">
                <p>
                    <b>"Settings → Calendar → Accounts → Add Account → Other → Add CalDAV
                       Account"</b>
                    ". On a Mac it is "
                    <b>"Calendar → Add Account → Other CalDAV Account"</b>
                    ", with Account Type set to Manual."
                </p>
                <p>"Server, username and password are the three values from step 3."</p>
                <Note>
                    <b>"Leave SSL on."</b>
                    " Apple's calendar clients will not send a password over an unencrypted
                     connection, and they refuse silently — the account simply fails to
                     verify, with nothing said about why. If you are pointing at a server of
                     your own over plain HTTP, that is the reason it will not connect."
                </Note>
            </Step>

            <Step number=5 title="Android: DAVx5">
                <p>
                    "Install DAVx5, then "
                    <b>"+ → Login with URL and user name"</b>
                    ", using the same three values."
                </p>
                <Note>
                    "Android asks for calendar permission separately, and DAVx5 cannot write
                     anything without it. If the account appears but no calendar shows up,
                     grant "
                    <b>"Calendar"</b>
                    " permission to DAVx5 and sync again — the first sync fails quietly
                     otherwise."
                </Note>
            </Step>

            <Step number=6 title="Everything else">
                <p>
                    "Thunderbird, Evolution, vdirsyncer and anything else that speaks CalDAV
                     work with the same three values. Clients that ask only for a server
                     address will find the calendars themselves."
                </p>
                <p class="text-ink-48">
                    "Google Calendar is not one of them: it does not subscribe to other
                     people's CalDAV servers, in either direction. Use any of the apps above
                     on the same device instead."
                </p>
            </Step>

            <Step number=7 title="AI assistants: ChatGPT, Claude, Cursor">
                <p>
                    "For "
                    <b>"ChatGPT"</b>
                    " or "
                    <b>"Claude.ai"</b>
                    ", copy the "
                    <b>"MCP server URL"</b>
                    " from "
                    <A href="/me" attr:class="text-action no-underline">"Your calendars"</A>
                    " and add it as a custom OAuth connector. Sign in with this account and approve access."
                </p>
                <p>
                    "For "
                    <b>"Claude Desktop, Cursor, or VS Code"</b>
                    ", copy the ready-to-paste "
                    <code class="font-mono text-caption">"caldav-mcp"</code>
                    " config block from "
                    <A href="/me" attr:class="text-action no-underline">"Your calendars"</A>
                    " into your MCP config file (requires Node.js)."
                </p>
                <Note>
                    "Events created by an AI assistant in a calendar synced with Notion flow back to Notion automatically. You can revoke any remote AI connection from "
                    <A href="/me" attr:class="text-action no-underline">"Your calendars"</A>
                    "."
                </Note>
            </Step>

            <Step number=8 title="When something stops syncing">
                <p>
                    "If Notion revokes access — you removed the integration, or the workspace
                     changed hands — the affected calendars stop updating and "
                    <A href="/me" attr:class="text-action no-underline">"Your calendars"</A>
                    " says so. Reconnecting from that page repairs it without touching
                     anything on your phone."
                </p>
            </Step>

            <div class="mt-10">
                <A
                    href="/me"
                    attr:role="button"
                    attr:class="w-full h-12 inline-flex items-center justify-center rounded-full
                                bg-action text-canvas text-body font-semibold no-underline"
                >
                    "Go to your calendars"
                </A>
            </div>
        </Column>
    }
}
