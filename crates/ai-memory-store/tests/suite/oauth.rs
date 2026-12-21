//! OAuth codes, grants and tokens (#2950): the store-level contract the token
//! endpoint and the `/mcp` bearer rung build on.

use ai_memory_core::{
    ApiCredentialId, NewUser, OAUTH_ACCESS_TOKEN_PREFIX, OAUTH_CODE_PREFIX,
    OAUTH_REFRESH_TOKEN_PREFIX, UserId, UserRole,
};
use ai_memory_store::oauth::{ACCESS_TOKEN_TTL_SECS, REFRESH_TOKEN_TTL_MICROS};
use ai_memory_store::{
    CodeBinding, ExchangeOutcome, NewAuthorizationCode, NewTokenPair, OAuthSignIn, RefreshOutcome,
    Store, TOKEN_HASH_LEN, TokenPepper, generate_api_key, generate_oauth_secret,
    hash_session_secret, hash_token,
};
use rusqlite::{Connection, params};

const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
const CHALLENGE: &str = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
const RESOURCE: &str = "https://memory.example/mcp";

struct Fixture {
    _tmp: tempfile::TempDir,
    store: Store,
    user_id: UserId,
    credential_id: ApiCredentialId,
}

async fn fixture() -> Fixture {
    let tmp = tempfile::TempDir::new().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let phc = ai_memory_store::password::hash_password("password-for-test".into())
        .await
        .unwrap();
    let user = store
        .writer
        .create_human_user(
            NewUser {
                username: "alice".into(),
                name: None,
                email: None,
            },
            UserRole::User,
            Some(phc),
            false,
        )
        .await
        .unwrap();
    let key = generate_api_key().unwrap();
    let hash = hash_token(&key, &TokenPepper::new("test-pepper-1234567890abcdef"));
    let credential_id = store
        .writer
        .create_api_credential(ApiCredentialId::new(), user, "cli".into(), hash, None)
        .await
        .unwrap();
    Fixture {
        _tmp: tmp,
        store,
        user_id: user,
        credential_id,
    }
}

fn new_code(f: &Fixture, sign_in: OAuthSignIn) -> NewAuthorizationCode {
    NewAuthorizationCode {
        user_id: f.user_id,
        sign_in,
        client_id: "https://client.example/meta.json".into(),
        client_name: Some("Client".into()),
        redirect_uri: "https://client.example/cb".into(),
        code_challenge: CHALLENGE.into(),
        resource: RESOURCE.into(),
        scope: "mcp".into(),
    }
}

fn binding() -> CodeBinding {
    CodeBinding {
        client_id: "https://client.example/meta.json".into(),
        redirect_uri: "https://client.example/cb".into(),
        resource: RESOURCE.into(),
    }
}

struct Tokens {
    access: [u8; TOKEN_HASH_LEN],
    refresh: [u8; TOKEN_HASH_LEN],
}

fn tokens() -> (NewTokenPair, Tokens) {
    let access = hash_session_secret(&generate_oauth_secret(OAUTH_ACCESS_TOKEN_PREFIX).unwrap());
    let refresh = hash_session_secret(&generate_oauth_secret(OAUTH_REFRESH_TOKEN_PREFIX).unwrap());
    (
        NewTokenPair {
            access_hash: access,
            refresh_hash: refresh,
        },
        Tokens { access, refresh },
    )
}

fn code_hash() -> [u8; TOKEN_HASH_LEN] {
    hash_session_secret(&generate_oauth_secret(OAUTH_CODE_PREFIX).unwrap())
}

/// Insert a code and redeem it; returns the grant id and the first pair.
async fn connect(f: &Fixture, sign_in: OAuthSignIn) -> (uuid::Uuid, Tokens) {
    let hash = code_hash();
    f.store
        .writer
        .insert_oauth_code(hash, new_code(f, sign_in))
        .await
        .unwrap();
    let (pair, t) = tokens();
    let outcome = f
        .store
        .writer
        .exchange_oauth_code(hash, binding(), VERIFIER.into(), pair)
        .await
        .unwrap();
    let ExchangeOutcome::Issued { grant_id, .. } = outcome else {
        panic!("expected Issued, got {outcome:?}");
    };
    (grant_id, t)
}

