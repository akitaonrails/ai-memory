//! Observation commits, their search indexes and the ordering of tied events.
use ai_memory_core::{
    AgentKind, NewObservation, NewSession, ObservationKind, OwnerFilter, Sanitized, Sanitizer,
};
use ai_memory_store::{
    HookIngestOptions, HookSessionAdmission, IngestObservationOutcome, ObservationOrder,
    ObservationPage, Store, StoreError,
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

#[tokio::test]
async fn tied_observations_paginate_once_across_both_indexes() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let s = fixture(&store).await;
    let sanitizer = Sanitizer::builtin();
    let texts = [
        "ação 東京",
        "大東京駅",
        "한국어",
        "إِدَارَة",
        "上海市",
        "plain 🍉",
        "東京都",
    ];
    let mut rows = Vec::new();
    for n in 0..35 {
        let obs = observation(&s, n, texts[n % texts.len()], &sanitizer);
        let id = store.writer.insert_observation(obs.clone()).await.unwrap();
        rows.push((id, obs.into_inner()));
    }
    rows.sort_by_key(|(id, obs)| (obs.occurred_at, *id.as_bytes()));
    for (term, needle) in [
        (None, ""),
        (Some("東京"), "東京"),
        (Some("ادارة"), "إِدَارَة"),
        (Some("한국"), "한국"),
        (Some("ação"), "ação"),
        (Some("absentword"), "absentword"),
    ] {
        for kind in [None, Some(ObservationKind::UserPrompt)] {
            let base: Vec<_> = rows
                .iter()
                .filter(|(_, o)| kind.is_none_or(|k| o.kind == k) && o.body.contains(needle))
                .map(|(id, _)| *id)
                .collect();
            for order in [ObservationOrder::Asc, ObservationOrder::Desc] {
                let mut expected = base.clone();
                if order == ObservationOrder::Desc {
                    expected.reverse();
                }
                for limit in [0, 1, 4, 8] {
                    for offset in (0..=expected.len() + 1).step_by(if limit == 0 {
                        expected.len() + 1
                    } else {
                        limit
                    }) {
                        let page = store
                            .reader
                            .session_observations_scoped(
                                s.workspace_id,
                                s.project_id,
                                s.id,
                                ObservationPage {
                                    limit,
                                    offset,
                                    order,
                                    kinds: kind.map(|k| vec![k]),
                                    query: term.map(String::from),
                                },
                            )
                            .await
                            .unwrap();
                        let context =
                            format!("{term:?} {kind:?} {order:?} limit={limit} offset={offset}");
                        assert_eq!(page.total, expected.len() as u64, "{context}");
                        assert_eq!(page.elided_other_scope, 0);
                        assert_eq!(
                            page.records.iter().map(|row| row.id).collect::<Vec<_>>(),
                            expected
                                .iter()
                                .skip(offset)
                                .take(limit)
                                .copied()
                                .collect::<Vec<_>>(),
                            "{context}"
                        );
                    }
                }
            }
        }
    }
}
