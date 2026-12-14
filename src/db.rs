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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkDestination {
    Caldav { collection: String },
    Google { calendar_id: String, email: String },
}

impl LinkDestination {
    /// The key everything the bridge stores is filed under -- `sync_cursor`,
    /// `event_link`, `notion_target` are all keyed by it. The portal needs it
    /// to read a link's sync log back.
    pub fn key(&self) -> &str {
        match self {
            LinkDestination::Caldav { collection } => collection,
            LinkDestination::Google { calendar_id, .. } => calendar_id,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CalendarLink {
    pub id: i64,
    pub display_name: String,
    /// Where this link writes.
    ///
    /// `Caldav` carries the collection path, shown as a full URL because
    /// some clients cannot discover a calendar and have to be handed one.
    /// `Google` carries the calendar id, which is not a URL anybody can
    /// paste anywhere -- so the row says the account instead.
    ///
    /// An enum rather than two nullable fields because the database already
    /// refuses to hold both or neither (`calendar_link_one_destination`),
    /// and a pair of Options here would let code exist for a state the
    /// database cannot produce.
    pub destination: LinkDestination,
    /// The Notion database this calendar is bound to, for the link that
    /// opens it. `None` only for links made before duplication existed.
    pub notion_database_id: Option<String>,
    /// Which grant this calendar syncs through. Shown on `/me`: with two
    /// calendars duplicated from one template the names match, and the ids
    /// are the only thing that tells them apart.
    pub notion_connection_id: i64,
    /// The workspace that grant was given in. "Connection 2" answers no
    /// question anybody has; the workspace name answers the one they do --
    /// why two calendars share a connection, and what revoking it costs.
    pub notion_workspace_name: String,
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
        // Concatenated rather than run as separate transactions: together they
        // are one unit of "bring this database up to date", and a crash
        // between two of them would leave a shape no code expects.
        sqlx::raw_sql(concat!(
            include_str!("../migrations/0001_init.sql"),
            "\n",
            include_str!("../migrations/0002_notion.sql"),
            "\n",
            include_str!("../migrations/0003_links.sql"),
            "\n",
            include_str!("../migrations/0004_logout.sql"),
            "\n",
            include_str!("../migrations/0005_duplicated.sql"),
            "\n",
            include_str!("../migrations/0006_cleanup.sql"),
            "\n",
            include_str!("../migrations/0007_intent.sql"),
            "\n",
            include_str!("../migrations/0008_password_lives_in_caldav.sql"),
            "\n",
            include_str!("../migrations/0009_billing.sql"),
            "\n",
            include_str!("../migrations/0010_a_link_has_a_database.sql"),
            "\n",
            include_str!("../migrations/0011_sync_event.sql"),
            "\n",
            include_str!("../migrations/0012_google.sql"),
            "\n",
            include_str!("../migrations/0013_google_pick.sql"),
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

    /// Reserves a link before the calendar exists.
    ///
    /// Inserted first, like `claim_credential`, and for the same reason: the
    /// UNIQUE on `(account_id, notion_parent_page)` is what stops two tabs
    /// from both creating a calendar for the same page, and a database is
    /// the only thing that can decide that. `ON CONFLICT DO NOTHING` makes
    /// "already linked" a value rather than an error to parse.
    /// Reserves a link for a database Notion duplicated.
    ///
    /// `ON CONFLICT (account_id, notion_database_id) DO NOTHING`, so a
    /// replayed callback -- a refresh, a double-tap -- finds the link
    /// already there instead of making a second calendar for the same
    /// database.
    ///
    /// The target is named, and that is the whole point of this comment.
    /// Bare `ON CONFLICT DO NOTHING` swallows *every* unique violation, so
    /// when two different databases produced the same collection URI the
    /// insert was absorbed, `None` came back, and the caller read it as
    /// "already linked" and told the user the calendar had been created.
    /// Three connects, one calendar, three confirmations. Any conflict that
    /// is not a replay is now an error, which the callback reports.
    pub async fn claim_link(
        &self,
        account_id: i64,
        connection_id: i64,
        database_id: &str,
        display_name: &str,
        calendar_uri: &str,
    ) -> Result<Option<i64>> {
        let row = sqlx::query(
            "INSERT INTO calendar_link
               (account_id, notion_connection_id, notion_database_id, display_name,
                caldav_calendar_uri)
             VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (account_id, notion_database_id) DO NOTHING
             RETURNING id",
        )
        .bind(account_id)
        .bind(connection_id)
        .bind(database_id)
        .bind(display_name)
        .bind(calendar_uri)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| r.get("id")))
    }

    /// Undoes a claim whose calendar could not be created.
    ///
    /// Without this a failed MKCALENDAR would leave a row pointing at a
    /// collection that does not exist, and the UNIQUE constraint would then
    /// refuse every retry -- the user would be permanently unable to link a
    /// page because of one transient failure.
    pub async fn release_link(&self, id: i64) -> Result<()> {
        sqlx::query("DELETE FROM calendar_link WHERE id = $1")
            .bind(id)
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
    /// Joined through `calendar_link` rather than filtered on the URI alone:
    /// a collection URI appears on anybody's `/me` and is not a secret, so
    /// it is not an authorisation.
    pub async fn sync_events(&self, account_id: i64, per_calendar: i64) -> Result<Vec<SyncEvent>> {
        let rows = sqlx::query(
            "SELECT at, direction, action, summary, detail, calendar_uri, display_name
               FROM (
                 SELECT e.at, e.direction, e.action, e.summary, e.detail,
                        e.calendar_uri, l.display_name,
                        ROW_NUMBER() OVER (
                          PARTITION BY e.calendar_uri
                          ORDER BY e.at DESC, e.id DESC
                        ) AS rn
                   FROM sync_event e
                   JOIN calendar_link l ON l.caldav_calendar_uri = e.calendar_uri
                  WHERE l.account_id = $1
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

    pub async fn links(&self, account_id: i64) -> Result<Vec<CalendarLink>> {
        let rows = sqlx::query(
            "SELECT l.id, l.display_name, l.caldav_calendar_uri, l.notion_database_id,
                    l.notion_connection_id, c.workspace_name,
                    l.google_calendar_id, g.email AS google_email
             FROM calendar_link l
             JOIN notion_connection c ON c.id = l.notion_connection_id
             LEFT JOIN google_connection g ON g.id = l.google_connection_id
             WHERE l.account_id = $1 ORDER BY l.created_at",
        )
        .bind(account_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| CalendarLink {
                id: r.get("id"),
                display_name: r.get("display_name"),
                // The CHECK constraint guarantees exactly one is set, so the
                // fallback is unreachable rather than a default. Reading the
                // CalDAV column as a plain String would panic on a Google
                // row, which is how this was found.
                destination: match r.get::<Option<String>, _>("google_calendar_id") {
                    Some(calendar_id) => LinkDestination::Google {
                        calendar_id,
                        email: r
                            .get::<Option<String>, _>("google_email")
                            .unwrap_or_default(),
                    },
                    None => LinkDestination::Caldav {
                        collection: r
                            .get::<Option<String>, _>("caldav_calendar_uri")
                            .unwrap_or_default(),
                    },
                },
                notion_database_id: r.get("notion_database_id"),
                notion_connection_id: r.get("notion_connection_id"),
                notion_workspace_name: r.get("workspace_name"),
            })
            .collect())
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
    pub async fn google_connection(&self, account_id: i64) -> Result<Option<(String, bool)>> {
        let row = sqlx::query(
            "SELECT email, token_invalid_since
             FROM google_connection WHERE account_id = $1
             ORDER BY created_at LIMIT 1",
        )
        .bind(account_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| {
            let invalid: Option<chrono::DateTime<chrono::Utc>> = r.get("token_invalid_since");
            (r.get("email"), invalid.is_some())
        }))
    }

    // ---- Notion connections ----

    pub async fn start_notion_flow(
        &self,
        state: &str,
        account_id: i64,
        intent: &str,
        google_calendar_id: Option<&str>,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO notion_flow (state, account_id, intent, google_calendar_id)
             VALUES ($1, $2, $3, $4)",
        )
        .bind(state)
        .bind(account_id)
        .bind(intent)
        .bind(google_calendar_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Consumes the flow, like `finish_login`: a replayed callback must find
    /// nothing rather than attach a second grant.
    pub async fn finish_notion_flow(
        &self,
        state: &str,
    ) -> Result<Option<(i64, String, Option<String>)>> {
        let row = sqlx::query(
            "DELETE FROM notion_flow
             WHERE state = $1 AND created_at > now() - interval '10 minutes'
             RETURNING account_id, intent, google_calendar_id",
        )
        .bind(state)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| {
            (
                r.get("account_id"),
                r.get("intent"),
                r.get("google_calendar_id"),
            )
        }))
    }

    /// Claims a link whose destination is a Google calendar.
    ///
    /// The conflict target is the same as `claim_link`'s and for the same
    /// reason: a replayed callback must find the link already there rather
    /// than make a second one for the same Notion database. The partial
    /// unique index on the Google destination catches the other direction --
    /// two databases aimed at one calendar -- as an error rather than
    /// swallowing it.
    pub async fn claim_google_link(
        &self,
        account_id: i64,
        connection_id: i64,
        database_id: &str,
        display_name: &str,
        google_connection_id: i64,
        google_calendar_id: &str,
    ) -> Result<Option<i64>> {
        let row = sqlx::query(
            "INSERT INTO calendar_link
               (account_id, notion_connection_id, notion_database_id, display_name,
                google_connection_id, google_calendar_id)
             VALUES ($1, $2, $3, $4, $5, $6)
             ON CONFLICT (account_id, notion_database_id) DO NOTHING
             RETURNING id",
        )
        .bind(account_id)
        .bind(connection_id)
        .bind(database_id)
        .bind(display_name)
        .bind(google_connection_id)
        .bind(google_calendar_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| r.get("id")))
    }

    /// The Google grant to write with, for an account that has one.
    pub async fn google_grant(&self, account_id: i64) -> Result<Option<(i64, String)>> {
        let row = sqlx::query(
            "SELECT id, refresh_token FROM google_connection
             WHERE account_id = $1 AND token_invalid_since IS NULL
             ORDER BY created_at LIMIT 1",
        )
        .bind(account_id)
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
    /// Records that Google refused this account's grant.
    ///
    /// By account rather than by connection id: the portal discovers this
    /// while listing calendars, where it has an account and one grant, and
    /// `google_grant` already picks the single live one.
    pub async fn mark_google_invalid(&self, account_id: i64) -> Result<()> {
        sqlx::query(
            "UPDATE google_connection SET token_invalid_since = now()
             WHERE account_id = $1 AND token_invalid_since IS NULL",
        )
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
        sqlx::query("INSERT INTO login_flow (state, pkce_verifier, nonce) VALUES ($1, $2, $3)")
            .bind(state)
            .bind(verifier)
            .bind(nonce)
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
        let row = sqlx::query(
            "DELETE FROM login_flow
             WHERE state = $1 AND created_at > now() - interval '10 minutes'
             RETURNING pkce_verifier, nonce",
        )
        .bind(state)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| (r.get("pkce_verifier"), r.get("nonce"))))
    }
}
