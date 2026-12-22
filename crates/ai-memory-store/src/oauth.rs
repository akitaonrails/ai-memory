//! OAuth 2.1 authorization codes, grants and hashed tokens for `/mcp` (#2950).
//!
//! Every function that writes takes `&mut Connection` and runs inside one
//! transaction on the writer thread, so a code exchange or a refresh either
//! happens completely or not at all. Secrets are stored as unpeppered
//! SHA-256 (see `V130__oauth.sql`).

use ai_memory_core::{ApiCredentialId, User, UserId};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::error::{StoreError, StoreResult};
use crate::users::{TOKEN_HASH_LEN, TOKEN_RAW_LEN, constant_time_eq, row_to_user};

/// Authorization codes live two minutes.
pub const AUTHORIZATION_CODE_TTL_MICROS: i64 = 120 * 1_000_000;
/// Access tokens live one hour.
pub const ACCESS_TOKEN_TTL_SECS: i64 = 3_600;
/// Refresh tokens live thirty days from issue (renewed on every rotation).
pub const REFRESH_TOKEN_TTL_MICROS: i64 = 30 * 24 * 3_600 * 1_000_000;

const METHOD_PASSWORD: &str = "password";
const METHOD_API_KEY: &str = "api_key";

/// How the user proved who they are on the authorization page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OAuthSignIn {
    /// Username and password.
    Password,
    /// A native `aim_` key; the grant dies with that credential.
    ApiKey(ApiCredentialId),
}

/// What the caller verified on the authorization page, re-checked inside the
/// issuing transaction so a password change or key rotation that commits
/// between the check and the insert cannot leave a code the cascade never saw.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignInProof {
    /// The PHC string the password was verified against.
    PasswordHash(String),
    /// The stored hash of the `aim_` key that was verified.
    ApiKeyHash([u8; TOKEN_HASH_LEN]),
}

/// Everything the authorization step records about a code.
#[derive(Debug, Clone)]
pub struct NewAuthorizationCode {
    /// Signed-in user.
    pub user_id: UserId,
    /// Sign-in method (and credential for the key method).
    pub sign_in: OAuthSignIn,
    /// What was verified for that method; must match the method.
    pub proof: SignInProof,
    /// OAuth client identifier.
    pub client_id: String,
    /// Client display name at authorization time.
    pub client_name: Option<String>,
    /// Redirect URI the code was issued for.
    pub redirect_uri: String,
    /// PKCE S256 challenge.
    pub code_challenge: String,
    /// Canonical resource (audience) the tokens will be bound to.
    pub resource: String,
    /// Granted scope.
    pub scope: String,
}

/// What the token request must repeat for the code to be redeemable.
#[derive(Debug, Clone)]
pub struct CodeBinding {
    /// OAuth client identifier.
    pub client_id: String,
    /// Redirect URI.
    pub redirect_uri: String,
    /// Resource.
    pub resource: String,
}

/// Hashes of a freshly generated access and refresh token.
#[derive(Debug, Clone)]
pub struct NewTokenPair {
    /// SHA-256 of the `amo_` access token.
    pub access_hash: [u8; TOKEN_HASH_LEN],
    /// SHA-256 of the `amr_` refresh token.
    pub refresh_hash: [u8; TOKEN_HASH_LEN],
}

/// Result of redeeming a code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExchangeOutcome {
    /// Grant created and a token pair stored.
    Issued {
        /// The new grant.
        grant_id: Uuid,
        /// Scope granted.
        scope: String,
    },
    /// Unknown, expired, mismatched or failing PKCE; the code is untouched.
    Rejected,
    /// The code was already used; the grant it created is now revoked.
    Replayed,
}

/// Result of rotating a refresh token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefreshOutcome {
    /// Old token consumed, new pair stored.
    Issued {
        /// The grant the tokens belong to.
        grant_id: Uuid,
        /// Scope of the grant.
        scope: String,
    },
    /// Unknown, expired, revoked grant, or another client or resource.
    Rejected,
    /// The token was already used; the whole grant is now revoked.
    Reused,
}

/// A user authenticated by an access token.
#[derive(Debug, Clone)]
pub struct OAuthAccessUser {
    /// The signed-in user.
    pub user: User,
    /// The grant the token belongs to.
    pub grant_id: Uuid,
}