async fn lookup(f: &Fixture, access: [u8; TOKEN_HASH_LEN]) -> bool {
    f.store
        .reader
        .find_oauth_access_user(access, RESOURCE.into())
        .await
        .unwrap()
        .is_some()
}

fn raw(f: &Fixture) -> Connection {
    let conn = Connection::open(f.store.db_path()).unwrap();
    conn.pragma_update(None, "foreign_keys", "ON").unwrap();
    conn
}

#[tokio::test]
async fn code_exchange_issues_a_grant_and_a_token_pair() {
    let f = fixture().await;
    let hash = code_hash();
    f.store
        .writer
        .insert_oauth_code(hash, new_code(&f, OAuthSignIn::Password))
        .await
        .unwrap();
    let (pair, t) = tokens();
    let outcome = f
        .store
        .writer
        .exchange_oauth_code(hash, binding(), VERIFIER.into(), pair)
        .await
        .unwrap();
    assert!(matches!(
        &outcome,
        ExchangeOutcome::Issued { scope, .. } if scope == "mcp"
    ));
    let found = f
        .store
        .reader
        .find_oauth_access_user(t.access, RESOURCE.into())
        .await
        .unwrap()
        .expect("token resolves");
    assert_eq!(found.user.id, f.user_id);
    assert!(
        f.store
            .reader
            .find_oauth_access_user(t.access, "https://other.example/mcp".into())
            .await
            .unwrap()
            .is_none()
    );
    // The refresh token is not an access token.
    assert!(!lookup(&f, t.refresh).await);
    assert!(
        f.store
            .writer
            .touch_oauth_grant(found.grant_id)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn a_code_exchanges_once_and_a_replay_revokes_its_grant() {
    let f = fixture().await;
    let hash = code_hash();
    f.store
        .writer
        .insert_oauth_code(hash, new_code(&f, OAuthSignIn::Password))
        .await
        .unwrap();
    let (pair, first) = tokens();
    let outcome = f
        .store
        .writer
        .exchange_oauth_code(hash, binding(), VERIFIER.into(), pair)
        .await
        .unwrap();
    assert!(matches!(outcome, ExchangeOutcome::Issued { .. }));
    assert!(lookup(&f, first.access).await);
    let (pair, second) = tokens();
    let outcome = f
        .store
        .writer
        .exchange_oauth_code(hash, binding(), VERIFIER.into(), pair)
        .await
        .unwrap();
    assert_eq!(outcome, ExchangeOutcome::Replayed);
    assert!(!lookup(&f, first.access).await);
    assert!(!lookup(&f, second.access).await);
}

#[tokio::test]
async fn exchange_refuses_a_wrong_verifier_binding_or_expired_code() {
    let f = fixture().await;
    let cases: Vec<(&str, String, CodeBinding, bool)> = vec![
        ("verifier", "a".repeat(43), binding(), false),
        (
            "client_id",
            VERIFIER.into(),
            CodeBinding {
                client_id: "https://evil.example/meta.json".into(),
                ..binding()
            },
            false,
        ),
        (
            "redirect_uri",
            VERIFIER.into(),
            CodeBinding {
                redirect_uri: "https://client.example/other".into(),
                ..binding()
            },
            false,
        ),
        (
            "resource",
            VERIFIER.into(),
            CodeBinding {
                resource: "https://other.example/mcp".into(),
                ..binding()
            },
            false,
        ),
        ("expired", VERIFIER.into(), binding(), true),
        ("control", VERIFIER.into(), binding(), false),
    ];
    for (name, verifier, bind, expired) in cases {
        let hash = code_hash();
        if expired {
            // Issued long ago (microsecond 1_000_000), so its two minutes are over.
            let mut conn = raw(&f);
            crate::oauth::insert_authorization_code(
                &mut conn,
                1_000_000,
                &hash,
                &new_code(&f, OAuthSignIn::Password),
            )
            .unwrap();
        } else {
            f.store
                .writer
                .insert_oauth_code(hash, new_code(&f, OAuthSignIn::Password))
                .await
                .unwrap();
        }
        let (pair, _) = tokens();
        let outcome = f
            .store
            .writer
            .exchange_oauth_code(hash, bind, verifier, pair)
            .await
            .unwrap();
        if name == "control" {
            assert!(matches!(outcome, ExchangeOutcome::Issued { .. }), "{name}");
        } else {
            assert_eq!(outcome, ExchangeOutcome::Rejected, "{name}");
        }
        if name == "verifier" {
            // A refused attempt does not burn the code: the right verifier
            // still redeems it.
            let (pair, _) = tokens();
            let again = f
                .store
                .writer
                .exchange_oauth_code(hash, binding(), VERIFIER.into(), pair)
                .await
                .unwrap();
            assert!(matches!(again, ExchangeOutcome::Issued { .. }));
        }
    }
}

#[tokio::test]
async fn refresh_rotates_and_reuse_revokes_the_grant() {
    let f = fixture().await;
    let (_, first) = connect(&f, OAuthSignIn::Password).await;
    let (pair, second) = tokens();
    let outcome = f
        .store
        .writer
        .refresh_oauth_tokens(first.refresh, binding().client_id, RESOURCE.into(), pair)
        .await
        .unwrap();
    assert!(matches!(outcome, RefreshOutcome::Issued { .. }));
    assert!(lookup(&f, second.access).await);
    let (pair, third) = tokens();
    let outcome = f
        .store
        .writer
        .refresh_oauth_tokens(first.refresh, binding().client_id, RESOURCE.into(), pair)
        .await
        .unwrap();
    assert_eq!(outcome, RefreshOutcome::Reused);
    for t in [&first, &second, &third] {
        assert!(!lookup(&f, t.access).await);
    }
    // The newer refresh token died with the grant.
    let (pair, _) = tokens();
    let outcome = f
        .store
        .writer
        .refresh_oauth_tokens(second.refresh, binding().client_id, RESOURCE.into(), pair)
        .await
        .unwrap();
    assert_eq!(outcome, RefreshOutcome::Rejected);
}

#[tokio::test]
async fn refresh_refuses_another_client_or_resource() {
    let f = fixture().await;
    let (_, t) = connect(&f, OAuthSignIn::Password).await;
    let right_client = binding().client_id;
    for (client, resource) in [
        ("https://evil.example/meta.json", RESOURCE),
        (right_client.as_str(), "https://other.example/mcp"),
    ] {
        let (pair, _) = tokens();
        let outcome = f
            .store
            .writer
            .refresh_oauth_tokens(t.refresh, client.into(), resource.into(), pair)
            .await
            .unwrap();
        assert_eq!(outcome, RefreshOutcome::Rejected);
    }
    // Still usable by the right client.
    let (pair, _) = tokens();
    let outcome = f
        .store
        .writer
        .refresh_oauth_tokens(t.refresh, right_client, RESOURCE.into(), pair)
        .await
        .unwrap();
    assert!(matches!(outcome, RefreshOutcome::Issued { .. }));
}

#[tokio::test]
async fn access_lookup_requires_live_token_grant_and_resource() {
    let f = fixture().await;
    let (grant_id, t) = connect(&f, OAuthSignIn::Password).await;
    assert!(lookup(&f, t.access).await);

    let conn = raw(&f);
    // Expired token.
    conn.execute("UPDATE oauth_tokens SET expires_at = 1", [])
        .unwrap();
    assert!(!lookup(&f, t.access).await);
    conn.execute("UPDATE oauth_tokens SET expires_at = ?1", [i64::MAX / 2])
        .unwrap();
    assert!(lookup(&f, t.access).await);
    // Revoked grant.
    conn.execute(
        "UPDATE oauth_grants SET revoked_at = 5 WHERE id = ?1",
        params![grant_id.as_bytes().as_slice()],
    )
    .unwrap();
    assert!(!lookup(&f, t.access).await);
    assert!(!f.store.writer.touch_oauth_grant(grant_id).await.unwrap());
    // Lifetimes: one hour for access, thirty days for refresh.
    assert_eq!(ACCESS_TOKEN_TTL_SECS, 3_600);
    assert_eq!(REFRESH_TOKEN_TTL_MICROS, 30 * 24 * 3_600 * 1_000_000);
}

#[tokio::test]
async fn sign_in_method_decides_what_the_lookup_checks() {
    let f = fixture().await;
    let (_, password) = connect(&f, OAuthSignIn::Password).await;
    let (_, keyed) = connect(&f, OAuthSignIn::ApiKey(f.credential_id)).await;
    assert!(lookup(&f, password.access).await);
    assert!(lookup(&f, keyed.access).await);

    let conn = raw(&f);
    // A disabled user ends the password grant but not the key grant, as for
    // the `aim_` key itself.
    conn.execute("UPDATE users SET disabled_at = 5", [])
        .unwrap();
    assert!(!lookup(&f, password.access).await);
    assert!(lookup(&f, keyed.access).await);
    // A revoked key ends the key grant.
    conn.execute("UPDATE api_credentials SET revoked_at = 5", [])
        .unwrap();
    assert!(!lookup(&f, keyed.access).await);
    // An expired key too.
    conn.execute(
        "UPDATE api_credentials SET revoked_at = NULL, expires_at = 5",
        [],
    )
    .unwrap();
    assert!(!lookup(&f, keyed.access).await);
}

#[tokio::test]
async fn expired_codes_and_tokens_are_pruned_on_issue() {
    let f = fixture().await;
    let (grant_id, _) = connect(&f, OAuthSignIn::Password).await;
    let conn = raw(&f);
    conn.execute(
        "INSERT INTO oauth_codes (code_hash, user_id, method, client_id, redirect_uri, \
         code_challenge, resource, scope, created_at, expires_at) \
         VALUES (randomblob(32), ?1, 'password', 'c', 'r', 'x', 'r', 'mcp', 1, 2)",
        params![f.user_id.as_bytes().as_slice()],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO oauth_tokens (token_hash, grant_id, kind, created_at, expires_at) \
         VALUES (randomblob(32), ?1, 'access', 1, 2)",
        params![grant_id.as_bytes().as_slice()],
    )
    .unwrap();
    let count = |sql: &str| -> i64 { conn.query_row(sql, [], |r| r.get(0)).unwrap() };
    assert_eq!(
        count("SELECT COUNT(*) FROM oauth_tokens WHERE expires_at < 1000"),
        1
    );
    f.store
        .writer
        .insert_oauth_code(code_hash(), new_code(&f, OAuthSignIn::Password))
        .await
        .unwrap();
    assert_eq!(
        count("SELECT COUNT(*) FROM oauth_codes WHERE expires_at < 1000"),
        0
    );
    assert_eq!(
        count("SELECT COUNT(*) FROM oauth_tokens WHERE expires_at < 1000"),
        0
    );
    // Live rows survive the prune.
    assert_eq!(count("SELECT COUNT(*) FROM oauth_tokens"), 2);
}

#[tokio::test]
async fn a_code_replayed_after_expiry_still_revokes_its_grant() {
    let f = fixture().await;
    let hash = code_hash();
    f.store
        .writer
        .insert_oauth_code(hash, new_code(&f, OAuthSignIn::Password))
        .await
        .unwrap();
    let (pair, first) = tokens();
    let outcome = f
        .store
        .writer
        .exchange_oauth_code(hash, binding(), VERIFIER.into(), pair)
        .await
        .unwrap();
    assert!(matches!(outcome, ExchangeOutcome::Issued { .. }));
    assert!(lookup(&f, first.access).await);

    // Another issue long after the first code expired triggers the prune.
    let mut conn = raw(&f);
    let later = i64::MAX / 4;
    crate::oauth::insert_authorization_code(
        &mut conn,
        later,
        &code_hash(),
        &new_code(&f, OAuthSignIn::Password),
    )
    .unwrap();

    let (pair, _) = tokens();
    let outcome = f
        .store
        .writer
        .exchange_oauth_code(hash, binding(), VERIFIER.into(), pair)
        .await
        .unwrap();
    assert_eq!(outcome, ExchangeOutcome::Replayed);
    assert!(!lookup(&f, first.access).await);
}
