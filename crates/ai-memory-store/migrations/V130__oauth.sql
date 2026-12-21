-- OAuth 2.1 sign-in for /mcp (#2950): authorization codes, per-connection
-- grants and hashed access/refresh tokens. Every secret is stored as an
-- unpeppered SHA-256 (the secrets are 256 bits from the CSPRNG, and password
-- sign-in must work on a server without a pepper). The migration only adds
-- empty tables; nothing existing is touched.

-- A grant is one connection of one client to one user. Revoking it
-- (revoked_at) kills every token issued under it. The key method pins the
-- api_credentials row the sign-in used, so revoking that key ends the grant.
CREATE TABLE oauth_grants (
    id                BLOB NOT NULL PRIMARY KEY,
    user_id           BLOB NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    client_id         TEXT NOT NULL,
    client_name       TEXT,
    resource          TEXT NOT NULL,
    scope             TEXT NOT NULL,
    method            TEXT NOT NULL CHECK (method IN ('password', 'api_key')),
    api_credential_id BLOB REFERENCES api_credentials(id) ON DELETE CASCADE,
    created_at        INTEGER NOT NULL,
    last_used_at      INTEGER,
    revoked_at        INTEGER,
    CHECK ((method = 'api_key') = (api_credential_id IS NOT NULL))
);

CREATE INDEX idx_oauth_grants_user ON oauth_grants(user_id);
CREATE INDEX idx_oauth_grants_api_credential ON oauth_grants(api_credential_id);

-- Single-use authorization codes. grant_id is set on exchange so that a
-- second use of the code can revoke the grant the first use created; it has
-- no foreign key because the grant may be gone by then.
CREATE TABLE oauth_codes (
    code_hash         BLOB NOT NULL PRIMARY KEY CHECK (length(code_hash) = 32),
    user_id           BLOB NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    method            TEXT NOT NULL CHECK (method IN ('password', 'api_key')),
    api_credential_id BLOB REFERENCES api_credentials(id) ON DELETE CASCADE,
    client_id         TEXT NOT NULL,
    client_name       TEXT,
    redirect_uri      TEXT NOT NULL,
    code_challenge    TEXT NOT NULL,
    resource          TEXT NOT NULL,
    scope             TEXT NOT NULL,
    created_at        INTEGER NOT NULL,
    expires_at        INTEGER NOT NULL,
    used_at           INTEGER,
    grant_id          BLOB,
    CHECK ((method = 'api_key') = (api_credential_id IS NOT NULL))
);

-- Every code issue, exchange and refresh prunes expired codes, and each
-- cascade deletes a user's or a key's pending codes, all on the writer
-- thread: without these the deletes scan every code ever issued.
CREATE INDEX idx_oauth_codes_expires ON oauth_codes(expires_at);
CREATE INDEX idx_oauth_codes_user ON oauth_codes(user_id);
CREATE INDEX idx_oauth_codes_api_credential ON oauth_codes(api_credential_id);

CREATE TABLE oauth_tokens (
    token_hash BLOB NOT NULL PRIMARY KEY CHECK (length(token_hash) = 32),
    grant_id   BLOB NOT NULL REFERENCES oauth_grants(id) ON DELETE CASCADE,
    kind       TEXT NOT NULL CHECK (kind IN ('access', 'refresh')),
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    used_at    INTEGER
);

CREATE INDEX idx_oauth_tokens_grant ON oauth_tokens(grant_id);
-- The prune on every issue deletes expired tokens by expiry.
CREATE INDEX idx_oauth_tokens_expires ON oauth_tokens(expires_at);