/// `<prefix>` + 43 base64url characters (256 bits).
///
/// # Errors
/// [`StoreError::Os`] when the CSPRNG fails.
pub fn generate_oauth_secret(prefix: &str) -> StoreResult<String> {
    let mut bytes = [0u8; TOKEN_RAW_LEN];
    getrandom::fill(&mut bytes)
        .map_err(|e| StoreError::Os(format!("os csprng failed during oauth secret: {e}")))?;
    Ok(format!("{prefix}{}", URL_SAFE_NO_PAD.encode(bytes)))
}

/// RFC 7636 S256: the verifier is 43 to 128 unreserved characters and
/// `BASE64URL(SHA256(verifier))` equals the challenge (constant time).
#[must_use]
pub fn pkce_s256_matches(verifier: &str, challenge: &str) -> bool {
    let len = verifier.len();
    if !(43..=128).contains(&len)
        || !verifier
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~'))
    {
        return false;
    }
    let computed = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    constant_time_eq(computed.as_bytes(), challenge.as_bytes())
}

fn uuid_from_blob(bytes: &[u8], idx: usize) -> rusqlite::Result<Uuid> {
    Uuid::from_slice(bytes).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(
            idx,
            rusqlite::types::Type::Blob,
            Box::new(std::io::Error::other(e.to_string())),
        )
    })
}

/// Rows each bounded prune statement removes per call, so a backlog drains
/// over a few issues instead of in one long transaction on the writer thread.
const PRUNE_BATCH: i64 = 256;

/// Drop expired unused codes, expired tokens, dead grants and the used codes
/// of grants that are gone. Called from the same transaction that inserts new
/// rows; there is no scheduler.
fn prune_expired(conn: &Connection, now: i64) -> StoreResult<()> {
    // A used code stays (one row per grant) so a late replay still finds it and
    // revokes its grant; only codes nobody redeemed are dropped.
    conn.execute(
        "DELETE FROM oauth_codes WHERE used_at IS NULL AND expires_at < ?1",
        [now],
    )?;
    // Unlike a used code, an expired refresh token (used or not) can no longer
    // mint anything, and keeping every rotated token would grow the table on
    // each refresh.
    conn.execute("DELETE FROM oauth_tokens WHERE expires_at < ?1", [now])?;
    // A revoked grant never mints again, and neither does one whose every
    // token has expired (no refresh token is left to rotate). Its tokens go
    // with it through `ON DELETE CASCADE`. `created_at < now` spares the grant
    // an exchange in this same transaction just created, whose tokens are
    // inserted after the prune.
    conn.execute(
        "DELETE FROM oauth_grants WHERE rowid IN ( \
             SELECT g.rowid FROM oauth_grants g \
             WHERE g.created_at < ?1 \
               AND (g.revoked_at IS NOT NULL \
                    OR NOT EXISTS (SELECT 1 FROM oauth_tokens t WHERE t.grant_id = g.id)) \
             LIMIT ?2)",
        params![now, PRUNE_BATCH],
    )?;
    // A used code is kept only so a replay can revoke its grant; once the
    // grant is gone there is nothing left to revoke.
    conn.execute(
        "DELETE FROM oauth_codes WHERE rowid IN ( \
             SELECT c.rowid FROM oauth_codes c \
             WHERE c.used_at IS NOT NULL \
               AND NOT EXISTS (SELECT 1 FROM oauth_grants g WHERE g.id = c.grant_id) \
             LIMIT ?1)",
        [PRUNE_BATCH],
    )?;
    Ok(())
}

fn revoke_grant(conn: &Connection, grant_id: &[u8], now: i64) -> StoreResult<()> {
    conn.execute(
        "UPDATE oauth_grants SET revoked_at = ?2 WHERE id = ?1 AND revoked_at IS NULL",
        params![grant_id, now],
    )?;
    Ok(())
}

