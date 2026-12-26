//! OAuth codes, grants and tokens (#2950): the store-level contract the token
//! endpoint and the `/mcp` bearer rung build on.

use ai_memory_core::{
    ApiCredentialId, NewUser, OAUTH_ACCESS_TOKEN_PREFIX, OAUTH_CODE_PREFIX,
    OAUTH_REFRESH_TOKEN_PREFIX, UserId, UserRole,
};
use ai_memory_store::oauth::{ACCESS_TOKEN_TTL_SECS, REFRESH_TOKEN_TTL_MICROS};
use ai_memory_store::{
    CodeBinding, ExchangeOutcome, NewAuthorizationCode, NewTokenPair, OAuthSignIn, RefreshOutcome,
    SignInProof, Store, TOKEN_HASH_LEN, TokenPepper, generate_api_key, generate_oauth_secret,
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

fn key_hash(f: &Fixture) -> [u8; TOKEN_HASH_LEN] {
    raw(f)
        .query_row("SELECT token_hash FROM api_credentials", [], |r| {
            r.get::<_, Vec<u8>>(0).map(|v| v.try_into().unwrap())
        })
        .unwrap()
}

/// A code for `f.user_id` with a proof that is valid right now.
fn new_code(f: &Fixture, sign_in: OAuthSignIn) -> NewAuthorizationCode {
    let proof = match sign_in {
        OAuthSignIn::Password => SignInProof::PasswordHash(user_phc(f)),
        OAuthSignIn::ApiKey(_) => SignInProof::ApiKeyHash(key_hash(f)),
    };
    NewAuthorizationCode {
        user_id: f.user_id,
        sign_in,
        proof,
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
        if !matches!(name, "expired" | "control") {
            // A refused attempt does not burn the code: the right verifier
            // and binding still redeem it.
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

/// Without this the three tables only grow: every connection leaves a used
/// code and a grant row behind, revoked or not. An issue drops revoked
/// grants, grants whose every token expired, their tokens, and the used codes
/// that pointed at them, and keeps a live connection whole.
#[tokio::test]
async fn revoked_and_expired_grants_and_their_codes_are_pruned_on_issue() {
    let f = fixture().await;
    let (live, _) = connect(&f, OAuthSignIn::Password).await;
    let (revoked, _) = connect(&f, OAuthSignIn::Password).await;
    let (expired, _) = connect(&f, OAuthSignIn::Password).await;
    let conn = raw(&f);
    conn.execute(
        "UPDATE oauth_grants SET revoked_at = 1 WHERE id = ?1",
        params![revoked.as_bytes().as_slice()],
    )
    .unwrap();
    conn.execute(
        "UPDATE oauth_tokens SET expires_at = 2 WHERE grant_id = ?1",
        params![expired.as_bytes().as_slice()],
    )
    .unwrap();
    let count = |sql: &str| -> i64 { conn.query_row(sql, [], |r| r.get(0)).unwrap() };
    assert_eq!(count("SELECT COUNT(*) FROM oauth_grants"), 3);
    assert_eq!(count("SELECT COUNT(*) FROM oauth_codes"), 3);
    assert_eq!(count("SELECT COUNT(*) FROM oauth_tokens"), 6);

    f.store
        .writer
        .insert_oauth_code(code_hash(), new_code(&f, OAuthSignIn::Password))
        .await
        .unwrap();

    let ids = |sql: &str| -> Vec<Vec<u8>> {
        conn.prepare(sql)
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    let live = live.as_bytes().to_vec();
    assert_eq!(ids("SELECT id FROM oauth_grants"), vec![live.clone()]);
    assert_eq!(
        ids("SELECT grant_id FROM oauth_tokens"),
        vec![live.clone(), live.clone()],
        "only the live grant's pair is left"
    );
    // The live grant's used code stays (a replay must still revoke it), and
    // so does the code this issue just stored.
    assert_eq!(
        ids("SELECT grant_id FROM oauth_codes WHERE used_at IS NOT NULL"),
        vec![live]
    );
    assert_eq!(
        count("SELECT COUNT(*) FROM oauth_codes WHERE used_at IS NULL"),
        1
    );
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

    // Another issue after the first code and access token expired, while the grant's refresh
    // token still lives, triggers the prune. (Once every token has expired
    // the prune drops the grant and its used code: nothing is left to revoke.)
    let mut conn = raw(&f);
    let issued_at: i64 = raw(&f)
        .query_row("SELECT created_at FROM oauth_grants", [], |r| r.get(0))
        .unwrap();
    let later = issued_at + 2 * ACCESS_TOKEN_TTL_SECS * 1_000_000;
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
    // The prune already dropped the (expired) access token, so a failed lookup
    // proves nothing; the grant row itself must carry the revocation.
    let revoked: Option<i64> = raw(&f)
        .query_row("SELECT revoked_at FROM oauth_grants", [], |r| r.get(0))
        .unwrap();
    assert!(revoked.is_some(), "late replay must revoke the grant");
}

fn insert_web_session(f: &Fixture) -> uuid::Uuid {
    let id = uuid::Uuid::now_v7();
    raw(f)
        .execute(
            "INSERT INTO web_sessions \
             (id, session_hash, user_id, csrf_hash, created_at, last_used_at, expires_at) \
             VALUES (?1, randomblob(32), ?2, randomblob(32), 1, 1, ?3)",
            params![
                id.as_bytes().as_slice(),
                f.user_id.as_bytes().as_slice(),
                i64::MAX / 2
            ],
        )
        .unwrap();
    id
}

fn user_phc(f: &Fixture) -> String {
    raw(f)
        .query_row("SELECT password_hash FROM users", [], |r| r.get(0))
        .unwrap()
}

#[derive(Clone, Copy, Debug)]
enum PasswordEvent {
    Change,
    Reset,
    Disable,
}

async fn run_password_event(f: &Fixture, event: PasswordEvent) {
    match event {
        PasswordEvent::Change => {
            let session = insert_web_session(f);
            f.store
                .writer
                .change_password(
                    f.user_id,
                    user_phc(f),
                    "$argon2id$new".into(),
                    session,
                    hash_session_secret("new-session"),
                    hash_session_secret("new-csrf"),
                )
                .await
                .unwrap();
        }
        PasswordEvent::Reset => {
            assert!(
                f.store
                    .writer
                    .reset_human_password(f.user_id, "$argon2id$new".into(), false)
                    .await
                    .unwrap()
            );
        }
        PasswordEvent::Disable => {
            // The fixture user is a plain user, so the last-root guard does not apply.
            assert!(
                f.store
                    .writer
                    .set_user_disabled(f.user_id, true)
                    .await
                    .unwrap()
            );
        }
    }
}

const PASSWORD_EVENTS: [PasswordEvent; 3] = [
    PasswordEvent::Change,
    PasswordEvent::Reset,
    PasswordEvent::Disable,
];

#[tokio::test]
async fn password_change_reset_and_disable_end_password_grants_only() {
    for event in PASSWORD_EVENTS {
        let f = fixture().await;
        let (_, by_password) = connect(&f, OAuthSignIn::Password).await;
        let (_, by_key) = connect(&f, OAuthSignIn::ApiKey(f.credential_id)).await;
        assert!(lookup(&f, by_password.access).await, "{event:?}");
        run_password_event(&f, event).await;
        assert!(!lookup(&f, by_password.access).await, "{event:?}");
        assert!(lookup(&f, by_key.access).await, "{event:?}");
    }
}

#[tokio::test]
async fn revoking_or_rotating_a_key_ends_its_grants_only() {
    for rotate in [false, true] {
        let f = fixture().await;
        let (password_grant, by_password) = connect(&f, OAuthSignIn::Password).await;
        let (key_grant, by_key) = connect(&f, OAuthSignIn::ApiKey(f.credential_id)).await;
        if rotate {
            let new_hash = hash_token(
                &generate_api_key().unwrap(),
                &TokenPepper::new("test-pepper-1234567890abcdef"),
            );
            assert!(
                f.store
                    .writer
                    .rotate_api_credential(f.credential_id, new_hash, None)
                    .await
                    .unwrap()
            );
        } else {
            assert!(
                f.store
                    .writer
                    .revoke_api_credential(f.credential_id)
                    .await
                    .unwrap()
            );
        }
        assert!(!lookup(&f, by_key.access).await, "rotate={rotate}");
        assert!(lookup(&f, by_password.access).await, "rotate={rotate}");
        // The grant row itself is revoked, not only hidden: a revoked key
        // already fails the lookup, so this is what shows the cascade ran.
        let revoked_at = |grant: uuid::Uuid| -> Option<i64> {
            raw(&f)
                .query_row(
                    "SELECT revoked_at FROM oauth_grants WHERE id = ?1",
                    [grant.as_bytes().as_slice()],
                    |r| r.get(0),
                )
                .unwrap()
        };
        assert!(revoked_at(key_grant).is_some(), "rotate={rotate}");
        assert!(revoked_at(password_grant).is_none(), "rotate={rotate}");
    }
}

#[tokio::test]
async fn a_key_grant_survives_disabling_its_user_like_the_key() {
    let f = fixture().await;
    let key_hash = key_hash(&f);
    let (_, by_password) = connect(&f, OAuthSignIn::Password).await;
    let (_, by_key) = connect(&f, OAuthSignIn::ApiKey(f.credential_id)).await;
    f.store
        .writer
        .set_user_disabled(f.user_id, true)
        .await
        .unwrap();
    assert!(lookup(&f, by_key.access).await);
    // Control: the `aim_` key itself still authenticates a disabled user.
    assert!(
        f.store
            .reader
            .find_active_user_by_token_hash(key_hash)
            .await
            .unwrap()
            .is_some()
    );
    f.store
        .writer
        .set_user_disabled(f.user_id, false)
        .await
        .unwrap();
    assert!(!lookup(&f, by_password.access).await);
    assert!(lookup(&f, by_key.access).await);
}

#[tokio::test]
async fn recovering_root_ends_roots_password_grants() {
    let f = fixture().await;
    let phc = ai_memory_store::password::hash_password("another-password-1".into())
        .await
        .unwrap();
    let root = f
        .store
        .writer
        .recover_root("rooty".into(), None, None, phc.clone())
        .await
        .unwrap();
    let code = |sign_in| NewAuthorizationCode {
        user_id: root,
        proof: SignInProof::PasswordHash(phc.clone()),
        ..new_code(&f, sign_in)
    };
    let hash = code_hash();
    f.store
        .writer
        .insert_oauth_code(hash, code(OAuthSignIn::Password))
        .await
        .unwrap();
    let (pair, t) = tokens();
    let outcome = f
        .store
        .writer
        .exchange_oauth_code(hash, binding(), VERIFIER.into(), pair)
        .await
        .unwrap();
    assert!(matches!(outcome, ExchangeOutcome::Issued { .. }));
    assert!(lookup(&f, t.access).await);
    f.store
        .writer
        .recover_root("rooty".into(), None, None, phc)
        .await
        .unwrap();
    assert!(!lookup(&f, t.access).await);
}

async fn insert_and_exchange(f: &Fixture, hash: [u8; TOKEN_HASH_LEN]) -> ExchangeOutcome {
    let (pair, _) = tokens();
    f.store
        .writer
        .exchange_oauth_code(hash, binding(), VERIFIER.into(), pair)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_code_issued_before_a_password_change_cannot_be_exchanged_after_it() {
    for event in PASSWORD_EVENTS {
        let f = fixture().await;
        let password_code = code_hash();
        let key_code = code_hash();
        for (hash, sign_in) in [
            (password_code, OAuthSignIn::Password),
            (key_code, OAuthSignIn::ApiKey(f.credential_id)),
        ] {
            f.store
                .writer
                .insert_oauth_code(hash, new_code(&f, sign_in))
                .await
                .unwrap();
        }
        run_password_event(&f, event).await;
        assert_eq!(
            insert_and_exchange(&f, password_code).await,
            ExchangeOutcome::Rejected,
            "{event:?}"
        );
        // Control: the key code follows its key, not the password.
        assert!(
            matches!(
                insert_and_exchange(&f, key_code).await,
                ExchangeOutcome::Issued { .. }
            ),
            "{event:?}"
        );
    }
}

#[tokio::test]
async fn a_code_issued_before_a_key_rotation_cannot_be_exchanged_after_it() {
    for rotate in [true, false] {
        let f = fixture().await;
        let password_code = code_hash();
        let key_code = code_hash();
        for (hash, sign_in) in [
            (password_code, OAuthSignIn::Password),
            (key_code, OAuthSignIn::ApiKey(f.credential_id)),
        ] {
            f.store
                .writer
                .insert_oauth_code(hash, new_code(&f, sign_in))
                .await
                .unwrap();
        }
        if rotate {
            let new_hash = hash_token(
                &generate_api_key().unwrap(),
                &TokenPepper::new("test-pepper-1234567890abcdef"),
            );
            f.store
                .writer
                .rotate_api_credential(f.credential_id, new_hash, None)
                .await
                .unwrap();
        } else {
            f.store
                .writer
                .revoke_api_credential(f.credential_id)
                .await
                .unwrap();
        }
        assert_eq!(
            insert_and_exchange(&f, key_code).await,
            ExchangeOutcome::Rejected,
            "rotate={rotate}"
        );
        assert!(
            matches!(
                insert_and_exchange(&f, password_code).await,
                ExchangeOutcome::Issued { .. }
            ),
            "rotate={rotate}"
        );
    }
}

#[tokio::test]
async fn refresh_is_rejected_when_the_sign_in_credential_is_no_longer_live() {
    let f = fixture().await;
    let (_, t) = connect(&f, OAuthSignIn::ApiKey(f.credential_id)).await;
    // Control: live key, refresh works (and gives a fresh refresh token).
    let (pair, second) = tokens();
    let outcome = f
        .store
        .writer
        .refresh_oauth_tokens(t.refresh, binding().client_id, RESOURCE.into(), pair)
        .await
        .unwrap();
    assert!(matches!(outcome, RefreshOutcome::Issued { .. }));
    raw(&f)
        .execute("UPDATE api_credentials SET expires_at = 5", [])
        .unwrap();
    let (pair, _) = tokens();
    let outcome = f
        .store
        .writer
        .refresh_oauth_tokens(second.refresh, binding().client_id, RESOURCE.into(), pair)
        .await
        .unwrap();
    assert_eq!(outcome, RefreshOutcome::Rejected);
    // Rejected, not revoked.
    let revoked: Option<i64> = raw(&f)
        .query_row("SELECT revoked_at FROM oauth_grants", [], |r| r.get(0))
        .unwrap();
    assert!(revoked.is_none());
}

#[tokio::test]
async fn an_expired_refresh_token_is_rejected() {
    let f = fixture().await;
    let (_, t) = connect(&f, OAuthSignIn::Password).await;
    raw(&f)
        .execute(
            "UPDATE oauth_tokens SET expires_at = 5 WHERE kind = 'refresh'",
            [],
        )
        .unwrap();
    let (pair, _) = tokens();
    let outcome = f
        .store
        .writer
        .refresh_oauth_tokens(t.refresh, binding().client_id, RESOURCE.into(), pair)
        .await
        .unwrap();
    assert_eq!(outcome, RefreshOutcome::Rejected);
}

#[tokio::test]
async fn an_access_token_presented_as_refresh_is_rejected() {
    let f = fixture().await;
    let (_, t) = connect(&f, OAuthSignIn::Password).await;
    let (pair, _) = tokens();
    let outcome = f
        .store
        .writer
        .refresh_oauth_tokens(t.access, binding().client_id, RESOURCE.into(), pair)
        .await
        .unwrap();
    assert_eq!(outcome, RefreshOutcome::Rejected);
}

#[tokio::test]
async fn an_unknown_code_is_rejected() {
    let f = fixture().await;
    assert_eq!(
        insert_and_exchange(&f, code_hash()).await,
        ExchangeOutcome::Rejected
    );
}

#[tokio::test]
async fn issued_tokens_carry_their_ttls() {
    let f = fixture().await;
    connect(&f, OAuthSignIn::Password).await;
    let conn = raw(&f);
    let ttl = |kind: &str| -> i64 {
        conn.query_row(
            "SELECT expires_at - created_at FROM oauth_tokens WHERE kind = ?1",
            [kind],
            |r| r.get(0),
        )
        .unwrap()
    };
    assert_eq!(ttl("access"), ACCESS_TOKEN_TTL_SECS * 1_000_000);
    assert_eq!(ttl("refresh"), REFRESH_TOKEN_TTL_MICROS);
}

#[tokio::test]
async fn code_issuance_rechecks_the_credential_in_its_transaction() {
    #[derive(Clone, Copy, Debug)]
    enum Case {
        StalePassword,
        DisabledUser,
        MustChange,
        StaleKey,
        RevokedKey,
        ExpiredKey,
        ForeignKey,
        Mismatch,
        FreshPassword,
        FreshKey,
        KeyExpiringLater,
    }
    for case in [
        Case::StalePassword,
        Case::DisabledUser,
        Case::MustChange,
        Case::StaleKey,
        Case::RevokedKey,
        Case::ExpiredKey,
        Case::ForeignKey,
        Case::Mismatch,
        Case::FreshPassword,
        Case::FreshKey,
        Case::KeyExpiringLater,
    ] {
        let f = fixture().await;
        let phc = user_phc(&f);
        let old_key = key_hash(&f);
        let mut code = new_code(&f, OAuthSignIn::Password);
        match case {
            Case::StalePassword => {
                code.proof = SignInProof::PasswordHash(phc);
                run_password_event(&f, PasswordEvent::Reset).await;
            }
            Case::DisabledUser => {
                run_password_event(&f, PasswordEvent::Disable).await;
            }
            Case::MustChange => {
                raw(&f)
                    .execute("UPDATE users SET must_change_password = 1", [])
                    .unwrap();
            }
            Case::StaleKey
            | Case::RevokedKey
            | Case::ExpiredKey
            | Case::ForeignKey
            | Case::FreshKey
            | Case::KeyExpiringLater => {
                code = new_code(&f, OAuthSignIn::ApiKey(f.credential_id));
                code.proof = SignInProof::ApiKeyHash(old_key);
                match case {
                    Case::StaleKey => {
                        let new_hash = hash_token(
                            &generate_api_key().unwrap(),
                            &TokenPepper::new("test-pepper-1234567890abcdef"),
                        );
                        f.store
                            .writer
                            .rotate_api_credential(f.credential_id, new_hash, None)
                            .await
                            .unwrap();
                    }
                    Case::RevokedKey => {
                        f.store
                            .writer
                            .revoke_api_credential(f.credential_id)
                            .await
                            .unwrap();
                    }
                    // The key expired after it was checked on the page.
                    Case::ExpiredKey => {
                        raw(&f)
                            .execute("UPDATE api_credentials SET expires_at = 5", [])
                            .unwrap();
                    }
                    // Control: an expiry still ahead does not refuse it.
                    Case::KeyExpiringLater => {
                        raw(&f)
                            .execute("UPDATE api_credentials SET expires_at = ?1", [i64::MAX / 2])
                            .unwrap();
                    }
                    Case::ForeignKey => {
                        let other = f
                            .store
                            .writer
                            .recover_root(
                                "rooty".into(),
                                None,
                                None,
                                ai_memory_store::password::hash_password(
                                    "another-password-1".into(),
                                )
                                .await
                                .unwrap(),
                            )
                            .await
                            .unwrap();
                        code.user_id = other;
                    }
                    _ => {}
                }
            }
            Case::Mismatch => {
                code.proof = SignInProof::ApiKeyHash(old_key);
            }
            Case::FreshPassword => {}
        }
        let result = f.store.writer.insert_oauth_code(code_hash(), code).await;
        let count: i64 = raw(&f)
            .query_row("SELECT COUNT(*) FROM oauth_codes", [], |r| r.get(0))
            .unwrap();
        if matches!(
            case,
            Case::FreshPassword | Case::FreshKey | Case::KeyExpiringLater
        ) {
            result.unwrap_or_else(|e| panic!("{case:?}: {e}"));
            assert_eq!(count, 1, "{case:?}");
        } else {
            assert!(
                matches!(result, Err(ai_memory_store::StoreError::InvalidState(_))),
                "{case:?}: {result:?}"
            );
            assert_eq!(count, 0, "{case:?}");
        }
    }
}

#[tokio::test]
async fn a_key_grant_whose_credential_belongs_to_another_user_is_not_live() {
    let f = fixture().await;
    let other = f
        .store
        .writer
        .recover_root(
            "rooty".into(),
            None,
            None,
            ai_memory_store::password::hash_password("another-password-1".into())
                .await
                .unwrap(),
        )
        .await
        .unwrap();
    let (grant_id, t) = connect(&f, OAuthSignIn::ApiKey(f.credential_id)).await;
    // Control: live while the grant and the key share their user.
    assert!(lookup(&f, t.access).await);
    // Issuance would now refuse this pairing, so build the state by hand.
    raw(&f)
        .execute(
            "UPDATE oauth_grants SET user_id = ?2 WHERE id = ?1",
            params![grant_id.as_bytes().as_slice(), other.as_bytes().as_slice()],
        )
        .unwrap();
    assert!(!lookup(&f, t.access).await);
    let (pair, _) = tokens();
    let outcome = f
        .store
        .writer
        .refresh_oauth_tokens(t.refresh, binding().client_id, RESOURCE.into(), pair)
        .await
        .unwrap();
    assert_eq!(outcome, RefreshOutcome::Rejected);
}

#[tokio::test]
async fn refresh_is_rejected_for_a_password_grant_of_a_disabled_user() {
    let f = fixture().await;
    let (_, t) = connect(&f, OAuthSignIn::Password).await;
    // Disable directly: the cascade would revoke the grant and hide the check.
    raw(&f)
        .execute("UPDATE users SET disabled_at = 5", [])
        .unwrap();
    let (pair, _) = tokens();
    let outcome = f
        .store
        .writer
        .refresh_oauth_tokens(t.refresh, binding().client_id, RESOURCE.into(), pair)
        .await
        .unwrap();
    assert_eq!(outcome, RefreshOutcome::Rejected);
}

/// `bootstrap_root` on an existing user replaces their password, so their
/// password connections end with it, like any other password change. Key
/// connections and other users' connections are untouched.
#[tokio::test]
async fn bootstrapping_root_over_an_existing_user_ends_their_password_grants() {
    let f = fixture().await;
    let (_, by_password) = connect(&f, OAuthSignIn::Password).await;
    let (_, by_key) = connect(&f, OAuthSignIn::ApiKey(f.credential_id)).await;
    // Control: another user's password connection.
    let phc = ai_memory_store::password::hash_password("another-password-1".into())
        .await
        .unwrap();
    let bob = f
        .store
        .writer
        .create_human_user(
            NewUser {
                username: "bob".into(),
                name: None,
                email: None,
            },
            UserRole::User,
            Some(phc.clone()),
            false,
        )
        .await
        .unwrap();
    let hash = code_hash();
    f.store
        .writer
        .insert_oauth_code(
            hash,
            NewAuthorizationCode {
                user_id: bob,
                proof: SignInProof::PasswordHash(phc),
                ..new_code(&f, OAuthSignIn::Password)
            },
        )
        .await
        .unwrap();
    let (pair, bobs) = tokens();
    let outcome = f
        .store
        .writer
        .exchange_oauth_code(hash, binding(), VERIFIER.into(), pair)
        .await
        .unwrap();
    assert!(matches!(outcome, ExchangeOutcome::Issued { .. }));
    assert!(lookup(&f, by_password.access).await);

    let new_phc = ai_memory_store::password::hash_password("bootstrap-password-1".into())
        .await
        .unwrap();
    f.store
        .writer
        .bootstrap_root("alice".into(), None, None, new_phc)
        .await
        .unwrap();
    assert!(!lookup(&f, by_password.access).await, "access survived");
    let (pair, _) = tokens();
    let outcome = f
        .store
        .writer
        .refresh_oauth_tokens(
            by_password.refresh,
            binding().client_id,
            RESOURCE.into(),
            pair,
        )
        .await
        .unwrap();
    assert_eq!(outcome, RefreshOutcome::Rejected, "refresh survived");
    assert!(
        lookup(&f, by_key.access).await,
        "the key grant follows its key"
    );
    assert!(lookup(&f, bobs.access).await, "another user's grant ended");
}

/// Only a connected client (an unrevoked grant with an unexpired, unused
/// refresh token) may refetch its document outside the anonymous budget.
#[tokio::test]
async fn a_live_grant_is_one_unrevoked_with_a_usable_refresh_token() {
    let f = fixture().await;
    let client = binding().client_id;
    let live = |id: String| f.store.reader.oauth_client_has_live_grant(id);
    assert!(!live(client.clone()).await.unwrap(), "no grant yet");
    let (grant, _) = connect(&f, OAuthSignIn::Password).await;
    assert!(live(client.clone()).await.unwrap());
    assert!(
        !live("https://other.example/meta.json".into())
            .await
            .unwrap(),
        "another client"
    );
    let conn = raw(&f);
    conn.execute(
        "UPDATE oauth_tokens SET expires_at = 2 WHERE grant_id = ?1 AND kind = 'refresh'",
        params![grant.as_bytes().as_slice()],
    )
    .unwrap();
    assert!(
        !live(client.clone()).await.unwrap(),
        "refresh token expired"
    );
    conn.execute(
        "UPDATE oauth_tokens SET expires_at = ?2 WHERE grant_id = ?1",
        params![grant.as_bytes().as_slice(), i64::MAX],
    )
    .unwrap();
    assert!(live(client.clone()).await.unwrap());
    conn.execute(
        "UPDATE oauth_grants SET revoked_at = 1 WHERE id = ?1",
        params![grant.as_bytes().as_slice()],
    )
    .unwrap();
    assert!(!live(client).await.unwrap(), "revoked");
}
