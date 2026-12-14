//! Landing, privacy and terms.
//!
//! Adapted from `notion-caldav-saas`, not copied. Three things in that text
//! are false about this service, and a policy page that misdescribes what a
//! service does is worse than none:
//!
//! - it says CalDAV passwords are stored only as an argon2 hash and shown
//!   once. Here the plaintext is stored on purpose -- in the calendar
//!   server, which is the single copy -- so that it can be shown again. That
//!   is a disclosure, so it is disclosed.
//! - it describes Paddle, card handling and a merchant of record. True here
//!   again as of the billing work: Paddle is the merchant of record, so card
//!   details never reach this service.
//!
//! What carries across is the structure and the parts that are still true.
//! All three pages state how payment and credentials are handled, so a
//! change to either must change this file in the same commit.
//!
//! The refund window, the trial length and the quota are stated here as
//! numbers. They are `billing.rs`'s `TRIAL_MONTHS` and `FREE_EVENT_QUOTA`
//! and the Paddle price; changing one without the other publishes a promise
//! the code does not keep.

use crate::ui::{Column, ServerLink};
use leptos::prelude::*;
use leptos_meta::Title;
use leptos_router::components::A;

/// The shell every prose page shares: one column, generous leading, the same
/// type ladder as the rest of the app.
#[component]
fn Prose(#[prop(into)] title: String, children: Children) -> impl IntoView {
    view! {
      <Column class="py-8">
        <Title text=title.clone()/>
        <h1 class="text-title font-semibold mb-6">{title}</h1>
        <div class="text-body space-y-4">{children()}</div>
        <div class="mt-10">
            <A
                href="/"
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

#[component]
fn Heading(#[prop(into)] text: String) -> impl IntoView {
    view! { <h2 class="text-tagline font-semibold mt-8 mb-2">{text}</h2> }
}

#[component]
fn Muted(children: Children) -> impl IntoView {
    view! { <p class="text-ink-48">{children()}</p> }
}

/// Structured data, so a search result shows what this is rather than the
/// first forty words of the page.
///
/// `offers` is still omitted: a crawler repeats whatever price is declared
/// here, so it stays out until there is a fixed public price to declare. The
/// six-month trial is stated in the description instead, where it can be
/// corrected without a structured-data claim going stale in search results.
const JSON_LD: &str = r##"{
  "@context": "https://schema.org",
  "@type": "SoftwareApplication",
  "name": "NotionCal",
  "url": "https://notion-caldav-portal.opendiy.vn/",
  "applicationCategory": "BusinessApplication",
  "operatingSystem": "Web, iOS, Android",
  "description": "Sync your Notion database with Apple Calendar, Google Calendar, or any CalDAV app. Two-way editing. Free for the first 6 months."
}"##;

#[component]
pub fn Landing() -> impl IntoView {
    view! {
        <Title text="NotionCal - Sync Notion with your Calendar"/>
        <script type="application/ld+json" inner_html=JSON_LD></script>

        <section class="bg-parchment pt-20 pb-16">
            <Column>
                // The badge is a pill of text, not a coloured chip: the
                // accent is reserved for what can be pressed.
                <div class="inline-flex items-center gap-2 h-9 px-4 rounded-full
                            bg-canvas border border-hairline text-caption text-ink-48 mb-6">
                    <span class="material-symbols-outlined text-[16px]" aria-hidden="true">"sync"</span>
                    "Two-way sync"
                </div>
                <h1 class="text-[40px] leading-[1.08] tracking-[-0.4px] font-semibold mb-4">
                    "Turn your Notion database into an online calendar"
                </h1>
                <p class="text-tagline text-ink-48 mb-8">
                    "Sync your Notion workspace with Apple Calendar, Google Calendar, or any
                     CalDAV app. Edit freely from either side."
                </p>
                <ServerLink
                    href="/signin"
                    label="Log in / Sign up"
                    testid="signin"
                    button=true
                    class="w-full h-12 inline-flex items-center justify-center rounded-full
                           bg-action text-canvas text-body font-semibold no-underline"
                />
            </Column>
        </section>

        <section class="bg-tile-1 text-on-dark py-20">
            <Column>
                <div class="text-caption text-ink-on-dark mb-2">"A simple process"</div>
                <h2 class="text-[28px] leading-[1.14] tracking-[-0.28px] font-semibold mb-8">
                    "Start syncing your data in just 3 steps"
                </h2>
                <div class="space-y-7">
                    <DarkStep
                        icon="link"
                        title="1. Connect Notion"
                        text="Securely connect your Notion workspace via OAuth."
                    />
                    // This described the page picker, which 3651a5c deleted:
                    // Notion duplicates the calendar database during consent,
                    // so by the time the browser comes back there is nothing
                    // to choose and nothing to create. The step survived the
                    // screen it described by four days -- a landing page
                    // promising a screen that does not exist reads as a
                    // broken flow, not as out-of-date copy.
                    <DarkStep
                        icon="description"
                        title="2. Approve the calendar"
                        text="Notion creates the calendar database in your workspace as you approve the connection. There is nothing to pick."
                    />
                    <DarkStep
                        icon="event_available"
                        title="3. Sync your calendar"
                        text="Subscribe from your calendar app (Apple, Google, Outlook) via the CalDAV link."
                    />
                </div>
            </Column>
        </section>

        <section class="bg-canvas py-20">
            <Column>
                <div class="space-y-6">
                    <Feature
                        icon="sync_alt"
                        title="Real-time two-way sync"
                        text="Changes in Notion update your calendar instantly, and vice versa. Never miss a deadline."
                    />
                    <Feature
                        icon="security"
                        title="Your data, your control"
                        text="Only reads/writes the pages you authorize. Disconnect anytime."
                    />
                    <Feature
                        icon="devices"
                        title="Works with any calendar app"
                        text="Standard CalDAV protocol."
                    />
                </div>
                <div class="rounded-lg bg-parchment p-4 mt-8 text-caption text-ink-48 break-all">
                    "notion-caldav-portal.opendiy.vn/calendars/..."
                </div>
            </Column>
        </section>
    }
}

/// A Material Symbol.
///
/// `aria-hidden`, always: each sits beside text that already says the same
/// thing, so announcing the ligature name would be a second reading of one
/// line.
#[component]
fn Glyph(#[prop(into)] name: String, #[prop(into)] class: String) -> impl IntoView {
    view! {
        <span class=format!("material-symbols-outlined {class}") aria-hidden="true">{name}</span>
    }
}

/// A step on a dark tile. The glyph is `ink-on-dark`, not the accent: on a
/// dark surface the accent means "pressable", and nothing here is.
#[component]
fn DarkStep(
    #[prop(into)] icon: String,
    #[prop(into)] title: String,
    #[prop(into)] text: String,
) -> impl IntoView {
    view! {
        <div class="flex gap-4">
            <Glyph name=icon class="text-ink-on-dark text-[22px] shrink-0 mt-0.5"/>
            <div>
                <div class="text-body font-semibold text-on-dark mb-1">{title}</div>
                <div class="text-body text-ink-on-dark">{text}</div>
            </div>
        </div>
    }
}

#[component]
fn Feature(
    #[prop(into)] icon: String,
    #[prop(into)] title: String,
    #[prop(into)] text: String,
) -> impl IntoView {
    view! {
        <div class="flex gap-4">
            <Glyph name=icon class="text-action text-[22px] shrink-0 mt-0.5"/>
            <div>
                <div class="text-body font-semibold mb-1">{title}</div>
                <div class="text-body text-ink-48">{text}</div>
            </div>
        </div>
    }
}

#[component]
pub fn Privacy() -> impl IntoView {
    view! {
        <Prose title="Privacy Policy">
            <Muted>"Last updated: 2026-12-14"</Muted>
            <p>
                "NotionCal (\"the Service\") turns a Notion database into a CalDAV feed and a
                 browser calendar view. This page explains what data we collect and how we
                 use it."
            </p>

            <Heading text="What we collect"/>
            <p>
                <b>"Account: "</b>
                "the email address from your login (via our self-hosted Keycloak identity
                 provider) — used only to identify your account."
            </p>
            <p>
                <b>"Notion access: "</b>
                "when you connect your Notion workspace, we store the OAuth access token
                 Notion issues us, along with your workspace id/name and integration bot id.
                 This token is what lets the Service read and write the specific pages you
                 granted access to."
            </p>
            <p>
                // Added when Google became a destination, and it is the
                // paragraph Google's verification reads first. It has to
                // name what is stored, what is not, and why -- "we access
                // your calendar" is not a disclosure.
                <b>"Google Calendar access: "</b>
                "when you connect a Google account, we store the OAuth refresh token Google
                 issues us, your Google account id and email address, and the id and name of
                 each calendar you choose to sync. We store the refresh token and not an
                 access token: access tokens last an hour, so a stored one would be wrong
                 more often than right. We read your calendar list only to let you pick a
                 calendar, and we read and write events only in the calendars you picked.
                 We never read or write any other calendar in your account, and we never
                 delete a Google calendar."
            </p>
            <p>
                <b>"Calendar configuration: "</b>
                "for each Notion database you choose to sync, we store its id, the calendar
                 it is connected to, and a display name. For a calendar on our own server we
                 also store the path we created for it."
            </p>
            <p>
                // The only paragraph in this policy that is not the original
                // copy, and it has now been wrong twice -- which is the point
                // of this note.
                //
                // notion-caldav-saas says: "Only a salted hash (Argon2) of
                // the password is stored -- the plaintext is shown to you
                // once, at creation time, and never again." True there, false
                // here, so it was rewritten when this page was copied over.
                //
                // The rewrite then described two copies, a plaintext one in
                // the portal and an Argon2 hash in the calendar server. That
                // became false the day the hash was removed and the portal's
                // copy dropped, and it survived the change because nothing
                // links a schema migration to the sentence describing it.
                //
                // A privacy policy that misstates how a credential is stored
                // is the one kind of copy that must not go stale. If the
                // storage changes again, this paragraph changes in the same
                // commit.
                <b>"CalDAV credentials: "</b>
                "we generate a random username/password for your account so you can subscribe
                 from Apple/Google Calendar or any CalDAV client. We store the password itself
                 rather than a hash of it, so that it can be shown to you again whenever you
                 return. It is kept in one place, the calendar server, and that same stored
                 value is what a login is checked against."
            </p>

            <Heading text="What we don't collect"/>
            <p class="text-ink-48">
                "No card numbers, bank details, or billing addresses. Payments are handled
                 by Paddle as merchant of record — card details go to them and never reach
                 this service. We store only the customer and subscription identifiers
                 Paddle issues, so that your plan can be recognised."
            </p>
            <p class="text-ink-48">"No analytics or advertising trackers."</p>
            <p class="text-ink-48">"No data is sold or shared with third parties for marketing."</p>

            <Heading text="How we use it"/>
            <p class="text-ink-48">
                "Solely to operate the Service: carrying events between the Notion database
                 you chose and the calendar you connected it to, in both directions, by
                 periodic polling."
            </p>
            <p class="text-ink-48">
                // Google requires this disclosure verbatim in substance for
                // any app using a sensitive scope. It is also simply true,
                // which is the only reason it is safe to write down.
                "Our use of information received from Google APIs adheres to the "
                <a
                    href="https://developers.google.com/terms/api-services-user-data-policy"
                    target="_blank"
                    rel="noopener noreferrer"
                    class="text-action no-underline"
                >
                    "Google API Services User Data Policy"
                </a>
                ", including the Limited Use requirements. We do not use Google Calendar
                 data to train generalised artificial intelligence or machine learning
                 models, we do not transfer it to others except as needed to provide the
                 Service, and we do not use it for advertising."
            </p>

            <Heading text="Where it's stored"/>
            <p class="text-ink-48">
                "All data lives in a private PostgreSQL database we operate, not exposed to
                 the public internet, reachable only by the Service itself. We do not use
                 third-party data processors beyond the provider APIs the Service exists to
                 talk to — Notion's, and Google's when you connect a Google account — and
                 the infrastructure hosting our servers."
            </p>

            <Heading text="Your controls"/>
            <p class="text-ink-48">
                "You can revoke the Service's access at any time from Notion's own
                 \"Connections\" settings in your workspace — this immediately invalidates the
                 access token we hold."
            </p>
            <p class="text-ink-48">
                "The same applies to Google: revoking this app at "
                <a
                    href="https://myaccount.google.com/permissions"
                    target="_blank"
                    rel="noopener noreferrer"
                    class="text-action no-underline"
                >
                    "myaccount.google.com/permissions"
                </a>
                " invalidates the refresh token we hold, and the Service stops reading or
                 writing your calendar. Disconnecting a calendar inside the Service stops
                 the sync and leaves everything in Google exactly as it stands."
            </p>
            <p class="text-ink-48">
                "To delete your account and all associated data (connections, calendars,
                 credentials), email us at the address below."
            </p>

            <Heading text="Contact"/>
            <p class="text-ink-48">"Questions about this policy: support@opendiy.vn"</p>
        </Prose>
    }
}