fn insert_token_pair(
    conn: &Connection,
    grant_id: &[u8],
    tokens: &NewTokenPair,
    now: i64,
) -> StoreResult<()> {
    let access_expires = now.saturating_add(ACCESS_TOKEN_TTL_SECS.saturating_mul(1_000_000));
    let refresh_expires = now.saturating_add(REFRESH_TOKEN_TTL_MICROS);
    for (hash, kind, expires) in [
        (&tokens.access_hash, "access", access_expires),
        (&tokens.refresh_hash, "refresh", refresh_expires),
    ] {
        conn.execute(
            "INSERT INTO oauth_tokens (token_hash, grant_id, kind, created_at, expires_at) \
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![hash.as_slice(), grant_id, kind, now, expires],
        )
        .map_err(crate::users::map_unique_violation)?;
    }
    Ok(())
}

/// Store a new authorization code, pruning expired rows in the same
/// transaction.
///
/// # Errors
/// [`StoreError::InvalidState`] when the sign-in proof no longer holds (or does
/// not match the method), SQL failures, including a hash collision
/// ([`StoreError::Duplicate`]).
pub(crate) fn insert_authorization_code(
    conn: &mut Connection,
    now: i64,
    code_hash: &[u8; TOKEN_HASH_LEN],
    code: &NewAuthorizationCode,
) -> StoreResult<()> {
    let (method, credential) = match code.sign_in {
        OAuthSignIn::Password => (METHOD_PASSWORD, None),
        OAuthSignIn::ApiKey(id) => (METHOD_API_KEY, Some(id)),
    };
    let tx = conn.transaction()?;
    let valid = match (&code.sign_in, &code.proof) {
        (OAuthSignIn::Password, SignInProof::PasswordHash(phc)) => tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM users WHERE id = ?1 AND password_hash = ?2 \
             AND disabled_at IS NULL AND must_change_password = 0)",
            params![code.user_id.as_bytes(), phc],
            |r| r.get::<_, bool>(0),
        )?,
        (OAuthSignIn::ApiKey(id), SignInProof::ApiKeyHash(hash)) => tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM api_credentials WHERE id = ?1 AND user_id = ?2 \
             AND token_hash = ?3 AND revoked_at IS NULL \
             AND (expires_at IS NULL OR expires_at > ?4))",
            params![id.as_bytes(), code.user_id.as_bytes(), hash.as_slice(), now],
            |r| r.get::<_, bool>(0),
        )?,
        _ => false,
    };
    if !valid {
        return Err(StoreError::InvalidState(
            "credentials no longer valid".into(),
        ));
    }
    prune_expired(&tx, now)?;
    tx.execute(
        "INSERT INTO oauth_codes \
         (code_hash, user_id, method, api_credential_id, client_id, client_name, redirect_uri, \
          code_challenge, resource, scope, created_at, expires_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        params![
            code_hash.as_slice(),
            code.user_id.as_bytes(),
            method,
            credential.map(|id| id.as_bytes().to_vec()),
            code.client_id,
            code.client_name,
            code.redirect_uri,
            code.code_challenge,
            code.resource,
            code.scope,
            now,
            now.saturating_add(AUTHORIZATION_CODE_TTL_MICROS),
        ],
    )
    .map_err(crate::users::map_unique_violation)?;
    tx.commit()?;
    Ok(())
}

struct CodeRow {
    user_id: Vec<u8>,
    method: String,
    api_credential_id: Option<Vec<u8>>,
    client_id: String,
    client_name: Option<String>,
    redirect_uri: String,
    code_challenge: String,
    resource: String,
    scope: String,
    expires_at: i64,
    used_at: Option<i64>,
    grant_id: Option<Vec<u8>>,
}

