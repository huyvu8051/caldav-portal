# Payments

Paddle, merchant of record. Written up here because the old app
(`notion-ical-sync`) has no payment doc — only one row in its README env
table — so everything below was read off its prod manifests and source.

## Why Paddle, and what that forecloses

Paddle is the **seller of record**: it signs the contract with the buyer,
charges the card, and remits VAT/GST in ~100 jurisdictions under its own
registrations. That is the whole reason it is here — not the card
processing, which Stripe does more cheaply.

The consequence is that Paddle cannot be one of several gateways. Two
merchants of record for one product means two sellers on one invoice, two
tax registrations claiming the same sale, and two subscription states for
one account. See "Multiple gateways" below for what can actually be
combined.

## Account layout (shared, which is why `is_ours` exists)

One Paddle account, `opendiy`, carries **both** products. A customer who
subscribes to both has one `customer_id`, so either app's webhook events
arrive at the other's endpoint carrying an id it recognises.

`paddle::is_ours(data, price_id)` filters on the line item's price before
anything is written. The old app has no such check — on a shared account
that is a live cross-talk bug, not a theoretical one.

| | notion-ical-sync (old) | caldav-portal |
|---|---|---|
| product | NotionCal Subscription | NotionCal Portal Subscription |
| sandbox price | `pri_01m3gzpaw5rgkqkgs8w2pjmre4` ($1/yr, 200d trial) | `pri_01m8pnvgj8ybvm79h6sndmyj3n` ($1/yr, no trial) |
| live price | `pri_01m68t48rdafn5b6sphy0x1cj5` | none yet |
| webhook path | `/billing/webhook` | `/paddle/webhook` |
| trial | Paddle-side, 200 days | ours, `billing.rs TRIAL_MONTHS = 6` |

The portal's price carries no Paddle trial on purpose: the trial is already
computed from `account.trial_started_at`, and a second one in Paddle would
be a number that can disagree with it.

$1/yr is a sandbox placeholder copied from the old app so the two are
comparable. Real pricing is a business decision, not a default to inherit.

## Environment

Four variables, all four or none — `Paddle::from_env()` returns `None` if
any is missing and the billing routes simply do not mount.

| var | where it lives |
|---|---|
| `PADDLE_API_KEY` | secret. Prefix picks the environment: `pdl_sdbx_` → `sandbox-api.paddle.com`, else live |
| `PADDLE_WEBHOOK_SECRET` | secret, `pdl_ntfset_…`, one per notification destination |
| `PADDLE_PRICE_ID` | plain. Also the `is_ours` filter |
| `PADDLE_CLIENT_TOKEN` | plain, public by design — it ships to the browser for Paddle.js |

Sandbox and live are separate datasets: ids from one do not exist in the
other. There is deliberately no `PADDLE_ENV` variable — a second source of
truth for "which account am I talking to" is a source of truth that can
disagree with the key.

In prod the old app sets the two plain ones inline in `deployment.yaml` and
the two secrets via `notion-caldav-saas-app-secret` (SealedSecret). Same
shape applies here.

### Where the values live

Locally, `.local-dev.env`, gitignored.

In the cluster, `argocd/manifests/caldav-portal/` in the infra repo:
`PRICE_ID` and `CLIENT_TOKEN` inline in `deployment.yaml`, the other two
as SealedSecret entries on `caldav-portal-config`. Seal with
`kubeseal --controller-namespace sealed-secrets --controller-name sealed-secrets`
and **`printf '%s'`, not a here-string** -- `<<<` appends a newline and
kubeseal seals it, which produces a secret that is silently one byte
wrong.

Production currently runs the **sandbox** keys: the point is to exercise
the whole path without real money. The boot log says which, every time.

Note `:latest` + `imagePullPolicy: Always` does not repull on an unchanged
tag. After CI publishes, `kubectl rollout restart deployment/caldav-portal
-n caldav-portal`. An ArgoCD sync that only changes env rolls the pods
*before* the image is ready and they come up on the old one. API key
`caldav-portal-sandbox` is scoped to **Transactions read+write only** —
that is the entire server-side surface (`POST /transactions`). Adding
"manage subscription" or a customer portal later needs Subscriptions and
Customer portal sessions granted too. It expires **2027-02-28**.

## Webhook

Notification destination `ntfset_01m8pp3zdbb538sg793e46raz7`, 10 events
(all `subscription.*` plus `transaction.completed`), usage Platform +
Simulation.

URL `https://notion-caldav-portal.opendiy.vn/paddle/webhook`. It started as
the tailnet name, which Paddle cannot reach by design; the portal is now
deployed, so it points at the real host.

