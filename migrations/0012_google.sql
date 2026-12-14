-- A link can point at a Google calendar instead of a caldav-rs collection.
--
-- Google's CalDAV endpoint is not usable for this: it answers 403 to a token
-- carrying either free-tier calendar scope, while answering 401 to no token
-- and to a bad one -- so it reads the credential and then refuses the
-- permission. The bridge talks to the REST API instead. Measured rather than
-- assumed; see `experiments/google-caldav-result.md` in notion-bridge.

-- Mirrors `notion_connection` on purpose: the same lifecycle, the same
-- revocation story, so the same shape. Divergence between the two would be a
-- thing to remember rather than a thing to read.
CREATE TABLE IF NOT EXISTS google_connection (
    id              bigserial PRIMARY KEY,
    account_id      bigint NOT NULL REFERENCES account(id) ON DELETE CASCADE,
    -- Google's stable identifier for the person. The email can change; `sub`
    -- cannot, which is what makes it the right key for "the same grant,
    -- reconnected".
    google_sub      text NOT NULL,
    email           text NOT NULL DEFAULT '',
    -- Plaintext, consistent with `notion_connection.access_token` and
    -- `account.caldav_password`, and recorded as a deliberate choice rather
    -- than an oversight.
    --
    -- Note what is stored and what is not: the refresh token, which is
    -- long-lived, and no access token. Access tokens last an hour and the
    -- bridge mints them in memory as needed -- persisting one would mean a
    -- column that is wrong more often than right, and a second place to
    -- invalidate when a grant is revoked.
    refresh_token   text NOT NULL,
    -- NULL means healthy. Set when Google answers `invalid_grant` for this
    -- refresh token, which happens when the user revokes access, changes
    -- their password, or leaves the grant unused past the expiry that an
    -- unverified app's tokens have. Cleared by reconnecting.
    token_invalid_since timestamptz,
    created_at      timestamptz NOT NULL DEFAULT now(),
    -- One live grant per Google account per portal account, the same rule
    -- `notion_connection` applies per workspace.
    UNIQUE (account_id, google_sub)
);

CREATE INDEX IF NOT EXISTS google_connection_account_idx
    ON google_connection (account_id);

-- `calendar_link` gains a second kind of destination.
--
-- One table rather than a parallel `google_link`, because the link is the
-- unit the bridge iterates and splitting it would mean two queries that must
-- not disagree about which links exist.
ALTER TABLE calendar_link
    ADD COLUMN IF NOT EXISTS google_connection_id bigint
        REFERENCES google_connection(id) ON DELETE CASCADE,
    -- The calendar to write into, e.g. `abc@group.calendar.google.com`. Not
    -- the display name, which is neither unique nor stable.
    ADD COLUMN IF NOT EXISTS google_calendar_id text;

-- Existing rows are all CalDAV, so the column can only be relaxed after they
-- are accounted for -- which they are, by being exactly the rows that have a
-- `caldav_calendar_uri`.
ALTER TABLE calendar_link ALTER COLUMN caldav_calendar_uri DROP NOT NULL;

-- Exactly one destination, enforced here rather than in the application.
--
-- A link with neither is a row the bridge would skip in silence; a link with
-- both is worse, because which one wins would depend on the order of a match
-- arm. Both are states the database can refuse to hold.
ALTER TABLE calendar_link DROP CONSTRAINT IF EXISTS calendar_link_one_destination;
ALTER TABLE calendar_link ADD CONSTRAINT calendar_link_one_destination CHECK (
       (caldav_calendar_uri IS NOT NULL
        AND google_connection_id IS NULL
        AND google_calendar_id  IS NULL)
    OR (caldav_calendar_uri IS NULL
        AND google_connection_id IS NOT NULL
        AND google_calendar_id  IS NOT NULL)
);

-- The same "one link per destination" rule `caldav_calendar_uri UNIQUE`
-- already gives the CalDAV side. Two links onto one Google calendar would
-- have both writing the same events from different Notion databases.
CREATE UNIQUE INDEX IF NOT EXISTS calendar_link_google_destination_idx
    ON calendar_link (google_connection_id, google_calendar_id)
    WHERE google_connection_id IS NOT NULL;

-- The half of a Google connect that has to survive the redirect.
--
-- Separate from `login_flow` for the same reason `notion_flow` is: sign-in
-- has no account yet, that is what it is establishing, while this starts from
-- a session and must come back to the same one. Consuming the row on callback
-- is what stops a replayed callback attaching a second grant.
CREATE TABLE IF NOT EXISTS google_flow (
    state      text PRIMARY KEY,
    account_id bigint NOT NULL REFERENCES account(id) ON DELETE CASCADE,
    created_at timestamptz NOT NULL DEFAULT now()
);