/// Redeem a code: one transaction that marks it used, creates the grant and
/// stores the first token pair. A second use revokes the grant the first
/// created.
///
/// # Errors
/// SQL failures.
pub(crate) fn exchange_authorization_code(
    conn: &mut Connection,
    now: i64,
    code_hash: &[u8; TOKEN_HASH_LEN],
    binding: &CodeBinding,
    code_verifier: &str,
    tokens: &NewTokenPair,
) -> StoreResult<ExchangeOutcome> {
    let tx = conn.transaction()?;
    let row = tx
        .query_row(
            "SELECT user_id, method, api_credential_id, client_id, client_name, redirect_uri, \
                    code_challenge, resource, scope, expires_at, used_at, grant_id \
             FROM oauth_codes WHERE code_hash = ?1",
            [code_hash.as_slice()],
            |r| {
                Ok(CodeRow {
                    user_id: r.get(0)?,
                    method: r.get(1)?,
                    api_credential_id: r.get(2)?,
                    client_id: r.get(3)?,
                    client_name: r.get(4)?,
                    redirect_uri: r.get(5)?,
                    code_challenge: r.get(6)?,
                    resource: r.get(7)?,
                    scope: r.get(8)?,
                    expires_at: r.get(9)?,
                    used_at: r.get(10)?,
                    grant_id: r.get(11)?,
                })
            },
        )
        .optional()?;
    let Some(row) = row else {
        return Ok(ExchangeOutcome::Rejected);
    };
    if row.used_at.is_some() {
        if let Some(grant_id) = &row.grant_id {
            revoke_grant(&tx, grant_id, now)?;
        }
        tx.commit()?;
        return Ok(ExchangeOutcome::Replayed);
    }
    if row.expires_at <= now
        || row.client_id != binding.client_id
        || row.redirect_uri != binding.redirect_uri
        || row.resource != binding.resource
        || !pkce_s256_matches(code_verifier, &row.code_challenge)
    {
        return Ok(ExchangeOutcome::Rejected);
    }

    let grant_id = Uuid::now_v7();
    tx.execute(
        "INSERT INTO oauth_grants \
         (id, user_id, client_id, client_name, resource, scope, method, api_credential_id, created_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            grant_id.as_bytes().as_slice(),
            row.user_id,
            row.client_id,
            row.client_name,
            row.resource,
            row.scope,
            row.method,
            row.api_credential_id,
            now,
        ],
    )?;
    tx.execute(
        "UPDATE oauth_codes SET used_at = ?2, grant_id = ?3 WHERE code_hash = ?1",
        params![code_hash.as_slice(), now, grant_id.as_bytes().as_slice()],
    )?;
    prune_expired(&tx, now)?;
    insert_token_pair(&tx, grant_id.as_bytes(), tokens, now)?;
    tx.commit()?;
    Ok(ExchangeOutcome::Issued {
        grant_id,
        scope: row.scope,
    })
}

struct RefreshRow {
    grant_id: Vec<u8>,
    used_at: Option<i64>,
    expires_at: i64,
    client_id: String,
    resource: String,
    scope: String,
    revoked_at: Option<i64>,
    sign_in_live: bool,
}

/// Rotate a refresh token: mark the presented one used and store a new pair.
/// Presenting a used token revokes the whole grant (theft detection).
///
/// # Errors
/// SQL failures.
pub(crate) fn refresh_tokens(
    conn: &mut Connection,
    now: i64,
    refresh_hash: &[u8; TOKEN_HASH_LEN],
    client_id: &str,
    resource: &str,
    tokens: &NewTokenPair,
) -> StoreResult<RefreshOutcome> {
    let tx = conn.transaction()?;
    let row = tx
        .query_row(
            "SELECT t.grant_id, t.used_at, t.expires_at, g.client_id, g.resource, g.scope, \
                    g.revoked_at, \
                    ((g.method = 'password' AND u.disabled_at IS NULL) \
                     OR (g.method = 'api_key' AND c.id IS NOT NULL AND c.user_id = g.user_id \
                         AND c.revoked_at IS NULL \
                         AND (c.expires_at IS NULL OR c.expires_at > ?2))) \
             FROM oauth_tokens t \
             JOIN oauth_grants g ON g.id = t.grant_id \
             JOIN users u ON u.id = g.user_id \
             LEFT JOIN api_credentials c ON c.id = g.api_credential_id \
             WHERE t.token_hash = ?1 AND t.kind = 'refresh'",
            params![refresh_hash.as_slice(), now],
            |r| {
                Ok(RefreshRow {
                    grant_id: r.get(0)?,
                    used_at: r.get(1)?,
                    expires_at: r.get(2)?,
                    client_id: r.get(3)?,
                    resource: r.get(4)?,
                    scope: r.get(5)?,
                    revoked_at: r.get(6)?,
                    sign_in_live: r.get(7)?,
                })
            },
        )
        .optional()?;
    let Some(RefreshRow {
        grant_id,
        used_at,
        expires_at,
        client_id: g_client,
        resource: g_resource,
        scope,
        revoked_at,
        sign_in_live,
    }) = row
    else {
        return Ok(RefreshOutcome::Rejected);
    };
    if used_at.is_some() {
        revoke_grant(&tx, &grant_id, now)?;
        tx.commit()?;
        return Ok(RefreshOutcome::Reused);
    }
    // Same liveness rule as the access lookup, so a refresh cannot outlive the
    // credential the grant came from. Rejected, not revoked: the grant row is
    // left as it is.
    if expires_at <= now
        || revoked_at.is_some()
        || !sign_in_live
        || g_client != client_id
        || g_resource != resource
    {
        return Ok(RefreshOutcome::Rejected);
    }
    tx.execute(
        "UPDATE oauth_tokens SET used_at = ?2 WHERE token_hash = ?1",
        params![refresh_hash.as_slice(), now],
    )?;
    prune_expired(&tx, now)?;
    insert_token_pair(&tx, &grant_id, tokens, now)?;
    // Convert before commit so a bad id rolls the rotation back.
    let grant_uuid = uuid_from_blob(&grant_id, 0)?;
    tx.commit()?;
    Ok(RefreshOutcome::Issued {
        grant_id: grant_uuid,
        scope,
    })
}

