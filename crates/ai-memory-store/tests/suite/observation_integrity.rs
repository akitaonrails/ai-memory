//! Observation commits and their search indexes.
use ai_memory_core::{
    AgentKind, NewObservation, NewSession, ObservationKind, OwnerFilter, Sanitized, Sanitizer,
};
use ai_memory_store::{
    HookIngestOptions, HookSessionAdmission, IngestObservationOutcome, Store, StoreError,
};

use super::{scope, session};

fn observation(
    session: &NewSession,
    n: usize,
    text: &str,
    sanitizer: &Sanitizer,
) -> Sanitized<NewObservation> {
    Sanitized::new(
        NewObservation {
            occurred_at: Some(1_700_000_000_000_000 + (n % 3) as i64),
            session_id: session.id,
            workspace_id: session.workspace_id,
            project_id: session.project_id,
            kind: if n.is_multiple_of(2) {
                ObservationKind::UserPrompt
            } else {
                ObservationKind::PostToolUse
            },
            extension: None,
            source_event: None,
            title: format!("entry {n}"),
            body: format!("{text} {n}"),
            importance: 5,
            file_path: None,
            trust_class: None,
        },
        sanitizer,
    )
}

async fn fixture(store: &Store) -> NewSession {
    let (workspace_id, project_id) = scope(store, "test", "observations").await;
    NewSession {
        workspace_id,
        project_id,
        id: session(store, workspace_id, project_id).await,
        agent_kind: AgentKind::ClaudeCode,
        occurred_at: None,
        cwd: Some("/repo".into()),
        actor_user: None,
        origin: None,
        lineage: None,
    }
}

/// Occupy the next `observations` rowid in the auxiliary CJK index so a direct
/// observation insert succeeds on its base `INSERT` and fails only when
/// `index_observation_cjk` runs.
fn reserve_next_cjk_rowid(db: &rusqlite::Connection) -> i64 {
    let next: i64 = db
        .query_row(
            "SELECT COALESCE(MAX(rowid), 0) + 1 FROM observations",
            [],
            |row| row.get(0),
        )
        .unwrap();
    db.execute(
        "INSERT INTO observations_cjk_fts(rowid, title, body) VALUES (?1, 'reserved', '')",
        rusqlite::params![next],
    )
    .unwrap();
    next
}

fn cjk_rows(db: &rusqlite::Connection) -> i64 {
    db.query_row("SELECT COUNT(*) FROM observations_cjk_fts", [], |row| {
        row.get(0)
    })
    .unwrap()
}

#[tokio::test]
async fn hook_admission_rolls_back_index_failure_and_retries_once() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let s = fixture(&store).await;
    let obs = observation(&s, 0, "orchardtoken 大東京駅", &Sanitizer::builtin());
    let db = rusqlite::Connection::open(store.db_path()).unwrap();
    for key in [None, Some("probe")] {
        let admit = || {
            store.writer.admit_hook_session_event_with_options(
                s.clone(),
                obs.clone(),
                OwnerFilter::Unattributed,
                key.map(String::from),
                None,
                None,
                HookIngestOptions::default(),
            )
        };
        let before = store.reader.derived_index_status().await.unwrap();
        let before_cjk = cjk_rows(&db);
        let reserved = reserve_next_cjk_rowid(&db);
        let err = admit().await.unwrap_err();
        assert!(
            matches!(
                err,
                StoreError::Sqlite(ref e)
                    if e.sqlite_error_code() == Some(rusqlite::ErrorCode::ConstraintViolation)
            ),
            "{err:?}"
        );
        let failed = store.reader.derived_index_status().await.unwrap();
        assert_eq!(failed.observations_rows, before.observations_rows);
        assert_eq!(failed.observations_fts_rows, before.observations_fts_rows);
        assert_eq!(cjk_rows(&db), before_cjk + 1);
        assert_eq!(
            db.execute(
                "DELETE FROM observations_cjk_fts WHERE rowid = ?1",
                rusqlite::params![reserved]
            )
            .unwrap(),
            1
        );
        assert_eq!(cjk_rows(&db), before_cjk);
        assert!(matches!(
            admit().await.unwrap(),
            HookSessionAdmission::Observation {
                ingest: IngestObservationOutcome::Inserted(_),
                ..
            }
        ));
        if key.is_some() {
            assert!(matches!(
                admit().await.unwrap(),
                HookSessionAdmission::Observation {
                    ingest: IngestObservationOutcome::ResumePending,
                    ..
                }
            ));
        }
        let retried = store.reader.derived_index_status().await.unwrap();
        assert_eq!(retried.observations_rows, before.observations_rows + 1);
        assert_eq!(retried.observations_fts_rows, retried.observations_rows);
        assert_eq!(cjk_rows(&db), before_cjk + 1);
    }
}

#[tokio::test]
async fn keyed_ingest_rolls_back_index_failure_and_retries_once() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let s = fixture(&store).await;
    let obs = observation(&s, 0, "orchardtoken 大東京駅", &Sanitizer::builtin());
    let db = rusqlite::Connection::open(store.db_path()).unwrap();
    let key = "probe-key";
    let ingest_key_rows = || {
        db.query_row(
            "SELECT COUNT(*) FROM ingest_keys WHERE project_id = ?1 AND key = ?2",
            rusqlite::params![s.project_id.as_bytes(), key],
            |row| row.get::<_, i64>(0),
        )
        .unwrap()
    };
    let before = store.reader.derived_index_status().await.unwrap();
    let before_cjk = cjk_rows(&db);
    assert_eq!(ingest_key_rows(), 0);
    let reserved = reserve_next_cjk_rowid(&db);
    let err = store
        .writer
        .insert_observation_ingest(obs.clone(), key.into())
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            StoreError::Sqlite(ref e)
                if e.sqlite_error_code() == Some(rusqlite::ErrorCode::ConstraintViolation)
        ),
        "{err:?}"
    );
    let failed = store.reader.derived_index_status().await.unwrap();
    assert_eq!(failed.observations_rows, before.observations_rows);
    assert_eq!(failed.observations_fts_rows, before.observations_fts_rows);
    assert_eq!(cjk_rows(&db), before_cjk + 1);
    assert_eq!(
        ingest_key_rows(),
        0,
        "failed keyed ingest must not leave a pending ingest key"
    );
    assert_eq!(
        db.execute(
            "DELETE FROM observations_cjk_fts WHERE rowid = ?1",
            rusqlite::params![reserved]
        )
        .unwrap(),
        1
    );
    assert_eq!(cjk_rows(&db), before_cjk);
    assert!(matches!(
        store
            .writer
            .insert_observation_ingest(obs.clone(), key.into())
            .await
            .unwrap(),
        IngestObservationOutcome::Inserted(_)
    ));
    let retried = store.reader.derived_index_status().await.unwrap();
    assert_eq!(retried.observations_rows, before.observations_rows + 1);
    assert_eq!(retried.observations_fts_rows, retried.observations_rows);
    assert_eq!(cjk_rows(&db), before_cjk + 1);
    assert_eq!(ingest_key_rows(), 1);
    assert_eq!(
        store
            .writer
            .insert_observation_ingest(obs, key.into())
            .await
            .unwrap(),
        IngestObservationOutcome::ResumePending
    );
    let replayed = store.reader.derived_index_status().await.unwrap();
    assert_eq!(replayed.observations_rows, retried.observations_rows);
    assert_eq!(
        replayed.observations_fts_rows,
        retried.observations_fts_rows
    );
    assert_eq!(cjk_rows(&db), before_cjk + 1);
    assert_eq!(ingest_key_rows(), 1);
}
