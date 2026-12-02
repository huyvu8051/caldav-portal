-- What the bridge did, in words a person can recognise.
--
-- The question this answers is not "is the bridge up" -- metrics answer that
-- -- but "did my edit arrive, and when". That is four separate things, and
-- the table records all four because a person watching a change fail wants
-- to know *where* it stopped:
--
--   calendar_to_notion  the CalDAV side changed, and the page was written
--   notion_to_calendar  the page changed, and the .ics was written
--
-- Written by notion-bridge, read by the portal. The bridge already holds a
-- pool on this database for `calendar_link`, so this adds no new connection
-- and no new service.
CREATE TABLE IF NOT EXISTS sync_event (
    id            bigserial PRIMARY KEY,
    -- The collection, not a link id. The bridge knows the URI it is syncing
    -- and would otherwise have to look the link up on every row; the portal
    -- joins on it, and it survives a link being disconnected and remade.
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

-- Kept deliberately loose. These are free-text rather than an enum because
-- adding a value to a Postgres enum needs a migration, and the bridge is the
-- only writer -- a CHECK would turn "the bridge learned a new action" into a
-- failed INSERT inside a sync pass, which is the wrong thing to break.