/// End every password grant of `user_id` and drop its unused password codes.
/// Called next to each `revoke_user_sessions`: a password connection behaves
/// like a web session. The unused codes go too, so a code issued before the
/// change cannot mint a live grant after it. Key grants and key codes are left
/// alone (they follow their `aim_` key). Returns the grants revoked.
///
/// # Errors
/// SQL failures.
pub(crate) fn revoke_password_grants(
    conn: &Connection,
    user_id: UserId,
    now: i64,
) -> StoreResult<u64> {
    let rows = conn.execute(
        "UPDATE oauth_grants SET revoked_at = ?2 \
         WHERE user_id = ?1 AND method = 'password' AND revoked_at IS NULL",
        params![user_id.as_bytes(), now],
    )?;
    conn.execute(
        "DELETE FROM oauth_codes WHERE user_id = ?1 AND method = 'password' AND used_at IS NULL",
        [user_id.as_bytes()],
    )?;
    Ok(u64::try_from(rows).unwrap_or(u64::MAX))
}

/// End every grant signed in with `credential_id` and drop its unused codes
/// (same reason as [`revoke_password_grants`]). Returns the grants revoked.
///
/// # Errors
/// SQL failures.
pub(crate) fn revoke_credential_grants(
    conn: &Connection,
    credential_id: ApiCredentialId,
    now: i64,
) -> StoreResult<u64> {
    let rows = conn.execute(
        "UPDATE oauth_grants SET revoked_at = ?2 \
         WHERE api_credential_id = ?1 AND revoked_at IS NULL",
        params![credential_id.as_bytes(), now],
    )?;
    conn.execute(
        "DELETE FROM oauth_codes WHERE api_credential_id = ?1 AND used_at IS NULL",
        [credential_id.as_bytes()],
    )?;
    Ok(u64::try_from(rows).unwrap_or(u64::MAX))
}

/// Best-effort `last_used_at` touch; false when the grant is gone or revoked.
///
/// # Errors
/// SQL failures.
pub(crate) fn touch_grant(conn: &Connection, now: i64, grant_id: Uuid) -> StoreResult<bool> {
    let rows = conn.execute(
        "UPDATE oauth_grants SET last_used_at = ?2 WHERE id = ?1 AND revoked_at IS NULL",
        params![grant_id.as_bytes().as_slice(), now],
    )?;
    Ok(rows > 0)
}

/// Whether a code with this hash is stored, used or not. The token endpoint
/// asks the reader pool first, so a code that was never issued is refused
/// without a writer round trip; a used one still goes to the writer, whose
/// exchange revokes the grant it produced.
///
/// # Errors
/// SQL failures.
pub(crate) fn code_exists(
    conn: &Connection,
    code_hash: &[u8; TOKEN_HASH_LEN],
) -> StoreResult<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM oauth_codes WHERE code_hash = ?1)",
        [code_hash.as_slice()],
        |r| r.get(0),
    )
    .map_err(StoreError::from)
}

