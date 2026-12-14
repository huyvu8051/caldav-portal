-- The portal's schema, whole.
--
-- This file replaces a chain of thirteen incremental migrations. The chain
-- existed to carry deployed databases forward and there were none: the app
-- has never been published and has no users, so the history was thirteen
-- files you had to replay in your head to learn what a column currently
-- means. Collapsed into one declaration of the shape as it is. New
-- migrations stack on top as 0002 onward, and from the first real user that
-- chain is binding again.
--
-- Runs in full on every process start, so every statement is written to be a
-- no-op the second time. That is load-bearing, not tidiness: caldav-rs
-- shipped its first migration without `IF NOT EXISTS` and crash-looped on
-- deployment, dying on `relation already exists` before it could serve.
--
-- The caller runs this inside a transaction holding an advisory lock, which
-- is the other half: `CREATE TABLE IF NOT EXISTS` does not make a concurrent
-- loser wait, it lets both proceed and fails one on a duplicate pg_type row.

-- ---------------------------------------------------------------------------
-- People and sessions
-- ---------------------------------------------------------------------------

-- One row per person, keyed by Keycloak's `sub`.
--
-- The realm is shared with notion-caldav-saas on purpose, so this `sub` is
-- the same value that product already stores. That is what makes the
-- eventual migration a join rather than a manual match on email addresses.
CREATE TABLE IF NOT EXISTS account (
    id              bigserial PRIMARY KEY,
    keycloak_sub    text NOT NULL UNIQUE,
    email           text NOT NULL DEFAULT '',
    -- The account-level CalDAV login: one credential that sees every calendar
    -- this account links.
    --
    -- There is no password column beside it, and that is deliberate.
    -- caldav-rs stores the password as the password rather than as a digest,
    -- so it is the one place that can answer for it. The portal kept a
    -- plaintext copy once; the two could only drift, and they drifted in
    -- exactly one direction -- `caldav-rs adduser` run by hand changed the
    -- far side and told nobody, leaving the portal displaying a password
    -- that no longer worked. One copy cannot disagree with itself.
    caldav_username text UNIQUE,
    created_at      timestamptz NOT NULL DEFAULT now(),

    -- Plans: a trial, then a free tier with a limit, then a subscription.
    --
    -- `trial_started_at` defaults to now(), so an account that exists is an
    -- account whose trial has started.
    --
    -- `subscription_status` is text rather than an enum. The values come from
    -- a payment provider's webhook vocabulary -- `trialing`, `active`,
    -- `past_due`, `canceled` -- and a Postgres enum would turn a provider
    -- adding a state into a failed insert on the webhook path, which is the
    -- worst place to discover it. Which values grant access is decided in
    -- code, where an unknown one is logged and read as "not subscribed".
    --
    -- The billing columns are provider-neutral by name. notion-caldav-saas
    -- named its pair `stripe_*` and had to rename them when the provider
    -- changed: a column named after a vendor is wrong the day the vendor is.
    trial_started_at        timestamptz NOT NULL DEFAULT now(),
    subscription_status     text NOT NULL DEFAULT 'none',
    billing_customer_id     text,
    billing_subscription_id text
);

-- The webhook looks accounts up by what the provider sends, which is the
-- customer or subscription id, never our own account id.
CREATE INDEX IF NOT EXISTS account_billing_customer_idx
    ON account (billing_customer_id) WHERE billing_customer_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS account_billing_subscription_idx
    ON account (billing_subscription_id) WHERE billing_subscription_id IS NOT NULL;

-- Server-side sessions. The cookie carries only this id, which is 256 random
-- bits: nothing about the account is in the cookie, so nothing in the cookie
-- has to be signed or trusted.
CREATE TABLE IF NOT EXISTS session (
    id         text PRIMARY KEY,
    account_id bigint NOT NULL REFERENCES account(id) ON DELETE CASCADE,
    created_at timestamptz NOT NULL DEFAULT now(),
    expires_at timestamptz NOT NULL,
    -- Kept for RP-initiated logout. Without `id_token_hint` signing out ends
    -- this portal's session and leaves Keycloak's SSO session intact, so the
    -- next sign-in is re-recognised silently as the same account with no
    -- screen in between and no way to choose another.
    --
    -- A credential of sorts, so it dies with the session row rather than
    -- outliving it.
    id_token   text
);

