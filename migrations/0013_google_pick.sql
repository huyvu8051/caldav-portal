-- Which Google calendar a connect round trip was started for.
--
-- The picker runs *before* Notion, not after: Notion duplicates the calendar
-- database during consent, so by the time the browser comes back there is a
-- database and nothing left to choose. The Google calendar is the one choice
-- that has to be made first, and this column is how it survives the redirect
-- to Notion and back.
--
-- NULL means the CalDAV destination, which is every row written before this.
ALTER TABLE notion_flow ADD COLUMN IF NOT EXISTS google_calendar_id text;
