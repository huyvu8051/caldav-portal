-- Brings a database that predates `0001_schema.sql` up to it.
--
-- 0001 is a baseline. Collapsing thirteen migrations into one was right for
-- a repository with no deployed database, and the deployed database was
-- missed: every statement in it is `CREATE TABLE IF NOT EXISTS`, which
-- creates nothing and alters nothing against a schema that already exists.
-- The portal rolled out, found `sync_pair` without `receives_new`, and
-- crash-looped; the bridge stayed up and silently synced nothing for hours,
-- which was the worse half -- it logged a warning a minute and nothing went
-- red.
--
-- So this file exists, and the rule it is written to is: **a baseline can
-- only ever describe a new database. Changing a live one needs a statement
-- that says what changes.**
--
-- Everything here is idempotent and safe on a database 0001 just created
-- from nothing: the columns are `IF NOT EXISTS`, the constraints are
-- guarded against `pg_constraint`, and the backfill is inside
-- `IF to_regclass('calendar_link') IS NOT NULL`.

-- ---------------------------------------------------------------------------
-- sync_pair: one source per calendar becomes many
-- ---------------------------------------------------------------------------

-- The column 0001 assumes and a pre-baseline database does not have.
--
-- `DEFAULT true` is correct for the rows already there: each was the only
-- sync on its calendar, because the constraint being dropped below is what
-- made that true.
ALTER TABLE sync_pair
    ADD COLUMN IF NOT EXISTS receives_new boolean NOT NULL DEFAULT true;

-- The two rules that said "one calendar, one source" and "one source, one
-- calendar of each kind". Both are deliberately gone: a calendar can be
-- filled by several sources now, and a source can feed several calendars.
ALTER TABLE sync_pair DROP CONSTRAINT IF EXISTS sync_pair_target_id_key;
ALTER TABLE sync_pair DROP CONSTRAINT IF EXISTS sync_pair_source_id_target_kind_key;

DO $mig$
BEGIN
    -- What replaces them: the same two things connected once.
    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint
         WHERE conname = 'sync_pair_source_id_target_id_key'
           AND conrelid = 'sync_pair'::regclass
    ) THEN
        ALTER TABLE sync_pair
            ADD CONSTRAINT sync_pair_source_id_target_id_key
            UNIQUE (source_id, target_id);
    END IF;

    -- A source can be a Google calendar now. The old CHECK pinned it to
    -- `notion_database`, so it has to be replaced rather than added to.
    ALTER TABLE sync_pair DROP CONSTRAINT IF EXISTS sync_pair_source_kind_check;
    ALTER TABLE sync_pair
        ADD CONSTRAINT sync_pair_source_kind_check
        CHECK (source_kind IN ('notion_database', 'google_calendar'));

    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint
         WHERE conname = 'sync_pair_not_itself' AND conrelid = 'sync_pair'::regclass
    ) THEN
        ALTER TABLE sync_pair
            ADD CONSTRAINT sync_pair_not_itself CHECK (source_id <> target_id);
    END IF;

    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint
         WHERE conname = 'sync_pair_has_a_carrier' AND conrelid = 'sync_pair'::regclass
    ) THEN
        ALTER TABLE sync_pair
            ADD CONSTRAINT sync_pair_has_a_carrier CHECK (
                NOT (source_kind = 'google_calendar' AND target_kind = 'google_calendar')
            );
    END IF;
END
$mig$;

-- At most one sync per calendar carries the calendar-to-source direction.
--
-- Here rather than in 0001, because 0001 also runs against databases where
-- `receives_new` does not exist yet, and `WHERE receives_new` is an error
-- there rather than a no-op.
--
-- A partial unique index, so the invariant is the database's. The
-- alternative is a column the application promises to keep true, and the
-- failure it permits -- several sources each importing the others' events on
-- every pass -- compounds silently between the moment it starts and the
-- moment somebody opens their calendar.
CREATE UNIQUE INDEX IF NOT EXISTS sync_pair_inbox
    ON sync_pair (target_id) WHERE receives_new;

-- ---------------------------------------------------------------------------
-- notion_flow: one column per provider becomes a kind and an id
-- ---------------------------------------------------------------------------

ALTER TABLE notion_flow ADD COLUMN IF NOT EXISTS target_kind text;
ALTER TABLE notion_flow ADD COLUMN IF NOT EXISTS target_external_id text;

