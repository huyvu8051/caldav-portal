-- OAuth 2.1 tables for the remote /mcp endpoint and login return_to support.
-- Idempotent: runs on every process start alongside 0001 and 0002.

ALTER TABLE login_flow
    ADD COLUMN IF NOT EXISTS return_to text;

CREATE TABLE IF NOT EXISTS mcp_oauth_client (
    client_id                  text PRIMARY KEY,
    client_secret_hash         text,
    client_name                text NOT NULL DEFAULT 'MCP Client',
    redirect_uris              text[] NOT NULL,
    token_endpoint_auth_method text NOT NULL DEFAULT 'none',
    created_at                 timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE IF NOT EXISTS mcp_consent_flow (
    csrf           text PRIMARY KEY,
    account_id     bigint NOT NULL REFERENCES account(id) ON DELETE CASCADE,
    client_id      text NOT NULL,
    client_name    text NOT NULL,
    redirect_uri   text NOT NULL,
    state          text,
    code_challenge text NOT NULL,
    scope          text NOT NULL,
    resource       text,
    expires_at     timestamptz NOT NULL,
    created_at     timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX IF NOT EXISTS mcp_consent_flow_expires_idx
    ON mcp_consent_flow (expires_at);

CREATE TABLE IF NOT EXISTS mcp_oauth_code (
    code_hash      text PRIMARY KEY,
    account_id     bigint NOT NULL REFERENCES account(id) ON DELETE CASCADE,
    client_id      text NOT NULL,
    client_name    text NOT NULL,
    redirect_uri   text NOT NULL,
    code_challenge text NOT NULL,
    scope          text NOT NULL,
    resource       text,
    expires_at     timestamptz NOT NULL,
    created_at     timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX IF NOT EXISTS mcp_oauth_code_expires_idx
    ON mcp_oauth_code (expires_at);

CREATE TABLE IF NOT EXISTS mcp_oauth_token (
    id                 bigserial PRIMARY KEY,
    account_id         bigint NOT NULL REFERENCES account(id) ON DELETE CASCADE,
    client_id          text NOT NULL,
    client_name        text NOT NULL,
    scope              text NOT NULL,
    resource           text,
    access_token_hash  text NOT NULL UNIQUE,
    refresh_token_hash text NOT NULL UNIQUE,
    access_expires_at  timestamptz NOT NULL,
    refresh_expires_at timestamptz NOT NULL,
    revoked_at         timestamptz,
    last_used_at       timestamptz,
    created_at         timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX IF NOT EXISTS mcp_oauth_token_account_idx
    ON mcp_oauth_token (account_id) WHERE revoked_at IS NULL;
