-- A link names a Notion database, or it is not a link.
--
-- The state this forbids was reachable and was reached. Before 0005 the
-- portal had a picker: the user chose a Notion *page*, and the collection
-- slug came from the page id. 0005 added `notion_database_id` as a nullable
-- column and the picker was deleted a few minutes later, so exactly the rows
-- made in that window carry NULL.
--
-- What that costs, in order of how long it takes to notice:
--   * /me shows no "Open in Notion" for that calendar, because there is no
--     id to build a URL from. This is the visible symptom and the least of
--     it.
--   * notion-bridge falls back to finding the database by title. Its own
--     link.rs says what that means: "no searching by title, which is the
--     part that could pick the wrong database once a workspace holds two."
--     A workspace gets a second one the moment the user connects again.
--
-- A CHECK rather than SET NOT NULL, and deliberately: NOT NULL cannot be
-- added NOT VALID before PG 18 and the cluster is 16, so SET NOT NULL would
-- scan the table and fail outright while one legacy row exists -- in a
-- migration that runs at startup, on every replica, which turns a stale row
-- into a crash loop. NOT VALID enforces from here on and leaves the audit of
-- what is already stored to the step below.
DO $mig$
DECLARE
    offending int;
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint
        WHERE conname = 'calendar_link_has_database'
          AND conrelid = 'calendar_link'::regclass
    ) THEN
        ALTER TABLE calendar_link
            ADD CONSTRAINT calendar_link_has_database
            CHECK (notion_database_id IS NOT NULL) NOT VALID;
    END IF;

    -- Promote it to fully enforced as soon as the legacy rows are gone.
    -- VALIDATE on an already-valid constraint is a no-op, so this is free on
    -- every boot after the first that succeeds.
    BEGIN
        ALTER TABLE calendar_link VALIDATE CONSTRAINT calendar_link_has_database;
    EXCEPTION WHEN check_violation THEN
        SELECT count(*) INTO offending
        FROM calendar_link WHERE notion_database_id IS NULL;
        -- WARNING, not NOTICE: sqlx logs notices at INFO and every
        -- deployment runs `sqlx=warn`, so a NOTICE here would be discarded
        -- and this would look like it had validated.
        RAISE WARNING
            '% link(s) predate 0005 and have no notion_database_id; disconnect and reconnect them, then this validates itself',
            offending;
    END;
END
$mig$;