CREATE INDEX IF NOT EXISTS session_expires_idx ON session (expires_at);

-- The half of an OIDC login that has to survive the redirect to Keycloak and
-- back: the PKCE verifier and the nonce.
--
-- Server-side rather than in a cookie. A cookie would work, but it would have
-- to be signed to stop a tampered verifier being handed back, and "store the
-- secret where the attacker can hold it, then prove they did not change it"
-- is more moving parts than one short-lived row.
CREATE TABLE IF NOT EXISTS login_flow (
    state         text PRIMARY KEY,
    pkce_verifier text NOT NULL,
    nonce         text NOT NULL,
    created_at    timestamptz NOT NULL DEFAULT now()
);

-- ---------------------------------------------------------------------------
-- Grants
-- ---------------------------------------------------------------------------
--
-- Two tables, not one, and they are near-identical on purpose. A shared
-- `connection` table would need a kind column and a nullable credential per
-- provider, and the two credentials behave differently enough that the
-- nullable columns would carry the real schema: Notion holds an access token
-- that does not expire, Google a refresh token that mints short-lived ones.
-- What they genuinely share is `token_invalid_since`, which is one column.

-- One Notion OAuth grant per workspace.
CREATE TABLE IF NOT EXISTS notion_connection (
    id             bigserial PRIMARY KEY,
    account_id     bigint NOT NULL REFERENCES account(id) ON DELETE CASCADE,
    -- Plaintext, recorded as a deliberate choice rather than an oversight.
    -- Unlike the CalDAV password this is never shown to anyone -- it only
    -- ever goes to Notion -- so it is the column most worth revisiting first
    -- if the storage of secrets here is ever tightened.
    access_token   text NOT NULL,
    workspace_id   text NOT NULL,
    workspace_name text NOT NULL DEFAULT '',
    bot_id         text NOT NULL DEFAULT '',
    -- NULL means healthy. Set when Notion answers 401 for this token, so the
    -- sync loop stops retrying a revoked grant and the owner can be told.
    -- Cleared by reconnecting.
    token_invalid_since timestamptz,
    created_at     timestamptz NOT NULL DEFAULT now(),
    -- One live grant per workspace per account. Reconnecting the same
    -- workspace replaces the token rather than accumulating rows nobody can
    -- tell apart.
    UNIQUE (account_id, workspace_id)
);

CREATE INDEX IF NOT EXISTS notion_connection_account_idx
    ON notion_connection (account_id);

-- One Google OAuth grant per Google account.
--
-- Google's CalDAV endpoint is not usable for this product: it answers 403 to
-- a token carrying either free-tier calendar scope, while answering 401 to no
-- token and to a bad one -- so it reads the credential and then refuses the
-- permission. The bridge talks to the REST API instead. Measured rather than
-- assumed; see `experiments/google-caldav-result.md` in notion-bridge.
CREATE TABLE IF NOT EXISTS google_connection (
    id              bigserial PRIMARY KEY,
    account_id      bigint NOT NULL REFERENCES account(id) ON DELETE CASCADE,
    -- Google's stable identifier for the person. The email can change; `sub`
    -- cannot, which is what makes it the right key for "the same grant,
    -- reconnected".
    google_sub      text NOT NULL,
    email           text NOT NULL DEFAULT '',
    -- Note what is stored and what is not: the refresh token, which is
    -- long-lived, and no access token. Access tokens last an hour and both
    -- services mint them in memory as needed -- persisting one would mean a
    -- column that is wrong more often than right, and a second place to
    -- invalidate when a grant is revoked.
    refresh_token   text NOT NULL,
    -- NULL means healthy. Set when Google answers `invalid_grant`, which
    -- happens when the user revokes access, changes their password, or
    -- leaves the grant unused past the expiry an unverified app's tokens
    -- have. Cleared by reconnecting.
    token_invalid_since timestamptz,
    created_at      timestamptz NOT NULL DEFAULT now(),
    UNIQUE (account_id, google_sub)
);

CREATE INDEX IF NOT EXISTS google_connection_account_idx
    ON google_connection (account_id);

