-- Plans: a trial, then a free tier with a limit, then a subscription.
--
-- Shaped after notion-caldav-saas's `0006_billing.sql` and `0013_paddle_billing.sql`,
-- including the lesson those two files record between them. The first named
-- its columns `stripe_customer_id` and `stripe_subscription_id`; the second
-- had to rename them to `billing_*` after the provider changed, because a
-- column named after a vendor is wrong the day the vendor does. These are
-- born provider-neutral: Paddle is what fills them today and nothing in the
-- schema says so.
--
-- `trial_started_at` defaults to now(), so an account that exists is an
-- account whose trial has started. Backfilling it for existing rows is the
-- same expression, which is why there is no separate UPDATE: every account
-- here predates billing and starts its trial on the day this runs, rather
-- than being retroactively expired for having signed up early.
--
-- `subscription_status` is text rather than an enum. The values come from a
-- payment provider's webhook vocabulary -- `trialing`, `active`, `past_due`,
-- `canceled` -- and a Postgres enum would turn a provider adding a state into
-- a failed insert on the webhook path, which is the worst place to discover
-- it. The set of values that grant access is decided in code, where an
-- unknown one can be logged and treated as "not subscribed" instead.
ALTER TABLE account
    ADD COLUMN IF NOT EXISTS trial_started_at        timestamptz NOT NULL DEFAULT now(),
    ADD COLUMN IF NOT EXISTS subscription_status     text NOT NULL DEFAULT 'none',
    ADD COLUMN IF NOT EXISTS billing_customer_id     text,
    ADD COLUMN IF NOT EXISTS billing_subscription_id text;

-- The webhook looks accounts up by what the provider sends, which is the
-- customer or subscription id, never our own account id.
CREATE INDEX IF NOT EXISTS account_billing_customer_idx
    ON account (billing_customer_id) WHERE billing_customer_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS account_billing_subscription_idx
    ON account (billing_subscription_id) WHERE billing_subscription_id IS NOT NULL;