/// Whether `client_id` backs a live connection: an unrevoked grant that still
/// holds an unexpired refresh token. Such a client may refetch its metadata
/// document outside the anonymous fetch budget.
///
/// # Errors
/// SQL failures.
pub(crate) fn client_has_live_grant(
    conn: &Connection,
    now: i64,
    client_id: &str,
) -> StoreResult<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM oauth_grants g \
           JOIN oauth_tokens t ON t.grant_id = g.id \
           WHERE g.client_id = ?1 AND g.revoked_at IS NULL \
             AND t.kind = 'refresh' AND t.used_at IS NULL AND t.expires_at > ?2)",
        params![client_id, now],
        |r| r.get(0),
    )
    .map_err(StoreError::from)
}

/// Whether a refresh token with this hash is stored, used or not (same
/// reason as [`code_exists`]; a used one still reaches the writer, whose
/// rotation revokes the grant on reuse).
///
/// # Errors
/// SQL failures.
pub(crate) fn refresh_token_exists(
    conn: &Connection,
    refresh_hash: &[u8; TOKEN_HASH_LEN],
) -> StoreResult<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM oauth_tokens WHERE token_hash = ?1 AND kind = 'refresh')",
        [refresh_hash.as_slice()],
        |r| r.get(0),
    )
    .map_err(StoreError::from)
}

/// Resolve an access token to its user. In one query: the token is an
/// unexpired access token, its grant is live and bound to `resource`, and the
/// sign-in method's own rule holds. A password grant needs an enabled user; a
/// key grant needs its credential unrevoked and unexpired and ignores
/// `users.disabled_at`, exactly as the `aim_` key itself does.
///
/// # Errors
/// SQL failures.
pub(crate) fn find_access_user(
    conn: &Connection,
    now: i64,
    access_hash: &[u8; TOKEN_HASH_LEN],
    resource: &str,
) -> StoreResult<Option<OAuthAccessUser>> {
    conn.query_row(
        "SELECT g.id, u.id, u.username, u.name, u.email, u.created_at, u.last_seen_at, \
                u.role, u.must_change_password, u.disabled_at, u.password_hash \
         FROM oauth_tokens t \
         JOIN oauth_grants g ON g.id = t.grant_id \
         JOIN users u ON u.id = g.user_id \
         LEFT JOIN api_credentials c ON c.id = g.api_credential_id \
         WHERE t.token_hash = ?1 AND t.kind = 'access' AND t.expires_at > ?2 \
           AND g.revoked_at IS NULL AND g.resource = ?3 \
           AND ((g.method = 'password' AND u.disabled_at IS NULL) \
             OR (g.method = 'api_key' AND c.id IS NOT NULL AND c.user_id = g.user_id \
                 AND c.revoked_at IS NULL \
                 AND (c.expires_at IS NULL OR c.expires_at > ?2)))",
        params![access_hash.as_slice(), now, resource],
        |row| {
            let gid: Vec<u8> = row.get(0)?;
            Ok(OAuthAccessUser {
                grant_id: uuid_from_blob(&gid, 0)?,
                user: row_to_user(row, 1)?,
            })
        },
    )
    .optional()
    .map_err(StoreError::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_s256_matches_rfc7636_appendix_b() {
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        let challenge = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
        assert!(pkce_s256_matches(verifier, challenge));
        let wrong = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXl";
        assert!(!pkce_s256_matches(wrong, challenge));
        // 42 characters: one short of the minimum.
        assert!(!pkce_s256_matches(&verifier[..42], challenge));
        // 129 characters: one over the maximum.
        assert!(!pkce_s256_matches(&"a".repeat(129), challenge));
        // A reserved character inside an otherwise valid length.
        let bad = format!("{}!", &verifier[..42]);
        assert_eq!(bad.len(), 43);
        assert!(!pkce_s256_matches(&bad, challenge));
    }

    #[test]
    fn generate_oauth_secret_has_prefix_and_256_bits() {
        let secret = generate_oauth_secret(ai_memory_core::OAUTH_ACCESS_TOKEN_PREFIX).unwrap();
        let rest = secret.strip_prefix("amo_").unwrap();
        assert_eq!(rest.len(), 43);
        assert!(
            rest.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        );
        assert_ne!(
            secret,
            generate_oauth_secret(ai_memory_core::OAUTH_ACCESS_TOKEN_PREFIX).unwrap()
        );
    }
}