-- ---------------------------------------------------------------------------
-- Flows: the halves of an OAuth round trip that must survive a redirect
-- ---------------------------------------------------------------------------
--
-- Separate from `login_flow` because they carry something it does not: which
-- account is connecting. Sign-in has no account yet -- that is what it is
-- establishing -- while these start from a session and must come back to the
-- same one. Both are consumed on callback, which is what stops a replayed
-- callback attaching a second grant.

CREATE TABLE IF NOT EXISTS notion_flow (
    state      text PRIMARY KEY,
    account_id bigint NOT NULL REFERENCES account(id) ON DELETE CASCADE,
    created_at timestamptz NOT NULL DEFAULT now(),
    -- Why someone is being sent to Notion. "Add a calendar" and "Reconnect"
    -- are the same OAuth round trip and must not have the same result:
    -- Notion duplicates the template on every consent, so a reconnect --
    -- whose entire purpose is to replace a dead token -- would come back
    -- with a fresh database id and quietly add a second calendar. Fixing a
    -- connection would grow the list.
    intent     text NOT NULL DEFAULT 'add',
    -- The destination this round trip was started for, when it is one that
    -- already exists.
    --
    -- The choice runs *before* Notion, not after: Notion duplicates the
    -- calendar database during consent, so by the time the browser comes
    -- back there is a database and nothing left to choose. Which calendar
    -- to fill is the one decision that has to be made first, and these two
    -- columns are how it survives the redirect to Notion and back.
    --
    -- Both NULL is the default flow: make a new collection on our own
    -- CalDAV server and pair the duplicated database with it.
    --
    -- A kind and an external id rather than a column per provider. The
    -- first version of this was `google_calendar_id`, which is the shape
    -- `calendar_link` had and the same one that could not grow: attaching a
    -- database to a CalDAV collection that already exists would have needed
    -- a second nullable column and a rule about which one wins.
    target_kind        text CHECK (
        target_kind IS NULL
        OR target_kind IN ('caldav_calendar', 'google_calendar')
    ),
    target_external_id text,
    CONSTRAINT notion_flow_target_is_whole CHECK (
        (target_kind IS NULL     AND target_external_id IS NULL)
     OR (target_kind IS NOT NULL AND target_external_id IS NOT NULL)
    )
);

CREATE TABLE IF NOT EXISTS google_flow (
    state      text PRIMARY KEY,
    account_id bigint NOT NULL REFERENCES account(id) ON DELETE CASCADE,
    created_at timestamptz NOT NULL DEFAULT now()
);

-- ---------------------------------------------------------------------------
-- Resources and the pairs between them
-- ---------------------------------------------------------------------------
--
-- This replaces `calendar_link`, which held a destination in columns rather
-- than rows: a nullable `caldav_calendar_uri` beside a nullable
-- `google_connection_id` + `google_calendar_id`, with a six-clause CHECK
-- keeping exactly one of the two sets populated. Two providers already made
-- that constraint hard to read; a third would have made it unmaintainable,
-- and every provider meant another nullable pair on a table that is supposed
-- to be about linkage.
--
-- Three things also fell out of the old shape that are worth naming, because
-- they are what this is for:
--
--   * There was nowhere to cache a destination's name. The source's title
--     was cached (`calendar_link.display_name`) and the destination's was
--     not, so `/me` had to call Google's API live just to render
--     "Personal" instead of a raw calendar id -- a page that hung on a
--     third party to draw a label.
--   * One Notion database could reach exactly one destination. Syncing a
--     database into both a CalDAV collection and a Google calendar was
--     forbidden by a constraint rather than by a reason.
--   * A destination appeared once per link, so nothing could be said about a
--     calendar that is not currently linked.