#[component]
pub fn Terms() -> impl IntoView {
    view! {
        <Prose title="Terms of Service">
            <Muted>"Last updated: 2026-11-27"</Muted>
            <p>"By using NotionCal (\"the Service\"), you agree to these terms."</p>

            <Heading text="The Service"/>
            <p>
                "The Service connects to a Notion workspace you authorize, and exposes the
                 page(s) you choose as a CalDAV feed. There is no guaranteed uptime or support
                 response time."
            </p>

            <Heading text="Price and billing"/>
            // This said "the Service is free, there is no subscription, no
            // card, and nothing to cancel" until billing shipped. The
            // numbers below are billing.rs's TRIAL_MONTHS and
            // FREE_EVENT_QUOTA; they must move together.
            <p>
                "The first 6 months are free. After that the Service stays usable at no
                 charge for up to 200 synced events; past that a subscription is required to
                 keep syncing."
            </p>
            <p class="text-ink-48">
                "Payment is handled by Paddle, which is the seller of record — it charges the
                 card, issues the invoice and remits any applicable tax. Card details never
                 reach this service. Cancel at any time; access continues to the end of the
                 period already paid for."
            </p>
            <p class="text-ink-48">
                "See the "
                <A href="/refund" attr:class="text-action">"Refund Policy"</A>
                " for when a payment can be returned."
            </p>

            <Heading text="Your responsibilities"/>
            <p class="text-ink-48">
                "You're responsible for the content of the Notion pages you connect, and for
                 keeping your CalDAV credentials confidential."
            </p>
            <p class="text-ink-48">
                "Don't use the Service to store or distribute illegal content, or in a way
                 that places excessive load on it (e.g. automated scraping outside normal
                 calendar-client sync behavior)."
            </p>
            <p class="text-ink-48">
                "You must have the right to grant the Service access to any Notion workspace
                 you connect."
            </p>

            <Heading text="No warranty"/>
            <p class="text-ink-48">
                "The Service is provided \"as is\" without warranty of any kind. We don't
                 guarantee it will be uninterrupted, error-free, or that data will never be
                 lost — Notion remains the source of truth for your data, and we recommend not
                 relying on the Service as your only backup of important events."
            </p>

            <Heading text="Termination"/>
            <p class="text-ink-48">
                "We may suspend or terminate access to the Service for any account found
                 abusing it (as described above), or discontinue the Service entirely. You may
                 stop using the Service and revoke its Notion access at any time."
            </p>

            <Heading text="Changes"/>
            <p class="text-ink-48">
                "We may update these terms as the Service evolves; continued use after a change
                 means you accept the updated terms."
            </p>

            <Heading text="Governing law"/>
            <p class="text-ink-48">"These terms are governed by the laws of Vietnam."</p>

            <Heading text="Contact"/>
            <p class="text-ink-48">"support@opendiy.vn"</p>
        </Prose>
    }
}

