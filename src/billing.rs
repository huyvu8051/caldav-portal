//! Trial, free tier, subscription.
//!
//! Modelled on `notion-caldav-saas`'s `billing.rs`: six months of unlimited
//! use, then a free tier with a cap, with a subscription lifting it again.
//! The statuses that count as subscribed are the same set.
//!
//! One thing is deliberately different. That app meters **writes per day**,
//! counted from its own `sync_log` table. This portal has no such table and
//! does not see writes at all -- `notion-bridge` performs them and `caldav-rs`
//! stores the result -- so the cap here is on **how many events exist**, read
//! from caldav-rs. It is the closest thing the portal can observe honestly,
//! and it tracks what the service actually costs to run more closely than a
//! daily write count does.
//!
//! Nothing here talks to a payment provider. `AccessLevel` is decided from a
//! row and a count, so the part that grants or refuses access stays testable
//! without a webhook, an API key, or a network.

use chrono::{DateTime, Months, Utc};

/// Six months, as in the old app.
pub const TRIAL_MONTHS: u32 = 6;

/// Events an account may hold once its trial is over and it has not
/// subscribed.
///
/// A ceiling on stored events rather than a daily rate: syncing is pull-based
/// and idempotent, so "writes today" would mostly measure how often somebody
/// edited their Notion database, not what the account costs to keep.
pub const FREE_EVENT_QUOTA: i64 = 200;