-- One thing that can be synced: a Notion database, a caldav-rs collection, or
-- a Google calendar.
--
-- A single table with a discriminator rather than one table per kind. The
-- alternative -- `notion_database`, `caldav_calendar`, `google_calendar`,
-- joined by a relation table carrying `(kind, id)` pairs -- cannot express a
-- foreign key: Postgres has no polymorphic REFERENCES, so every row in that
-- relation table would be an id nothing checks, and the rule "a source is a
-- Notion database" would have to live in a trigger. Here it lives in a
-- constraint, which is the point of `UNIQUE (id, kind)` below.
CREATE TABLE IF NOT EXISTS resource (
    id          bigserial PRIMARY KEY,
    account_id  bigint NOT NULL REFERENCES account(id) ON DELETE CASCADE,
    kind        text NOT NULL CHECK (
        kind IN ('notion_database', 'caldav_calendar', 'google_calendar')
    ),
    -- The id the provider knows this by: a Notion database id, a caldav-rs
    -- collection path (`/calendars/u1/notion-1/`), or a Google calendar id
    -- (`abc@group.calendar.google.com`). Never the display name, which is
    -- neither unique nor stable.
    --
    -- This is also the key everything the bridge stores is filed under:
    -- `sync_cursor`, `event_link` and `notion_target` are all keyed by the
    -- destination's `external_id`.
    external_id text NOT NULL,
    -- The name a person recognises, cached from the provider.
    --
    -- The column the old shape was missing on the destination side. Refreshed
    -- whenever the portal has the provider's list in hand anyway; stale is
    -- acceptable and a blocking API call to draw a row is not.
    display_name text NOT NULL DEFAULT '',
    -- The grant this resource is reached through. Exactly one is set, and
    -- which one is decided by `kind` -- a caldav-rs collection is reached
    -- with the account's own credential and needs neither.
    notion_connection_id bigint REFERENCES notion_connection(id) ON DELETE CASCADE,
    google_connection_id bigint REFERENCES google_connection(id) ON DELETE CASCADE,
    created_at  timestamptz NOT NULL DEFAULT now(),

    CONSTRAINT resource_connection_matches_kind CHECK (
           (kind = 'notion_database'
            AND notion_connection_id IS NOT NULL
            AND google_connection_id IS NULL)
        OR (kind = 'caldav_calendar'
            AND notion_connection_id IS NULL
            AND google_connection_id IS NULL)
        OR (kind = 'google_calendar'
            AND notion_connection_id IS NULL
            AND google_connection_id IS NOT NULL)
    ),

    -- The same external id cannot be two resources for one account.
    UNIQUE (account_id, kind, external_id),

    -- Redundant against the primary key, and required: it is what lets
    -- `sync_pair` declare a composite foreign key on `(id, kind)` and so
    -- enforce "the source is a Notion database" in the schema.
    UNIQUE (id, kind)
);

CREATE INDEX IF NOT EXISTS resource_account_idx ON resource (account_id);

-- A collection path is global in caldav-rs, not per account, so two accounts
-- claiming one path would be two portals writing into one collection. The
-- per-account UNIQUE above does not catch that.
CREATE UNIQUE INDEX IF NOT EXISTS resource_caldav_path_is_global
    ON resource (external_id) WHERE kind = 'caldav_calendar';

-- One source syncing into one calendar. Many to many.
--
-- This is the unit the bridge iterates. `account_id` is denormalised onto it
-- so the bridge's query and the portal's authorisation check do not have to
-- reach through two resources to find an owner.
--
-- Neither side is unique. A CalDAV calendar can be filled by several
-- sources, and one source can feed several calendars. That is the point of
-- keeping resources and syncs apart: a calendar exists whether or not
-- anything fills it, a Notion database exists whether or not it goes
-- anywhere, and connecting them is a third thing with its own row and its
-- own delete.
--
-- Read the note on `sync_pair_inbox` before assuming many-to-many is free.
-- On the calendar side it costs a rule, because two sources writing one
-- collection is only harmless in the direction that pushes.
CREATE TABLE IF NOT EXISTS sync_pair (
    id          bigserial PRIMARY KEY,
    account_id  bigint NOT NULL REFERENCES account(id) ON DELETE CASCADE,

    source_id   bigint NOT NULL,
    source_kind text NOT NULL
                CHECK (source_kind IN ('notion_database', 'google_calendar')),

    target_id   bigint NOT NULL,
    target_kind text NOT NULL
                CHECK (target_kind IN ('caldav_calendar', 'google_calendar')),

    -- Whether events *authored in the calendar* flow back along this sync.
    --
    -- The rule many-to-many needs. When one calendar is filled by three
    -- sources and somebody creates an event in it by hand, "which source
    -- does it belong to" has no answer the data can give -- and the bridge's
    -- calendar-to-source pass, run once per sync, would answer it three
    -- times and make three copies.
    --
    -- So exactly one sync per calendar carries that direction and the others
    -- are push-only. Enforced by `sync_pair_inbox` below rather than left to
    -- the application, because it is precisely the invariant that is cheap
    -- to break and expensive to notice.
    receives_new boolean NOT NULL DEFAULT true,

    created_at  timestamptz NOT NULL DEFAULT now(),

    -- The composite foreign keys. `(source_id, source_kind)` can only
    -- resolve against a resource of that kind, so "events flow out of a
    -- Notion database or a Google calendar, and into a calendar" is a schema
    -- fact rather than a convention the application remembers. A design with
    -- one table per kind could not have this: Postgres has no polymorphic
    -- REFERENCES, so the ids would be unchecked and the rule would live in a
    -- trigger.
    FOREIGN KEY (source_id, source_kind)
        REFERENCES resource (id, kind) ON DELETE CASCADE,
    FOREIGN KEY (target_id, target_kind)
        REFERENCES resource (id, kind) ON DELETE CASCADE,

    -- A resource syncing with itself is a loop with no base case.
    CONSTRAINT sync_pair_not_itself CHECK (source_id <> target_id),

    -- Google to Google is not a sync this product performs, and a row
    -- saying otherwise would sit in the table looking connected while
    -- nothing ever carried it.
    CONSTRAINT sync_pair_has_a_carrier CHECK (
        NOT (source_kind = 'google_calendar' AND target_kind = 'google_calendar')
    ),

    -- The same two things are connected once. Twice would be two cursors
    -- over one stream.
    UNIQUE (source_id, target_id)
);