DO $mig$
BEGIN
    -- The rows in flight when this runs. A `notion_flow` row lives ten
    -- minutes, so in practice there are none -- but a connect that is
    -- mid-redirect at deploy time is exactly the one that would come back to
    -- a destination the callback could no longer read.
    IF EXISTS (
        SELECT 1 FROM information_schema.columns
         WHERE table_name = 'notion_flow' AND column_name = 'google_calendar_id'
    ) THEN
        UPDATE notion_flow
           SET target_kind = 'google_calendar', target_external_id = google_calendar_id
         WHERE google_calendar_id IS NOT NULL AND target_external_id IS NULL;
        ALTER TABLE notion_flow DROP COLUMN google_calendar_id;
    END IF;

    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint
         WHERE conname = 'notion_flow_target_is_whole' AND conrelid = 'notion_flow'::regclass
    ) THEN
        ALTER TABLE notion_flow
            ADD CONSTRAINT notion_flow_target_is_whole CHECK (
                (target_kind IS NULL     AND target_external_id IS NULL)
             OR (target_kind IS NOT NULL AND target_external_id IS NOT NULL)
            );
    END IF;

    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint
         WHERE conname = 'notion_flow_target_kind_check' AND conrelid = 'notion_flow'::regclass
    ) THEN
        ALTER TABLE notion_flow
            ADD CONSTRAINT notion_flow_target_kind_check CHECK (
                target_kind IS NULL
                OR target_kind IN ('caldav_calendar', 'google_calendar')
            );
    END IF;
END
$mig$;

-- ---------------------------------------------------------------------------
-- calendar_link becomes resources and the pairs between them
-- ---------------------------------------------------------------------------

DO $mig$
BEGIN
    IF to_regclass('public.calendar_link') IS NULL THEN
        RETURN;
    END IF;

    -- Sources. `DISTINCT ON` because two links could name one database --
    -- that was legal, and it is the shape that becomes one resource with
    -- two syncs.
    INSERT INTO resource
        (account_id, kind, external_id, display_name, notion_connection_id, created_at)
    SELECT DISTINCT ON (l.account_id, l.notion_database_id)
           l.account_id, 'notion_database', l.notion_database_id, l.display_name,
           l.notion_connection_id, l.created_at
      FROM calendar_link l
     WHERE l.notion_database_id IS NOT NULL
     ORDER BY l.account_id, l.notion_database_id, l.created_at
    ON CONFLICT (account_id, kind, external_id) DO NOTHING;

    INSERT INTO resource (account_id, kind, external_id, display_name, created_at)
    SELECT l.account_id, 'caldav_calendar', l.caldav_calendar_uri, l.display_name, l.created_at
      FROM calendar_link l
     WHERE l.notion_database_id IS NOT NULL AND l.caldav_calendar_uri IS NOT NULL
    ON CONFLICT (account_id, kind, external_id) DO NOTHING;

    -- Google targets start named after their own id. The portal never stored
    -- a name for them, and the picker's refresh corrects it on the next
    -- visit to /me.
    INSERT INTO resource
        (account_id, kind, external_id, display_name, google_connection_id, created_at)
    SELECT l.account_id, 'google_calendar', l.google_calendar_id, l.google_calendar_id,
           l.google_connection_id, l.created_at
      FROM calendar_link l
     WHERE l.notion_database_id IS NOT NULL AND l.google_calendar_id IS NOT NULL
    ON CONFLICT (account_id, kind, external_id) DO NOTHING;

    -- The pairs. `receives_new` is true for the first sync onto each
    -- calendar and false after -- which is what `sync_pair_inbox` allows,
    -- and what the bridge reads to decide which one it runs.
    INSERT INTO sync_pair
        (account_id, source_id, source_kind, target_id, target_kind, receives_new, created_at)
    SELECT m.account_id, m.source_id, 'notion_database', m.target_id, m.target_kind,
           m.rn = 1, m.created_at
      FROM (
        SELECT l.account_id, s.id AS source_id, t.id AS target_id, t.kind AS target_kind,
               l.created_at,
               ROW_NUMBER() OVER (PARTITION BY t.id ORDER BY l.created_at, l.id) AS rn
          FROM calendar_link l
          JOIN resource s ON s.account_id = l.account_id
                         AND s.kind = 'notion_database'
                         AND s.external_id = l.notion_database_id
          JOIN resource t ON t.account_id = l.account_id
                         AND t.kind IN ('caldav_calendar', 'google_calendar')
                         AND t.external_id = COALESCE(l.caldav_calendar_uri,
                                                      l.google_calendar_id)
         WHERE l.notion_database_id IS NOT NULL
      ) m
    ON CONFLICT (source_id, target_id) DO NOTHING;

    -- Links with no database are left behind with the table. They predate
    -- template duplication, the bridge could only find their database by
    -- title, and `calendar_link_has_database` warned about them on every
    -- boot for exactly this long.
    RAISE WARNING 'migrated % link(s); % had no database and are dropped with the table',
        (SELECT count(*) FROM calendar_link WHERE notion_database_id IS NOT NULL),
        (SELECT count(*) FROM calendar_link WHERE notion_database_id IS NULL);

    DROP TABLE calendar_link;
END
$mig$;
