//! Postgres: the pool, the migration, and the handful of queries the portal
//! needs. Deliberately not a repository abstraction -- there are six.

use chrono::{DateTime, Duration, Utc};
use sqlx::postgres::{PgPool, PgPoolOptions};
use sqlx::Row;

pub type Result<T> = std::result::Result<T, sqlx::Error>;

/// How long a session is good for. Long enough that the portal is not a
/// nuisance, short enough that a stolen cookie is not forever.
const SESSION_TTL_DAYS: i64 = 30;

#[derive(Clone)]
pub struct Db {
    pool: PgPool,
}

/// One line of the sync log, as the portal reads it.
#[derive(Debug, Clone)]
pub struct SyncEvent {
    pub at: chrono::DateTime<chrono::Utc>,
    pub direction: String,
    pub action: String,
    pub summary: Option<String>,
    pub detail: Option<String>,
    /// The calendar's name, for the heading it is filed under.
    pub calendar: String,
    /// What it is filed *by*. Two calendars can carry the same name -- a
    /// template duplicated twice -- so the name cannot be the key.
    pub calendar_uri: String,
}

/// What a resource is. The discriminator `resource.kind` carries, as a type.
///
/// The string forms are the values the CHECK constraint accepts, so they are
/// written once here and nowhere else.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    NotionDatabase,
    CaldavCalendar,
    GoogleCalendar,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::NotionDatabase => "notion_database",
            Kind::CaldavCalendar => "caldav_calendar",
            Kind::GoogleCalendar => "google_calendar",
        }
    }

    /// Parses what the database holds.
    ///
    /// `None` for anything else, which the CHECK constraint makes
    /// unreachable -- but reading an unknown kind as one of the three would
    /// be worse than reading it as nothing.
    pub fn parse(s: &str) -> Option<Kind> {
        match s {
            "notion_database" => Some(Kind::NotionDatabase),
            "caldav_calendar" => Some(Kind::CaldavCalendar),
            "google_calendar" => Some(Kind::GoogleCalendar),
            _ => None,
        }
    }
}

/// One thing that can be synced, as the portal reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resource {
    pub id: i64,
    pub kind: Kind,
    /// The provider's own id: a Notion database id, a caldav-rs collection
    /// path, or a Google calendar id.
    ///
    /// Also the key everything the bridge stores is filed under, when this is
    /// a destination -- `sync_cursor`, `event_link` and `notion_target` are
    /// all keyed by it.
    pub external_id: String,
    /// The name a person recognises, cached from the provider.
    ///
    /// Cached rather than fetched, which is the whole reason this table
    /// exists: drawing a row used to mean a live call to Google just to turn
    /// a calendar id into "Personal". May be stale; a stale name is a
    /// smaller problem than a page that hangs on a third party.
    pub display_name: String,
    /// The grant this resource is reached through, when it has one.
    ///
    /// Carried so a resource that nothing syncs can still be acted on: the
    /// page offers to start a sync from a Notion database that has no
    /// destination, and doing that needs the token without another query
    /// per row.
    pub notion_connection_id: Option<i64>,
    pub google_connection_id: Option<i64>,
}

/// One Notion database syncing into one calendar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncPair {
    pub id: i64,
    /// The Notion database events flow out of.
    pub source: Resource,
    /// The calendar they flow into. `kind` says which provider.
    pub target: Resource,
    /// Which Notion grant the source is reached through. Shown on `/me`:
    /// with two databases duplicated from one template the names match, and
    /// the connection is the only thing that tells them apart.
    pub notion_connection_id: i64,
    /// The workspace that grant was given in. "Connection 2" answers no
    /// question anybody has; the workspace answers the one they do -- why
    /// two calendars share a connection, and what revoking it costs.
    pub notion_workspace_name: String,
    /// The Google account the target lives in. `None` for a CalDAV target.
    pub google_email: Option<String>,
    /// Whether events authored in the calendar flow back along this sync.
    ///
    /// Exactly one sync per calendar has it. The page says so, because a
    /// push-only sync looks identical to a two-way one until somebody
    /// creates an event by hand and waits for it to appear.
    pub receives_new: bool,
}

/// A destination as it is being claimed, before it exists as a row.
///
/// The CalDAV arm carries no connection because a caldav-rs collection is
/// reached with the account's own credential; the Google arm carries the
/// grant it is reached through, which is what `resource_connection_matches_kind`
/// requires.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NewTarget {
    Caldav {
        collection: String,
        name: String,
    },
    Google {
        connection_id: i64,
        calendar_id: String,
        name: String,
    },
}

impl NewTarget {
    fn kind(&self) -> Kind {
        match self {
            NewTarget::Caldav { .. } => Kind::CaldavCalendar,
            NewTarget::Google { .. } => Kind::GoogleCalendar,
        }
    }

    fn external_id(&self) -> &str {
        match self {
            NewTarget::Caldav { collection, .. } => collection,
            NewTarget::Google { calendar_id, .. } => calendar_id,
        }
    }

    fn name(&self) -> &str {
        match self {
            NewTarget::Caldav { name, .. } | NewTarget::Google { name, .. } => name,
        }
    }

    fn google_connection_id(&self) -> Option<i64> {
        match self {
            NewTarget::Caldav { .. } => None,
            NewTarget::Google { connection_id, .. } => Some(*connection_id),
        }
    }
}

/// One Google grant, as the page lists them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoogleConnection {
    pub id: i64,
    pub email: String,
    /// Google refused this grant. Per connection, because with two accounts
    /// one can be dead while the other works, and saying "Google stopped
    /// accepting you" about both would send somebody to repair a connection
    /// that is fine.
    pub broken: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotionConnection {
    pub id: i64,
    pub workspace_id: String,
    pub workspace_name: String,
    /// `None` is healthy. `Some` means Notion refused this token and the
    /// sync loop has stopped using it.
    pub token_invalid_since: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone)]
pub struct Account {
    pub id: i64,
    pub email: String,
    pub caldav_username: Option<String>,
    pub trial_started_at: chrono::DateTime<chrono::Utc>,
    pub subscription_status: String,
}

impl Db {
    pub async fn connect(url: &str) -> Result<Db> {
        let pool = PgPoolOptions::new().max_connections(8).connect(url).await?;
        Ok(Db { pool })
    }