-- At most one sync per calendar carries the calendar-to-source direction.
--
-- A partial unique index, so the invariant is the database's. The
-- alternative is a column the application promises to keep true, and the
-- failure it permits -- three sources each importing the other two's events
-- on every pass -- is one that compounds silently between the moment it
-- starts and the moment somebody opens their calendar.
CREATE UNIQUE INDEX IF NOT EXISTS sync_pair_inbox
    ON sync_pair (target_id) WHERE receives_new;

CREATE INDEX IF NOT EXISTS sync_pair_account_idx ON sync_pair (account_id);
CREATE INDEX IF NOT EXISTS sync_pair_source_idx  ON sync_pair (source_id);
CREATE INDEX IF NOT EXISTS sync_pair_target_idx  ON sync_pair (target_id);

-- ---------------------------------------------------------------------------
-- What the bridge did
-- ---------------------------------------------------------------------------

-- The question this answers is not "is the bridge up" -- metrics answer that
-- -- but "did my edit arrive, and when". The table records both directions
-- because a person watching a change fail wants to know *where* it stopped:
--
--   calendar_to_notion  the calendar side changed, and the page was written
--   notion_to_calendar  the page changed, and the event was written
--
-- Written by notion-bridge, read by the portal. The bridge already holds a
-- pool on this database for `sync_pair`, so this adds no new connection and
-- no new service.
CREATE TABLE IF NOT EXISTS sync_event (
    id            bigserial PRIMARY KEY,
    -- The destination's `external_id`, not a pair id. The bridge knows the
    -- calendar it is syncing and would otherwise have to look the pair up on
    -- every row; the portal joins on it, and it survives a pair being
    -- disconnected and remade.
    calendar_uri  text        NOT NULL,
    at            timestamptz NOT NULL DEFAULT now(),
    direction     text        NOT NULL,
    action        text        NOT NULL,
    -- The event title. The whole point of the row: `uid` identifies, but
    -- "Standup" is what somebody recognises as the thing they just edited.
    summary       text,
    uid           text,
    notion_page_id text,
    -- Only for `failed`. The message as it was, not a category: a sync that
    -- failed for a reason nobody wrote a category for is exactly the one
    -- worth reading.
    detail        text
);

-- The only query the portal makes: this calendar, newest first.
CREATE INDEX IF NOT EXISTS sync_event_calendar_at_idx
    ON sync_event (calendar_uri, at DESC);

-- `direction` and `action` are free text rather than enums because adding a
-- value to a Postgres enum needs a migration, and the bridge is the only
-- writer -- a CHECK would turn "the bridge learned a new action" into a
-- failed INSERT inside a sync pass, which is the wrong thing to break.