Verified from Paddle's side with Events -> Simulations: a
`subscription.created` simulation answered **200** in 1ms. That 200 is
worth more than it looks — a wrong secret answers 401, so it proves the
sealed `PADDLE_WEBHOOK_SECRET` in the cluster matches the destination's.
The simulation payload carries a fabricated price, so `is_ours` dropped
it, which is the correct outcome.

To test locally instead, POST a body signed with the real secret; nothing
needs to be exposed to the internet for that.

Three gates in `routes::paddle_webhook`, in order:

1. HMAC-SHA256 over `{ts}:{raw_body}`, header `ts=…;h1=…`. Colon-joined,
   unlike Stripe's dot. Over the **raw** bytes — re-serialising the JSON
   fails on any key reordering and the failure looks like a wrong secret.
2. `is_ours` on the price.
3. A customer id we have on file.

Verified events always answer 200, including ones with no handler: Paddle
retries non-2xx, so using a status to mean "I did not act" turns an ignored
event into a retry loop.

### How an account gets linked

`checkout` puts `custom_data.account_id` on the transaction; Paddle carries
it onto the subscription it creates. `link_target` reads it from
`subscription.created`/`activated` and `transaction.completed` only — a
renewal's `subscription.updated` carries no `custom_data`, and a
`canceled` must not re-link.

This was broken until 2026-11-30: `link_billing` had no caller at all, so
`billing_customer_id` was never written, so `set_subscription` matched zero
rows on every event and no account could ever become subscribed. The
zero-rows case is also the *normal* case for the other app's customers, so
it logs at debug and looked like nothing was wrong.

## Known gaps

- **Sandbox events are delivered to production.** The sandbox account has a
  destination pointing at `https://notion-caldav.opendiy.vn/billing/webhook`,
  described "notion-caldav production webhook". Prod runs a live webhook
  secret, so those deliveries fail signature verification and are dropped —
  safe, but it means the destination is pure noise and its delivery log is
  all failures.
- **A declined renewal may be invisible.** Carried over from the old app:
  whether Paddle emits `subscription.updated` for the transition to
  `past_due` is unverified. The portal does subscribe `subscription.past_due`
  directly, which the old app does not.
- No live product or price for the portal yet.
- A real checkout has not been run. It needs a test card entered by hand
  at `/billing/checkout` while signed in.

## Approved domains

Checkout can only launch from a domain Paddle has approved, and **each
subdomain is approved separately** -- `opendiy.vn` being approved does
nothing for `notion-caldav-portal.opendiy.vn`. Both are now approved in
sandbox.

Worth knowing what the failure looks like: `POST /transactions` with an
unapproved `checkout.url` answers
`transaction_checkout_url_domain_is_not_approved`. Drop the field and
Paddle does not error -- it falls back to the account's default payment
link, which here is **the old app's domain**, and the buyer lands on the
wrong product's site.

## The policy pages

Paddle approves a domain only if the site links to or contains terms of
service, a privacy notice **and** a refund policy. Sandbox approved the
subdomain instantly without checking; live will check.

`/terms`, `/privacy` and `/refund`, all linked from the footer on every
page. The refund window is **14 days, no reason required**, matching what
Paddle's own buyer terms lead people to expect for a digital
subscription; renewals get the same window.

`/terms` said "the Service is free. There is no subscription, no card,
and nothing to cancel" until billing shipped. It now states the 6-month
trial, the 200-event free tier, and that Paddle is the seller of record.

Those two numbers are `billing.rs`'s `TRIAL_MONTHS` and
`FREE_EVENT_QUOTA`, written out as prose on a public page. Change one
without the other and the site publishes a promise the code does not
keep; `legal.rs`'s module doc says so too.

## Multiple gateways

Short answer: not as merchants of record, but the pieces below are real
options.

- **Paddle + a local Vietnamese PSP** (VNPay, MoMo, ZaloPay) is possible,
  but they are *payment processors*, not merchants of record. Taking that
  route means issuing the invoice, registering for and remitting VAT, and
  holding the subscription state yourself for those customers — the work
  Paddle is being paid to do. Two separate subscription sources for one
  account is the part that actually hurts; `subscription_status` would need
  a provider column and every gate in `billing.rs` would have to read both.
- **Letting the customer choose by region** does not reduce tax. Tax is
  determined by where the *buyer* is, not which gateway they pick — a
  Vietnamese buyer owes Vietnamese VAT either way. What changes is who
  remits it and what the FX/processing cut is.
- **What is worth doing inside Paddle first**: it already settles in local
  currency, supports local payment methods per market, and `Set local
  prices by country` on the price lets you set a VND price directly instead
  of letting it convert from USD. That covers most of the "domestic
  customers pay more" problem without a second integration.

Revisit only when VN revenue is large enough that Paddle's ~5% + FX spread
exceeds the cost of running a second billing path.