/// Refund policy.
///
/// Exists because Paddle will not approve a domain for checkout unless the
/// site carries terms, a privacy notice **and** a refund policy -- and
/// because "what happens if I want my money back" is a question a buyer
/// should not have to email to find out.
///
/// 14 days is the window Paddle's own buyer terms lead people to expect for
/// a digital subscription, so a shorter one here would surprise them. It is
/// a business decision, not a technical constraint: change the number here
/// and in the sentence below together.
#[component]
pub fn Refund() -> impl IntoView {
    view! {
        <Prose title="Refund Policy">
            <Muted>"Last updated: 2026-12-01"</Muted>
            <p>
                "Paddle is the seller of record for every payment, so refunds are issued by
                 Paddle and returned to the card or account that was charged."
            </p>

            <Heading text="The first 14 days"/>
            <p>
                "If you ask within 14 days of a charge, that charge is refunded in full, for
                 any reason or none. You do not have to explain why."
            </p>
            <p class="text-ink-48">
                "Because the Service is free for the first 6 months and then free below 200
                 synced events, there is a long way to find out whether it works for you
                 before any money changes hands. The 14 days are on top of that, not instead
                 of it."
            </p>

            <Heading text="After 14 days"/>
            <p class="text-ink-48">
                "A renewal is refundable within 14 days of that renewal on the same terms. "
                "Outside that window a payment is not refunded by default — but if the
                 Service was broken, unavailable for a sustained period, or did something
                 other than what these pages say it does, write in and say so. That is a
                 refund, not a favour."
            </p>

            <Heading text="Cancelling"/>
            <p class="text-ink-48">
                "Cancelling stops the next charge; it does not refund the current period on
                 its own. Access continues until the end of the period you have already paid
                 for. If you want both — cancel and a refund — ask, within the window above."
            </p>

            <Heading text="How to ask"/>
            <p class="text-ink-48">
                "Email the address below, from the address on the account or quoting the
                 Paddle receipt. Refunds are processed through Paddle; how long the money
                 takes to appear is up to your bank, usually a few working days."
            </p>

            <Heading text="What this does not cover"/>
            <p class="text-ink-48">
                "Notion is a separate service with its own billing, and nothing here refunds
                 anything you pay Notion."
            </p>

            <Heading text="Contact"/>
            <p class="text-ink-48">"support@opendiy.vn"</p>
        </Prose>
    }
}