/// The statuses that mean "do not apply the free-tier cap".
///
/// `lifetime_free` is carried over from the old app, which uses it to
/// grandfather accounts that predate billing. Keeping the name means a
/// migration between the two services does not have to translate it.
const SUBSCRIBED: &[&str] = &["trialing", "active", "lifetime_free"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccessLevel {
    /// Paying, or granted. No cap, and nothing to sell.
    Subscribed,
    /// Inside the free trial, with the day it ends.
    ///
    /// Split out from a single `Unlimited` because the two differ in the
    /// only place that matters to a person reading the page: one of them
    /// stops. Collapsed together, `/me` could say nothing at all during the
    /// trial without saying something false about a paying account -- so it
    /// said nothing, and somebody on trial had no way to learn they were on
    /// one, or when it ran out.
    Trial { ends: DateTime<Utc> },
    /// Past the trial and not subscribed. `used` can exceed `limit`: an
    /// account that filled up before the trial ended is over, not reset to
    /// the cap, and the difference matters to what the page says.
    Quota { used: i64, limit: i64 },
}

impl AccessLevel {
    /// Whether another event may be added.
    pub fn has_room(&self) -> bool {
        match self {
            AccessLevel::Subscribed | AccessLevel::Trial { .. } => true,
            AccessLevel::Quota { used, limit } => used < limit,
        }
    }

    /// Whether there is anything left to sell this account.
    ///
    /// False only for an account already subscribed. A trial is still worth
    /// offering an upgrade to -- that is a product decision and it is
    /// recorded here rather than in the view, so the view cannot drift from
    /// it quietly.
    pub fn can_subscribe(&self) -> bool {
        !matches!(self, AccessLevel::Subscribed)
    }
}

pub fn trial_end(trial_started_at: DateTime<Utc>) -> DateTime<Utc> {
    trial_started_at
        .checked_add_months(Months::new(TRIAL_MONTHS))
        .unwrap_or(trial_started_at)
}

/// What an account is entitled to right now.
///
/// Takes the values rather than a database handle so the rule is testable on
/// its own. Deciding entitlement is the part that must not be wrong, and it
/// should not require a Postgres connection and a live caldav-rs to exercise.
///
/// An unknown `status` is treated as not subscribed. The alternative --
/// matching on known-bad values -- grants access on any string the provider
/// invents later, and fails open on exactly the path where that is worst.
pub fn access(
    status: &str,
    trial_started_at: DateTime<Utc>,
    now: DateTime<Utc>,
    events: i64,
) -> AccessLevel {
    if SUBSCRIBED.contains(&status) {
        return AccessLevel::Subscribed;
    }
    // Order matters: a subscribed account inside its trial window is
    // Subscribed, not Trial. Reversed, somebody who paid early would be
    // told their access expires.
    let ends = trial_end(trial_started_at);
    if now < ends {
        return AccessLevel::Trial { ends };
    }
    AccessLevel::Quota {
        used: events,
        limit: FREE_EVENT_QUOTA,
    }
}

/// `access` for a real account: fetch the count, apply the rule.
///
/// IO only; the decision stays in `access`, which takes values so it is
/// testable without Postgres or a live caldav-rs.
///
/// Two failures, answered differently:
/// - no CalDAV identity yet (signed in, never opened `/me`) -> count is 0,
///   not an error.
/// - caldav-rs unreachable -> error, not 0. Zero would grant access to an
///   account that may be far over the cap.
pub async fn access_for(
    server: &crate::state::ServerState,
    account: &crate::db::Account,
) -> Result<AccessLevel, String> {
    let Some(username) = account.caldav_username.as_deref() else {
        return Ok(access(
            &account.subscription_status,
            account.trial_started_at,
            Utc::now(),
            0,
        ));
    };
    let events = match server.caldav.usage(username).await {
        Ok(Some((_calendars, objects))) => objects,
        Ok(None) => 0,
        Err(e) => return Err(format!("could not read usage from caldav-rs: {e}")),
    };
    Ok(access(
        &account.subscription_status,
        account.trial_started_at,
        Utc::now(),
        events,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(days_ago: i64) -> DateTime<Utc> {
        Utc::now() - chrono::Duration::days(days_ago)
    }

    #[test]
    fn a_fresh_account_is_inside_its_trial() {
        let started = t(1);
        assert_eq!(
            access("none", started, Utc::now(), 10_000),
            AccessLevel::Trial {
                ends: trial_end(started)
            },
            "the cap must not apply during the trial, however much is stored"
        );
    }

    #[test]
    fn the_trial_runs_out() {
        let started = t(400); // past six months
        assert!(matches!(
            access("none", started, Utc::now(), 5),
            AccessLevel::Quota { .. }
        ));
    }

    #[test]
    fn subscribing_lifts_the_cap_after_the_trial() {
        let started = t(400);
        for status in ["trialing", "active", "lifetime_free"] {
            assert_eq!(
                access(status, started, Utc::now(), 10_000),
                AccessLevel::Subscribed,
                "{status} must count as subscribed"
            );
        }
    }

    #[test]
    fn paying_early_is_subscribed_not_trialing() {
        // The ordering inside `access`. Reversed, somebody who subscribed on
        // day one would be told their access expires in June -- and the page
        // would keep selling them something they had already bought.
        let started = t(1);
        assert_eq!(
            access("active", started, Utc::now(), 0),
            AccessLevel::Subscribed
        );
    }

    #[test]
    fn only_a_subscriber_has_nothing_left_to_buy() {
        let started = t(1);
        assert!(!access("active", started, Utc::now(), 0).can_subscribe());
        assert!(
            access("none", started, Utc::now(), 0).can_subscribe(),
            "a trial is still worth offering an upgrade to"
        );
        assert!(access("none", t(400), Utc::now(), 5).can_subscribe());
        assert!(access("none", t(400), Utc::now(), 10_000).can_subscribe());
    }

    #[test]
    fn an_unknown_status_does_not_grant_access() {
        // The provider can introduce a state at any time. Matching on the
        // statuses that *do* grant access means a new one is refused and
        // noticed, rather than silently granting whatever arrives.
        let started = t(400);
        for status in ["past_due", "canceled", "paused", "something_new"] {
            assert!(
                matches!(
                    access(status, started, Utc::now(), 5),
                    AccessLevel::Quota { .. }
                ),
                "{status} must not grant access"
            );
        }
    }

    #[test]
    fn room_runs_out_at_the_limit_not_past_it() {
        let at = AccessLevel::Quota {
            used: FREE_EVENT_QUOTA,
            limit: FREE_EVENT_QUOTA,
        };
        assert!(!at.has_room(), "the limit is reached, not exceeded, at N");
        let under = AccessLevel::Quota {
            used: FREE_EVENT_QUOTA - 1,
            limit: FREE_EVENT_QUOTA,
        };
        assert!(under.has_room());
    }

    #[test]
    fn being_over_the_cap_is_reported_as_over_not_clamped() {
        // Somebody who filled up during the trial is over the line when it
        // ends. Clamping `used` to the limit would tell them they are exactly
        // at it, which reads as "add one more" and is not true.
        let started = t(400);
        let level = access("none", started, Utc::now(), FREE_EVENT_QUOTA + 50);
        assert_eq!(
            level,
            AccessLevel::Quota {
                used: FREE_EVENT_QUOTA + 50,
                limit: FREE_EVENT_QUOTA
            }
        );
        assert!(!level.has_room());
    }

    #[test]
    fn the_trial_ends_at_the_instant_it_ends() {
        // The two tests above sit a day inside and forty days outside, which
        // would pass with the comparison off by any amount short of that.
        // This is the only place the boundary itself is checked.
        let started: DateTime<Utc> = "2026-01-15T10:00:00Z".parse().unwrap();
        let ends = trial_end(started);

        let a_second_before = ends - chrono::Duration::seconds(1);
        assert_eq!(
            access("none", started, a_second_before, 10_000),
            AccessLevel::Trial { ends },
            "still inside the trial one second before it ends"
        );

        // Exactly at the boundary the trial is over: `now < trial_end`, not
        // `<=`. Either is defensible; the test exists so the choice cannot
        // change silently.
        assert!(
            matches!(access("none", started, ends, 5), AccessLevel::Quota { .. }),
            "the trial is over at the instant it ends, not a moment later"
        );
    }

    #[test]
    fn an_empty_status_is_not_a_subscription() {
        // `subscription_status` is NOT NULL with a default, but a row written
        // by hand -- or a provider sending "" -- must not fall through to
        // unlimited.
        let started = t(400);
        assert!(matches!(
            access("", started, Utc::now(), 5),
            AccessLevel::Quota { .. }
        ));
    }

    #[test]
    fn status_matching_is_exact_not_a_prefix() {
        // "active" grants access; "inactive" contains it and must not. A
        // `contains`/`starts_with` check would get this wrong and it would
        // not show up in any of the tests above.
        let started = t(400);
        for status in ["inactive", "active_cancelled", "not_active", "ACTIVE"] {
            assert!(
                matches!(
                    access(status, started, Utc::now(), 5),
                    AccessLevel::Quota { .. }
                ),
                "{status} must not be read as active"
            );
        }
    }

    #[test]
    fn a_new_account_with_nothing_synced_has_room() {
        let started = t(400);
        let level = access("none", started, Utc::now(), 0);
        assert!(level.has_room(), "zero events is not over any cap");
    }

    #[test]
    fn the_trial_is_six_months_not_a_number_of_days() {
        // Months, so a trial started on the 31st ends on the last day of the
        // target month rather than overflowing into the next one.
        let jan31: DateTime<Utc> = "2026-01-31T12:00:00Z".parse().unwrap();
        let end = trial_end(jan31);
        assert_eq!(end.to_rfc3339(), "2026-07-31T12:00:00+00:00");

        let aug31: DateTime<Utc> = "2026-08-31T12:00:00Z".parse().unwrap();
        assert_eq!(
            trial_end(aug31).to_rfc3339(),
            "2027-02-28T12:00:00+00:00",
            "six months from 31 August is the end of February, not 3 March"
        );
    }
}