    /// Idempotent, and serialised by an advisory lock.
    ///
    /// Both halves matter and neither is enough alone: `IF NOT EXISTS` does
    /// not make a concurrent loser wait, it lets two replicas proceed and
    /// then fails one on a duplicate pg_type entry.
    pub async fn migrate(&self) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(0x6361_6c64_7061_7274_i64)
            .execute(&mut *tx)
            .await?;
        // Concatenated rather than run as separate transactions: together
        // they are one unit of "bring this database up to date", and a crash
        // between two of them would leave a shape no code expects.
        //
        // 0001 is the baseline and describes a new database. 0002 is what
        // changes an old one, and the pair is not interchangeable -- the
        // baseline went out alone once, altered nothing on the deployed
        // database, and crash-looped the portal while the bridge quietly
        // synced nothing. Order matters as much as content: 0001 has to stay
        // valid against a pre-baseline schema, which is why the one index
        // that depends on a new column lives in 0002.
        sqlx::raw_sql(concat!(
            include_str!("../migrations/0001_schema.sql"),
            "\n",
            include_str!("../migrations/0002_upgrade_from_calendar_link.sql"),
            "\n",
            include_str!("../migrations/0003_mcp_oauth.sql"),
        ))
        .execute(&mut *tx)
        .await?;
        tx.commit().await
    }

    pub async fn upsert_account(&self, keycloak_sub: &str, email: &str) -> Result<i64> {
        let row = sqlx::query(
            "INSERT INTO account (keycloak_sub, email) VALUES ($1, $2)
             ON CONFLICT (keycloak_sub) DO UPDATE SET email = EXCLUDED.email
             RETURNING id",
        )
        .bind(keycloak_sub)
        .bind(email)
        .fetch_one(&self.pool)
        .await?;
        Ok(row.get("id"))
    }

    pub async fn account(&self, id: i64) -> Result<Option<Account>> {
        let row = sqlx::query("SELECT id, email, caldav_username, trial_started_at, subscription_status\n             FROM account WHERE id = $1")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.map(|r| Account {
            id: r.get("id"),
            email: r.get("email"),
            caldav_username: r.get("caldav_username"),
            trial_started_at: r.get("trial_started_at"),
            subscription_status: r.get("subscription_status"),
        }))
    }

    /// Record the Paddle ids on the account that started the checkout.
    ///
    /// By account id, from our own `custom_data`, never by matching an email
    /// against Paddle's customer record -- those differ the moment somebody
    /// pays with a second address.
    pub async fn link_billing(
        &self,
        account_id: i64,
        customer_id: &str,
        subscription_id: Option<&str>,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE account SET billing_customer_id = $2,
                 billing_subscription_id = COALESCE($3, billing_subscription_id)
             WHERE id = $1",
        )
        .bind(account_id)
        .bind(customer_id)
        .bind(subscription_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Apply a status from a webhook. Returns rows changed: 0 means the
    /// customer is not ours, which with a shared Paddle account is normal and
    /// not an error.
    pub async fn set_subscription(&self, customer_id: &str, status: &str) -> Result<u64> {
        let done = sqlx::query(
            "UPDATE account SET subscription_status = $2 WHERE billing_customer_id = $1",
        )
        .bind(customer_id)
        .bind(status)
        .execute(&self.pool)
        .await?;
        Ok(done.rows_affected())
    }

    /// Claim the right to provision this account's CalDAV credential.
    ///
    /// `WHERE caldav_username IS NULL` is the whole point: two tabs opening
    /// `/me` at once would otherwise both call the admin endpoint, and the
    /// second would overwrite the first's password here while caldav-rs kept
    /// the first one's hash. Exactly one caller gets `true`.
    pub async fn claim_credential(&self, account_id: i64, username: &str) -> Result<bool> {
        let done = sqlx::query(
            "UPDATE account SET caldav_username = $2
             WHERE id = $1 AND caldav_username IS NULL",
        )
        .bind(account_id)
        .bind(username)
        .execute(&self.pool)
        .await?;
        Ok(done.rows_affected() > 0)
    }

    pub async fn create_session(&self, id: &str, account_id: i64, id_token: &str) -> Result<()> {
        let expires: DateTime<Utc> = Utc::now() + Duration::days(SESSION_TTL_DAYS);
        sqlx::query(
            "INSERT INTO session (id, account_id, expires_at, id_token) VALUES ($1, $2, $3, $4)",
        )
        .bind(id)
        .bind(account_id)
        .bind(expires)
        .bind(id_token)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// The ID token for this session, for `id_token_hint` on the way out.
    ///
    /// Read before the session is deleted, obviously -- and the deletion still
    /// happens whether or not this returns anything, because a logout that
    /// leaves the local session alive because the provider hint was missing
    /// is worse than one that cannot reach the provider.
    pub async fn session_id_token(&self, id: &str) -> Result<Option<String>> {
        let row = sqlx::query("SELECT id_token FROM session WHERE id = $1")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.and_then(|r| r.get::<Option<String>, _>("id_token")))
    }

    /// Expiry is checked in the query, not after it. A session read that
    /// returns the row and leaves the caller to compare timestamps is a
    /// session that stays valid wherever someone forgets to.
    pub async fn session_account(&self, id: &str) -> Result<Option<i64>> {
        let row =
            sqlx::query("SELECT account_id FROM session WHERE id = $1 AND expires_at > now()")
                .bind(id)
                .fetch_optional(&self.pool)
                .await?;
        Ok(row.map(|r| r.get("account_id")))
    }

    /// Backdates a session so the expiry path can be tested without sleeping
    /// for thirty days. Test-only, and compiled out of a release build.
    #[cfg(debug_assertions)]
    pub async fn expire_session_for_test(&self, id: &str) -> Result<()> {
        sqlx::query("UPDATE session SET expires_at = now() - interval '1 second' WHERE id = $1")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn delete_session(&self, id: &str) -> Result<()> {
        sqlx::query("DELETE FROM session WHERE id = $1")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    // ---- Links ----

    /// The token for one of this account's connections.
    ///
    /// Scoped by account in the query. Reading by connection id alone would
    /// hand anyone with a session someone else's Notion token.
    pub async fn connection_token(
        &self,
        account_id: i64,
        connection_id: i64,
    ) -> Result<Option<String>> {
        let row = sqlx::query(
            "SELECT access_token FROM notion_connection WHERE id = $1 AND account_id = $2",
        )
        .bind(connection_id)
        .bind(account_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| r.get("access_token")))
    }

    /// Claims a Notion database and a calendar, and the pair between them.
    ///
    /// All three in one transaction, because a half-made link is worse than
    /// none: a target resource with no pair would hold the CalDAV path
    /// against every retry, and the unique index on that path is global.
    ///
    /// `None` means these two are already connected -- a replayed callback, a
    /// refresh, a double-tap -- and the caller should stop rather than create
    /// a calendar. That is `ON CONFLICT (source_id, target_id)`, and the
    /// conflict target is named rather than bare on purpose. Bare
    /// `ON CONFLICT DO NOTHING` swallows *every* unique violation, so a
    /// collision that was not a replay was absorbed, `None` came back, and
    /// the caller read it as "already linked" and reported success. Three
    /// connects, one calendar, three confirmations. Any conflict that is not
    /// a replay is an error here, which the callback reports.
    ///
    /// The resources are upserted rather than inserted, so reconnecting a
    /// database whose title changed in Notion updates the name instead of
    /// failing on `(account_id, kind, external_id)`.
    pub async fn claim_pair(
        &self,
        account_id: i64,
        notion_connection_id: i64,
        notion_database_id: &str,
        notion_title: &str,
        target: NewTarget,
    ) -> Result<Option<i64>> {
        let mut tx = self.pool.begin().await?;

        let source_id: i64 = sqlx::query(
            "INSERT INTO resource
               (account_id, kind, external_id, display_name, notion_connection_id)
             VALUES ($1, 'notion_database', $2, $3, $4)
             ON CONFLICT (account_id, kind, external_id)
             DO UPDATE SET display_name = EXCLUDED.display_name
             RETURNING id",
        )
        .bind(account_id)
        .bind(notion_database_id)
        .bind(notion_title)
        .bind(notion_connection_id)
        .fetch_one(&mut *tx)
        .await?
        .get("id");

        let target_id: i64 = sqlx::query(
            "INSERT INTO resource
               (account_id, kind, external_id, display_name, google_connection_id)
             VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (account_id, kind, external_id)
             DO UPDATE SET display_name = EXCLUDED.display_name
             RETURNING id",
        )
        .bind(account_id)
        .bind(target.kind().as_str())
        .bind(target.external_id())
        .bind(target.name())
        .bind(target.google_connection_id())
        .fetch_one(&mut *tx)
        .await?
        .get("id");

        // `receives_new` is computed, not passed. The first sync onto a
        // calendar carries the calendar-to-source direction and every later
        // one is push-only, which is the rule `sync_pair_inbox` enforces --
        // passing `true` here and hoping would turn that index into an error
        // somebody meets while connecting rather than a default that is
        // already right.
        let pair = sqlx::query(
            "INSERT INTO sync_pair
               (account_id, source_id, source_kind, target_id, target_kind, receives_new)
             SELECT $1, $2, 'notion_database', $3, $4,
                    NOT EXISTS (
                      SELECT 1 FROM sync_pair p
                       WHERE p.target_id = $3 AND p.receives_new
                    )
             ON CONFLICT (source_id, target_id) DO NOTHING
             RETURNING id",
        )
        .bind(account_id)
        .bind(source_id)
        .bind(target_id)
        .bind(target.kind().as_str())
        .fetch_optional(&mut *tx)
        .await?;

        match pair {
            Some(row) => {
                tx.commit().await?;
                Ok(Some(row.get("id")))
            }
            // Rolled back, not committed-and-ignored. The two upserts above
            // ran; keeping them would leave a calendar resource owned by
            // nothing, and the global index on a CalDAV path would then
            // refuse the retry that this `None` is telling the caller to
            // skip.
            None => {
                tx.rollback().await?;
                Ok(None)
            }
        }
    }

    /// Undoes a claim whose calendar was never created.
    ///
    /// Not a user action -- that is `unpair` and `delete_resource`. This is
    /// the rollback for the one ordering the portal cannot avoid: the pair
    /// is claimed before MKCALENDAR so the database decides a race, and a
    /// MKCALENDAR that then fails has to put the claim back.
    ///
    /// The target resource goes too, and that is the half worth not
    /// forgetting: `resource_caldav_path_is_global` reserves a collection
    /// path across every account, so a row left behind for a collection
    /// that does not exist holds that path forever.
    ///
    /// The source survives. It is a real Notion database whether or not
    /// this particular calendar got made.
    ///
    /// Scoped by account: an id alone would let anyone with a session delete
    /// somebody else's calendar.
    pub async fn rollback_claim(&self, account_id: i64, id: i64) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        let row = sqlx::query(
            "DELETE FROM sync_pair WHERE id = $1 AND account_id = $2
             RETURNING target_id",
        )
        .bind(id)
        .bind(account_id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(row) = row else {
            tx.rollback().await?;
            return Ok(());
        };
        sqlx::query("DELETE FROM resource WHERE id = $1")
            .bind(row.get::<i64, _>("target_id"))
            .execute(&mut *tx)
            .await?;
        tx.commit().await
    }

    /// Whether nothing syncs into this calendar yet.
    ///
    /// Used to refuse a Notion round trip aimed at a calendar that already
    /// has a source. The sync table can still connect a second one -- that
    /// is the many-to-many the model means -- but the OAuth path cannot,
    /// because consent duplicates a database and a refusal afterwards
    /// leaves one stranded.
    ///
    /// `true` for a calendar the portal does not hold at all: the flow
    /// creates it, which is the ordinary case.
    pub async fn target_is_free(
        &self,
        account_id: i64,
        kind: Kind,
        external_id: &str,
    ) -> Result<bool> {
        let row = sqlx::query(
            "SELECT NOT EXISTS (
               SELECT 1 FROM sync_pair p
                 JOIN resource t ON t.id = p.target_id
                WHERE p.account_id = $1 AND t.kind = $2 AND t.external_id = $3
             ) AS free",
        )
        .bind(account_id)
        .bind(kind.as_str())
        .bind(external_id)
        .fetch_one(&self.pool)
        .await?;
        Ok(row.get("free"))
    }

    /// Removes one sync. Both resources stay.
    ///
    /// This is the whole of it, and the restraint is the point. Removing a
    /// sync used to take the Notion database with it whenever nothing else
    /// came out of that database, which made the two inseparable: there was
    /// no state in which somebody owned a database and a calendar and had
    /// not yet decided to connect them, so the page could never offer to.
    ///
    /// A resource outliving its syncs is what makes them separate things.
    /// Deleting one is `delete_resource`, which is a different button
    /// saying a different sentence.
    pub async fn unpair(&self, account_id: i64, id: i64) -> Result<()> {
        sqlx::query("DELETE FROM sync_pair WHERE id = $1 AND account_id = $2")
            .bind(id)
            .bind(account_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Recent sync activity, newest first, with its own allowance per
    /// calendar.
    ///
    /// `per_calendar`, not a limit on the whole result: one busy calendar
    /// would otherwise fill the window, and a calendar that has synced
    /// nothing all day would look identical to one that does not exist.
    /// Telling those two apart is the reason this page is split up.
    ///
    /// Joined through `sync_pair` rather than filtered on the URI alone: a
    /// collection URI appears on anybody's `/me` and is not a secret, so it
    /// is not an authorisation.
    ///
    /// The heading is the *calendar's* name now that one is stored, falling
    /// back to the database's. The log is grouped by calendar, so the
    /// calendar is what the heading should say.
    pub async fn sync_events(&self, account_id: i64, per_calendar: i64) -> Result<Vec<SyncEvent>> {
        let rows = sqlx::query(
            "SELECT at, direction, action, summary, detail, calendar_uri, display_name
               FROM (
                 SELECT e.at, e.direction, e.action, e.summary, e.detail,
                        e.calendar_uri,
                        COALESCE(NULLIF(t.display_name, ''), s.display_name)
                          AS display_name,
                        ROW_NUMBER() OVER (
                          PARTITION BY e.calendar_uri
                          ORDER BY e.at DESC, e.id DESC
                        ) AS rn
                   FROM sync_event e
                   JOIN resource  t ON t.external_id = e.calendar_uri
                                   AND t.kind IN ('caldav_calendar', 'google_calendar')
                   JOIN sync_pair p ON p.target_id = t.id
                   JOIN resource  s ON s.id = p.source_id
                  WHERE p.account_id = $1
               ) ranked
              WHERE rn <= $2
              ORDER BY at DESC, calendar_uri",
        )
        .bind(account_id)
        .bind(per_calendar)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| SyncEvent {
                at: r.get("at"),
                direction: r.get("direction"),
                action: r.get("action"),
                summary: r.get("summary"),
                detail: r.get("detail"),
                calendar: r.get("display_name"),
                calendar_uri: r.get("calendar_uri"),
            })
            .collect())
    }

    /// Everything this account has linked, both ends named.
    ///
    /// Both names come out of the database. That is the difference the
    /// resource table buys: rendering `/me` used to need a live call to
    /// Google to turn a calendar id into a name, and the page sat on a
    /// spinner until Google answered.
    pub async fn pairs(&self, account_id: i64) -> Result<Vec<SyncPair>> {
        let rows = sqlx::query(
            "SELECT p.id,
                    s.id AS source_id, s.external_id AS source_external_id,
                    s.display_name AS source_name, s.notion_connection_id,
                    nc.workspace_name,
                    t.id AS target_id, t.kind AS target_kind,
                    t.external_id AS target_external_id,
                    t.display_name AS target_name,
                    gc.email AS google_email, p.receives_new,
                    t.google_connection_id AS target_google_connection_id
               FROM sync_pair p
               JOIN resource s ON s.id = p.source_id
               JOIN resource t ON t.id = p.target_id
               JOIN notion_connection nc ON nc.id = s.notion_connection_id
               LEFT JOIN google_connection gc ON gc.id = t.google_connection_id
              WHERE p.account_id = $1
              ORDER BY p.created_at, p.id",
        )
        .bind(account_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .filter_map(|r| {
                // The composite foreign key makes an unparseable kind
                // unreachable; dropping the row rather than defaulting it is
                // what keeps that true if it ever stops being.
                let target_kind = Kind::parse(r.get("target_kind"))?;
                Some(SyncPair {
                    id: r.get("id"),
                    source: Resource {
                        id: r.get("source_id"),
                        kind: Kind::NotionDatabase,
                        external_id: r.get("source_external_id"),
                        display_name: r.get("source_name"),
                        notion_connection_id: r.get("notion_connection_id"),
                        google_connection_id: None,
                    },
                    target: Resource {
                        id: r.get("target_id"),
                        kind: target_kind,
                        external_id: r.get("target_external_id"),
                        display_name: r.get("target_name"),
                        notion_connection_id: None,
                        google_connection_id: r.get("target_google_connection_id"),
                    },
                    notion_connection_id: r.get("notion_connection_id"),
                    notion_workspace_name: r.get("workspace_name"),
                    google_email: r.get("google_email"),
                    receives_new: r.get("receives_new"),
                })
            })
            .collect())
    }

    /// One kind of this account's resources.
    ///
    /// Reads the resources themselves rather than deriving them from
    /// `sync_pair`, so a calendar that exists with nothing syncing into it
    /// is visible instead of absent. On the CalDAV side that state is
    /// reachable -- the portal creates the collection, and the collection
    /// outlives a pair that was removed without it.
    pub async fn resources(&self, account_id: i64, kind: Kind) -> Result<Vec<Resource>> {
        let rows = sqlx::query(
            "SELECT id, external_id, display_name,
                    notion_connection_id, google_connection_id
               FROM resource
              WHERE account_id = $1 AND kind = $2
              ORDER BY created_at, id",
        )
        .bind(account_id)
        .bind(kind.as_str())
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| Resource {
                id: r.get("id"),
                kind,
                external_id: r.get("external_id"),
                display_name: r.get("display_name"),
                notion_connection_id: r.get("notion_connection_id"),
                google_connection_id: r.get("google_connection_id"),
            })
            .collect())
    }

    /// Records a resource, or refreshes the name of one already recorded.
    ///
    /// The upsert is what makes reconnecting the same thing an update rather
    /// than a unique violation, and it is the only way a row gets into this
    /// table -- `claim_pair` calls it twice, the standalone calendar flow
    /// calls it once.
    pub async fn put_resource(
        &self,
        account_id: i64,
        kind: Kind,
        external_id: &str,
        display_name: &str,
        connection_id: Option<i64>,
    ) -> Result<i64> {
        let (notion, google) = match kind {
            Kind::NotionDatabase => (connection_id, None),
            Kind::GoogleCalendar => (None, connection_id),
            Kind::CaldavCalendar => (None, None),
        };
        let row = sqlx::query(
            "INSERT INTO resource
               (account_id, kind, external_id, display_name,
                notion_connection_id, google_connection_id)
             VALUES ($1, $2, $3, $4, $5, $6)
             ON CONFLICT (account_id, kind, external_id)
             DO UPDATE SET display_name = EXCLUDED.display_name
             RETURNING id",
        )
        .bind(account_id)
        .bind(kind.as_str())
        .bind(external_id)
        .bind(display_name)
        .bind(notion)
        .bind(google)
        .fetch_one(&self.pool)
        .await?;
        Ok(row.get("id"))
    }

    /// Connects two resources that already exist.
    ///
    /// Both ids are checked against this account in the statement rather
    /// than before it: a separate read would be a race, and the composite
    /// foreign keys would then refuse the insert with a message about
    /// constraints instead of about ownership.
    ///
    /// `receives_new` is computed the same way `claim_pair` computes it --
    /// the first sync onto a calendar carries the calendar-to-source
    /// direction, the rest are push-only.
    pub async fn pair_resources(
        &self,
        account_id: i64,
        source_id: i64,
        target_id: i64,
    ) -> Result<Option<i64>> {
        let row = sqlx::query(
            "INSERT INTO sync_pair
               (account_id, source_id, source_kind, target_id, target_kind, receives_new)
             SELECT $1, s.id, s.kind, t.id, t.kind,
                    NOT EXISTS (
                      SELECT 1 FROM sync_pair p
                       WHERE p.target_id = t.id AND p.receives_new
                    )
               FROM resource s, resource t
              WHERE s.id = $2 AND s.account_id = $1
                AND t.id = $3 AND t.account_id = $1
             ON CONFLICT (source_id, target_id) DO NOTHING
             RETURNING id",
        )
        .bind(account_id)
        .bind(source_id)
        .bind(target_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| r.get("id")))
    }

    /// Removes one resource, and with it every sync it took part in.
    ///
    /// The cascade is the foreign key's, not this function's: `sync_pair`
    /// references `resource (id, kind)` with `ON DELETE CASCADE`, so a
    /// calendar cannot be deleted and leave a sync pointing at nothing.
    ///
    /// Deleting the row is all this does. A Notion database is not touched
    /// in Notion and a Google calendar is not touched in Google -- the
    /// portal did not create either, and forgetting a thing is not the same
    /// as destroying it. The one resource that has something of ours behind
    /// it is a caldav-rs collection, and removing that is the caller's job,
    /// done before this.
    ///
    /// Scoped by account: an id alone would let anyone with a session delete
    /// somebody else's.
    pub async fn delete_resource(&self, account_id: i64, id: i64) -> Result<()> {
        sqlx::query("DELETE FROM resource WHERE id = $1 AND account_id = $2")
            .bind(id)
            .bind(account_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Makes this account's record of one Google connection match what
    /// Google reports.
    ///
    /// There is no "add this calendar" step any more, and this is why: a
    /// calendar the account can write to is simply one of its calendars.
    /// The step existed because `sync_pair` points at `resource.id`, so a
    /// row had to exist before anything could be connected -- which is a
    /// fact about the schema and was never a decision the person using it
    /// should have been asked to make. "Added" and "Not added" were two
    /// states of our storage wearing the costume of two states of their
    /// calendar.
    ///
    /// Insert and update, then prune. A calendar deleted in Google, or one
    /// this grant can no longer write to, is dropped -- but only when
    /// nothing syncs into it. A row still carrying a sync stays, because
    /// removing it would silently delete that sync, and somebody whose
    /// calendar vanished from Google needs to be told rather than tidied up
    /// after.
    pub async fn mirror_google_calendars(
        &self,
        account_id: i64,
        connection_id: i64,
        seen: &[(String, String)],
    ) -> Result<()> {
        let ids: Vec<String> = seen.iter().map(|(id, _)| id.clone()).collect();
        let names: Vec<String> = seen.iter().map(|(_, n)| n.clone()).collect();
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "INSERT INTO resource
               (account_id, kind, external_id, display_name, google_connection_id)
             SELECT $1, 'google_calendar', v.external_id, v.name, $2
               FROM (SELECT unnest($3::text[]) AS external_id,
                            unnest($4::text[]) AS name) v
             ON CONFLICT (account_id, kind, external_id)
             DO UPDATE SET display_name = EXCLUDED.display_name",
        )
        .bind(account_id)
        .bind(connection_id)
        .bind(&ids)
        .bind(&names)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "DELETE FROM resource r
              WHERE r.account_id = $1
                AND r.kind = 'google_calendar'
                AND r.google_connection_id = $2
                AND NOT (r.external_id = ANY($3::text[]))
                AND NOT EXISTS (
                      SELECT 1 FROM sync_pair p
                       WHERE p.source_id = r.id OR p.target_id = r.id
                    )",
        )
        .bind(account_id)
        .bind(connection_id)
        .bind(&ids)
        .execute(&mut *tx)
        .await?;
        tx.commit().await
    }

    /// Writes back names the provider has just told us.
    ///
    /// Called where the portal has a provider's list in hand anyway -- the
    /// Google picker -- so a calendar renamed in Google catches up without a
    /// request made for that purpose. The cache is allowed to be stale; it is
    /// not allowed to cost a round trip per page view.
    ///
    /// `r.display_name <> v.name` so a page load that changes nothing writes
    /// nothing.
    pub async fn refresh_resource_names(
        &self,
        account_id: i64,
        kind: Kind,
        named: &[(String, String)],
    ) -> Result<()> {
        if named.is_empty() {
            return Ok(());
        }
        let ids: Vec<String> = named.iter().map(|(id, _)| id.clone()).collect();
        let names: Vec<String> = named.iter().map(|(_, name)| name.clone()).collect();
        sqlx::query(
            "UPDATE resource r SET display_name = v.name
               FROM (SELECT unnest($3::text[]) AS external_id,
                            unnest($4::text[]) AS name) v
              WHERE r.account_id = $1
                AND r.kind = $2
                AND r.external_id = v.external_id
                AND r.display_name <> v.name",
        )
        .bind(account_id)
        .bind(kind.as_str())
        .bind(&ids)
        .bind(&names)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    // ---- Google connections ----

    pub async fn start_google_flow(&self, state: &str, account_id: i64) -> Result<()> {
        sqlx::query("INSERT INTO google_flow (state, account_id) VALUES ($1, $2)")
            .bind(state)
            .bind(account_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Consumes the flow, like `finish_notion_flow`: a replayed callback must
    /// find nothing rather than attach a second grant.
    pub async fn finish_google_flow(&self, state: &str) -> Result<Option<i64>> {
        let row = sqlx::query(
            "DELETE FROM google_flow
             WHERE state = $1 AND created_at > now() - interval '10 minutes'
             RETURNING account_id",
        )
        .bind(state)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| r.get("account_id")))
    }

    /// Records a Google grant, replacing any previous one for the same
    /// Google account.
    ///
    /// `token_invalid_since = NULL` in the update is the point, exactly as it
    /// is for Notion: reconnecting is how somebody repairs a revoked grant,
    /// so it has to clear the mark that stopped the sync loop. Leaving it set
    /// would make a successful reconnect indistinguishable from the broken
    /// state it was meant to fix.
    pub async fn put_google_connection(
        &self,
        account_id: i64,
        google_sub: &str,
        email: &str,
        refresh_token: &str,
    ) -> Result<i64> {
        let row = sqlx::query(
            "INSERT INTO google_connection
               (account_id, google_sub, email, refresh_token)
             VALUES ($1, $2, $3, $4)
             ON CONFLICT (account_id, google_sub) DO UPDATE SET
               email               = EXCLUDED.email,
               refresh_token       = EXCLUDED.refresh_token,
               token_invalid_since = NULL
             RETURNING id",
        )
        .bind(account_id)
        .bind(google_sub)
        .bind(email)
        .bind(refresh_token)
        .fetch_one(&self.pool)
        .await?;
        Ok(row.get("id"))
    }

    /// The Google account connected to this portal account, if any.
    ///
    /// The email and whether the grant has been refused -- nothing else. The
    /// same judgement `notion_broken` makes: a field nobody can act on is a
    /// query per page load for a sentence nobody reads. The email is here
    /// because somebody with two Gmail accounts has to know which one this
    /// is before they can decide anything.
    pub async fn google_connections(&self, account_id: i64) -> Result<Vec<GoogleConnection>> {
        let rows = sqlx::query(
            "SELECT id, email, token_invalid_since
             FROM google_connection WHERE account_id = $1
             ORDER BY created_at, id",
        )
        .bind(account_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| {
                let invalid: Option<chrono::DateTime<chrono::Utc>> = r.get("token_invalid_since");
                GoogleConnection {
                    id: r.get("id"),
                    email: r.get("email"),
                    broken: invalid.is_some(),
                }
            })
            .collect())
    }

    // ---- Notion connections ----

    /// Starts a Notion round trip, remembering the destination if one was
    /// chosen first.
    ///
    /// `target` is `None` for the default flow -- make a new collection on
    /// our own server -- and `Some` when the person picked a calendar that
    /// already exists, on either provider.
    pub async fn start_notion_flow(
        &self,
        state: &str,
        account_id: i64,
        intent: &str,
        target: Option<(Kind, &str)>,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO notion_flow
               (state, account_id, intent, target_kind, target_external_id)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(state)
        .bind(account_id)
        .bind(intent)
        .bind(target.map(|(k, _)| k.as_str()))
        .bind(target.map(|(_, id)| id))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Consumes the flow, like `finish_login`: a replayed callback must find
    /// nothing rather than attach a second grant.
    pub async fn finish_notion_flow(
        &self,
        state: &str,
    ) -> Result<Option<(i64, String, Option<(Kind, String)>)>> {
        let row = sqlx::query(
            "DELETE FROM notion_flow
             WHERE state = $1 AND created_at > now() - interval '10 minutes'
             RETURNING account_id, intent, target_kind, target_external_id",
        )
        .bind(state)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| {
            // `notion_flow_target_is_whole` keeps the pair together, so the
            // zip cannot drop half of a real choice.
            let kind: Option<String> = r.get("target_kind");
            let external: Option<String> = r.get("target_external_id");
            let target = kind.as_deref().and_then(Kind::parse).zip(external);
            (r.get("account_id"), r.get("intent"), target)
        }))
    }

    /// The Google grant to write with, for an account that has one.
    pub async fn google_grants(&self, account_id: i64) -> Result<Vec<(i64, String)>> {
        let rows = sqlx::query(
            "SELECT id, refresh_token FROM google_connection
             WHERE account_id = $1 AND token_invalid_since IS NULL
             ORDER BY created_at, id",
        )
        .bind(account_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| (r.get("id"), r.get("refresh_token")))
            .collect())
    }

    /// The grant behind one Google calendar this account holds.
    ///
    /// Which account a calendar belongs to is a question only the resource
    /// row can answer once there are two. Picking the first live grant and
    /// hoping was the old behaviour, and with a second account connected it
    /// would mint a token for the wrong one -- then fail on a calendar id
    /// that account cannot see, which reads as a revoked grant.
    pub async fn google_grant_for(
        &self,
        account_id: i64,
        calendar_id: &str,
    ) -> Result<Option<(i64, String)>> {
        let row = sqlx::query(
            "SELECT g.id, g.refresh_token
               FROM resource r
               JOIN google_connection g ON g.id = r.google_connection_id
              WHERE r.account_id = $1
                AND r.kind = 'google_calendar'
                AND r.external_id = $2
                AND g.token_invalid_since IS NULL",
        )
        .bind(account_id)
        .bind(calendar_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| (r.get("id"), r.get("refresh_token"))))
    }

    /// Records a grant, replacing any previous one for the same workspace.
    ///
    /// `token_invalid_since = NULL` in the update is the point: reconnecting
    /// is how a user fixes a revoked token, so it has to clear the mark that
    /// stopped the sync loop. Leaving it set would make a successful
    /// reconnect look identical to the broken state it was meant to repair.
    pub async fn put_notion_connection(
        &self,
        account_id: i64,
        token: &str,
        workspace_id: &str,
        workspace_name: &str,
        bot_id: &str,
    ) -> Result<i64> {
        let row = sqlx::query(
            "INSERT INTO notion_connection
               (account_id, access_token, workspace_id, workspace_name, bot_id)
             VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (account_id, workspace_id) DO UPDATE SET
               access_token        = EXCLUDED.access_token,
               workspace_name      = EXCLUDED.workspace_name,
               bot_id              = EXCLUDED.bot_id,
               token_invalid_since = NULL
             RETURNING id",
        )
        .bind(account_id)
        .bind(token)
        .bind(workspace_id)
        .bind(workspace_name)
        .bind(bot_id)
        .fetch_one(&self.pool)
        .await?;
        Ok(row.get("id"))
    }

    pub async fn notion_connections(&self, account_id: i64) -> Result<Vec<NotionConnection>> {
        let rows = sqlx::query(
            "SELECT id, workspace_id, workspace_name, token_invalid_since
             FROM notion_connection WHERE account_id = $1 ORDER BY created_at",
        )
        .bind(account_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| NotionConnection {
                id: r.get("id"),
                workspace_id: r.get("workspace_id"),
                workspace_name: r.get("workspace_name"),
                token_invalid_since: r.get("token_invalid_since"),
            })
            .collect())
    }

    /// Marks a grant as refused by Notion.
    ///
    /// Idempotent on the timestamp -- `WHERE token_invalid_since IS NULL` --
    /// so the recorded time is when it was *first* seen to fail, not when it
    /// was last retried. The difference matters for telling someone how long
    /// their calendar has been stale.
    /// Records that Google refused one grant.
    ///
    /// By connection id, not by account. It used to be by account, which was
    /// true while an account could only have one Google grant and became a
    /// bug the moment it could have two: one refusal would mark every
    /// connection dead, so a second account that was working fine would
    /// stop, and the page would offer a repair for a grant that never
    /// failed.
    ///
    /// Scoped by account anyway, so a stale id cannot reach somebody else's
    /// row.
    pub async fn mark_google_invalid(&self, account_id: i64, connection_id: i64) -> Result<()> {
        sqlx::query(
            "UPDATE google_connection SET token_invalid_since = now()
             WHERE id = $1 AND account_id = $2 AND token_invalid_since IS NULL",
        )
        .bind(connection_id)
        .bind(account_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Forgets one Google grant, and with it every resource reached through
    /// it.
    ///
    /// The cascade is the foreign key's: `resource.google_connection_id`
    /// references this row `ON DELETE CASCADE`, and `sync_pair` cascades off
    /// the resources. Nothing in Google is touched -- this is the portal
    /// forgetting an account, not the account being closed.
    pub async fn delete_google_connection(&self, account_id: i64, id: i64) -> Result<()> {
        sqlx::query("DELETE FROM google_connection WHERE id = $1 AND account_id = $2")
            .bind(id)
            .bind(account_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn mark_notion_invalid(&self, connection_id: i64) -> Result<()> {
        sqlx::query(
            "UPDATE notion_connection SET token_invalid_since = now()
             WHERE id = $1 AND token_invalid_since IS NULL",
        )
        .bind(connection_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn delete_notion_connection(&self, account_id: i64, id: i64) -> Result<()> {
        // Scoped by account, not just by id: an id alone would let anyone
        // with a session delete anyone else's connection.
        sqlx::query("DELETE FROM notion_connection WHERE id = $1 AND account_id = $2")
            .bind(id)
            .bind(account_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn start_login(&self, state: &str, verifier: &str, nonce: &str) -> Result<()> {
        self.start_login_returning(state, verifier, nonce, None)
            .await
    }

    pub async fn start_login_returning(
        &self,
        state: &str,
        verifier: &str,
        nonce: &str,
        return_to: Option<&str>,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO login_flow (state, pkce_verifier, nonce, return_to)
             VALUES ($1, $2, $3, $4)",
        )
        .bind(state)
        .bind(verifier)
        .bind(nonce)
        .bind(return_to)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Consumes the flow: `DELETE ... RETURNING` so a replayed callback finds
    /// nothing. Leaving the row and deleting it afterwards would let the same
    /// authorization code be presented twice in the window between.
    ///
    /// The 10-minute bound is here rather than in a sweeper so that an old
    /// row cannot be used even if nothing has swept yet.
    pub async fn finish_login(&self, state: &str) -> Result<Option<(String, String)>> {
        Ok(self
            .finish_login_with_return(state)
            .await?
            .map(|(v, n, _)| (v, n)))
    }

    pub async fn finish_login_with_return(
        &self,
        state: &str,
    ) -> Result<Option<(String, String, Option<String>)>> {
        let row = sqlx::query(
            "DELETE FROM login_flow
             WHERE state = $1 AND created_at > now() - interval '10 minutes'
             RETURNING pkce_verifier, nonce, return_to",
        )
        .bind(state)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| (r.get("pkce_verifier"), r.get("nonce"), r.get("return_to"))))
    }

    // ---- MCP OAuth 2.1 ----

    pub async fn create_mcp_client(
        &self,
        client_id: &str,
        client_secret_hash: Option<&str>,
        client_name: &str,
        redirect_uris: &[String],
        auth_method: &str,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO mcp_oauth_client
                 (client_id, client_secret_hash, client_name, redirect_uris, token_endpoint_auth_method)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(client_id)
        .bind(client_secret_hash)
        .bind(client_name)
        .bind(redirect_uris)
        .bind(auth_method)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn mcp_client(&self, client_id: &str) -> Result<Option<McpOAuthClient>> {
        let row = sqlx::query(
            "SELECT client_id, client_secret_hash, client_name, redirect_uris,
                    token_endpoint_auth_method
               FROM mcp_oauth_client
              WHERE client_id = $1",
        )
        .bind(client_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| McpOAuthClient {
            client_id: r.get("client_id"),
            client_secret_hash: r.get("client_secret_hash"),
            client_name: r.get("client_name"),
            redirect_uris: r.get("redirect_uris"),
            auth_method: r.get("token_endpoint_auth_method"),
        }))
    }

    pub async fn start_mcp_consent(&self, flow: &McpConsentFlow) -> Result<()> {
        let expires = Utc::now() + Duration::minutes(10);
        sqlx::query(
            "INSERT INTO mcp_consent_flow
                 (csrf, account_id, client_id, client_name, redirect_uri, state,
                  code_challenge, scope, resource, expires_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
        )
        .bind(&flow.csrf)
        .bind(flow.account_id)
        .bind(&flow.client_id)
        .bind(&flow.client_name)
        .bind(&flow.redirect_uri)
        .bind(&flow.state)
        .bind(&flow.code_challenge)
        .bind(&flow.scope)
        .bind(&flow.resource)
        .bind(expires)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn finish_mcp_consent(
        &self,
        csrf: &str,
        account_id: i64,
    ) -> Result<Option<McpConsentFlow>> {
        let row = sqlx::query(
            "DELETE FROM mcp_consent_flow
              WHERE csrf = $1 AND account_id = $2 AND expires_at > now()
              RETURNING csrf, account_id, client_id, client_name, redirect_uri,
                        state, code_challenge, scope, resource",
        )
        .bind(csrf)
        .bind(account_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| McpConsentFlow {
            csrf: r.get("csrf"),
            account_id: r.get("account_id"),
            client_id: r.get("client_id"),
            client_name: r.get("client_name"),
            redirect_uri: r.get("redirect_uri"),
            state: r.get("state"),
            code_challenge: r.get("code_challenge"),
            scope: r.get("scope"),
            resource: r.get("resource"),
        }))
    }

    pub async fn create_mcp_code(&self, code: &McpOAuthCode) -> Result<()> {
        let expires = Utc::now() + Duration::minutes(5);
        sqlx::query(
            "INSERT INTO mcp_oauth_code
                 (code_hash, account_id, client_id, client_name, redirect_uri,
                  code_challenge, scope, resource, expires_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
        )
        .bind(&code.code_hash)
        .bind(code.account_id)
        .bind(&code.client_id)
        .bind(&code.client_name)
        .bind(&code.redirect_uri)
        .bind(&code.code_challenge)
        .bind(&code.scope)
        .bind(&code.resource)
        .bind(expires)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Single-use consumption so replaying an authorization code fails.
    pub async fn consume_mcp_code(&self, code_hash: &str) -> Result<Option<McpOAuthCode>> {
        let row = sqlx::query(
            "DELETE FROM mcp_oauth_code
              WHERE code_hash = $1 AND expires_at > now()
              RETURNING code_hash, account_id, client_id, client_name, redirect_uri,
                        code_challenge, scope, resource",
        )
        .bind(code_hash)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| McpOAuthCode {
            code_hash: r.get("code_hash"),
            account_id: r.get("account_id"),
            client_id: r.get("client_id"),
            client_name: r.get("client_name"),
            redirect_uri: r.get("redirect_uri"),
            code_challenge: r.get("code_challenge"),
            scope: r.get("scope"),
            resource: r.get("resource"),
        }))
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn create_mcp_token(
        &self,
        account_id: i64,
        client_id: &str,
        client_name: &str,
        scope: &str,
        resource: Option<&str>,
        access_token_hash: &str,
        refresh_token_hash: &str,
        access_ttl_secs: i64,
        refresh_ttl_days: i64,
    ) -> Result<i64> {
        let now = Utc::now();
        let row = sqlx::query(
            "INSERT INTO mcp_oauth_token
                 (account_id, client_id, client_name, scope, resource,
                  access_token_hash, refresh_token_hash,
                  access_expires_at, refresh_expires_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
             RETURNING id",
        )
        .bind(account_id)
        .bind(client_id)
        .bind(client_name)
        .bind(scope)
        .bind(resource)
        .bind(access_token_hash)
        .bind(refresh_token_hash)
        .bind(now + Duration::seconds(access_ttl_secs))
        .bind(now + Duration::days(refresh_ttl_days))
        .fetch_one(&self.pool)
        .await?;
        Ok(row.get("id"))
    }

    pub async fn lookup_mcp_access_token(
        &self,
        access_token_hash: &str,
    ) -> Result<Option<McpTokenPrincipal>> {
        let row = sqlx::query(
            "UPDATE mcp_oauth_token
                SET last_used_at = now()
              WHERE access_token_hash = $1
                AND revoked_at IS NULL
                AND access_expires_at > now()
              RETURNING id, account_id, client_id, scope",
        )
        .bind(access_token_hash)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| McpTokenPrincipal {
            token_id: r.get("id"),
            account_id: r.get("account_id"),
            client_id: r.get("client_id"),
            scope: r.get("scope"),
        }))
    }

    /// Rotates both access and refresh hashes in place; old refresh token stops working immediately.
    pub async fn rotate_mcp_refresh_token(
        &self,
        old_refresh_hash: &str,
        client_id: &str,
        new_access_hash: &str,
        new_refresh_hash: &str,
        access_ttl_secs: i64,
        refresh_ttl_days: i64,
    ) -> Result<Option<McpTokenPrincipal>> {
        let now = Utc::now();
        let row = sqlx::query(
            "UPDATE mcp_oauth_token
                SET access_token_hash = $3,
                    refresh_token_hash = $4,
                    access_expires_at = $5,
                    refresh_expires_at = $6,
                    last_used_at = now()
              WHERE refresh_token_hash = $1
                AND client_id = $2
                AND revoked_at IS NULL
                AND refresh_expires_at > now()
              RETURNING id, account_id, client_id, scope",
        )
        .bind(old_refresh_hash)
        .bind(client_id)
        .bind(new_access_hash)
        .bind(new_refresh_hash)
        .bind(now + Duration::seconds(access_ttl_secs))
        .bind(now + Duration::days(refresh_ttl_days))
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| McpTokenPrincipal {
            token_id: r.get("id"),
            account_id: r.get("account_id"),
            client_id: r.get("client_id"),
            scope: r.get("scope"),
        }))
    }

    pub async fn revoke_mcp_token_by_hash(&self, token_hash: &str) -> Result<u64> {
        let done = sqlx::query(
            "UPDATE mcp_oauth_token
                SET revoked_at = now()
              WHERE (access_token_hash = $1 OR refresh_token_hash = $1)
                AND revoked_at IS NULL",
        )
        .bind(token_hash)
        .execute(&self.pool)
        .await?;
        Ok(done.rows_affected())
    }

    pub async fn list_mcp_connections(&self, account_id: i64) -> Result<Vec<McpConnection>> {
        let rows = sqlx::query(
            "SELECT id, client_name, created_at, last_used_at
               FROM mcp_oauth_token
              WHERE account_id = $1
                AND revoked_at IS NULL
                AND refresh_expires_at > now()
              ORDER BY created_at DESC",
        )
        .bind(account_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| McpConnection {
                id: r.get("id"),
                client_name: r.get("client_name"),
                created_at: r.get("created_at"),
                last_used_at: r.get("last_used_at"),
            })
            .collect())
    }

    pub async fn revoke_mcp_connection(&self, account_id: i64, token_id: i64) -> Result<()> {
        sqlx::query(
            "UPDATE mcp_oauth_token
                SET revoked_at = now()
              WHERE id = $1 AND account_id = $2 AND revoked_at IS NULL",
        )
        .bind(token_id)
        .bind(account_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct McpOAuthClient {
    pub client_id: String,
    pub client_secret_hash: Option<String>,
    pub client_name: String,
    pub redirect_uris: Vec<String>,
    pub auth_method: String,
}

#[derive(Debug, Clone)]
pub struct McpConsentFlow {
    pub csrf: String,
    pub account_id: i64,
    pub client_id: String,
    pub client_name: String,
    pub redirect_uri: String,
    pub state: Option<String>,
    pub code_challenge: String,
    pub scope: String,
    pub resource: Option<String>,
}

#[derive(Debug, Clone)]
pub struct McpOAuthCode {
    pub code_hash: String,
    pub account_id: i64,
    pub client_id: String,
    pub client_name: String,
    pub redirect_uri: String,
    pub code_challenge: String,
    pub scope: String,
    pub resource: Option<String>,
}

#[derive(Debug, Clone)]
pub struct McpTokenPrincipal {
    pub token_id: i64,
    pub account_id: i64,
    pub client_id: String,
    pub scope: String,
}

#[derive(Debug, Clone)]
pub struct McpConnection {
    pub id: i64,
    pub client_name: String,
    pub created_at: DateTime<Utc>,
    pub last_used_at: Option<DateTime<Utc>>,
}
