//! [`WriterHandle::relabel_embedding_model`]: vectors stored under a retired
//! model name move to its successor's label without being touched, on a store
//! already partly re-embedded under the new name, and nothing outside the
//! exact `(provider, retired model, dim)` triple changes.

use ai_memory_core::{NewPage, PageId, PagePath, ProjectId, Tier, WorkspaceId};
use ai_memory_store::{EmbeddingWrite, Store};
use rusqlite::{Connection, params};

const RETIRED: &str = "models/gemini-embedding-2-preview";
const SUCCESSOR: &str = "models/gemini-embedding-2";

fn build_page(ws: WorkspaceId, proj: ProjectId, path: &str) -> NewPage {
    NewPage {
        workspace_id: ws,
        project_id: proj,
        path: PagePath::new(path).expect("valid path"),
        title: path.to_owned(),
        body: format!("body of {path}"),
        tier: Tier::Semantic,
        frontmatter_json: serde_json::json!({}),
        pinned: false,
        links: Vec::new(),
        author_id: None,
        expires_at: None,
        entities: Vec::new(),
        evidence: Vec::new(),
        trust_class: None,
    }
}

fn vector_row(page_id: PageId, fill: u8, provider: &str, model: &str, dim: u32) -> EmbeddingWrite {
    EmbeddingWrite {
        page_id,
        vector_bytes: vec![fill; 16],
        provider: provider.to_owned(),
        model: model.to_owned(),
        dim,
    }
}

/// `(provider, model, dim, vector, created_at)` of one stored vector row.
type StoredVector = (String, String, i64, Vec<u8>, i64);

fn stored_vector(conn: &Connection, table: &str, page_id: PageId) -> StoredVector {
    conn.query_row(
        &format!("SELECT provider, model, dim, vector, created_at FROM {table} WHERE page_id = ?1"),
        params![page_id.as_bytes()],
        |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ))
        },
    )
    .expect("stored vector row")
}

async fn page(store: &Store, ws: WorkspaceId, proj: ProjectId, path: &str) -> PageId {
    store
        .writer
        .upsert_page(build_page(ws, proj, path))
        .await
        .expect("upsert page")
}

#[tokio::test]
async fn relabel_adopts_retired_vectors_in_a_half_migrated_store_and_nothing_else() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let store = Store::open(tmp.path()).expect("store");
    let ws = store
        .writer
        .get_or_create_workspace("default")
        .await
        .expect("ws");
    let first = store
        .writer
        .get_or_create_project(ws, "first", None)
        .await
        .expect("first project");
    let second = store
        .writer
        .get_or_create_project(ws, "second", None)
        .await
        .expect("second project");

    // Written under the retired name: body and abstract, in two projects.
    let retired_first = page(&store, ws, first, "retired-first.md").await;
    let retired_second = page(&store, ws, second, "retired-second.md").await;
    // Already re-embedded under the successor by an older build.
    let migrated = page(&store, ws, first, "migrated.md").await;
    // Same retired name but another size, another provider, another model.
    let other_dim = page(&store, ws, second, "other-dim.md").await;
    let other_provider = page(&store, ws, second, "other-provider.md").await;
    let other_model = page(&store, ws, second, "other-model.md").await;
    store
        .writer
        .store_embeddings(vec![
            vector_row(retired_first, 1, "google", RETIRED, 768),
            vector_row(retired_second, 2, "google", RETIRED, 768),
            vector_row(migrated, 3, "google", SUCCESSOR, 768),
            vector_row(other_dim, 4, "google", RETIRED, 1536),
            vector_row(other_provider, 5, "openai-compat", RETIRED, 768),
            vector_row(other_model, 6, "google", "models/gemini-embedding-001", 768),
        ])
        .await
        .expect("store body vectors");
    store
        .writer
        .store_abstract_embeddings(vec![
            vector_row(retired_first, 7, "google", RETIRED, 768),
            vector_row(migrated, 8, "google", SUCCESSOR, 768),
            vector_row(other_dim, 9, "google", RETIRED, 1536),
        ])
        .await
        .expect("store abstract vectors");

    let conn = Connection::open(store.db_path()).expect("open db");
    let before = |table: &str, page_id: PageId| stored_vector(&conn, table, page_id);
    let body_before = [
        retired_first,
        retired_second,
        migrated,
        other_dim,
        other_provider,
        other_model,
    ]
    .map(|id| before("page_embeddings", id));
    let abstract_before =
        [retired_first, migrated, other_dim].map(|id| before("page_abstract_embeddings", id));

    let relabeled = store
        .writer
        .relabel_embedding_model("google".into(), vec![RETIRED.into()], SUCCESSOR.into(), 768)
        .await
        .expect("relabel");
    assert_eq!(
        relabeled, 3,
        "two retired body rows and one retired abstract row"
    );

    // The retired rows carry the successor label with the same vector and
    // timestamp; every other row is byte-identical.
    let body_after = [
        retired_first,
        retired_second,
        migrated,
        other_dim,
        other_provider,
        other_model,
    ]
    .map(|id| stored_vector(&conn, "page_embeddings", id));
    for (index, (before, after)) in body_before.iter().zip(body_after.iter()).enumerate() {
        let expected_model = if index < 2 {
            SUCCESSOR
        } else {
            before.1.as_str()
        };
        assert_eq!(after.1, expected_model, "body row {index}");
        assert_eq!(
            (&after.0, after.2, &after.3, after.4),
            (&before.0, before.2, &before.3, before.4),
            "body row {index} keeps provider, dim, vector and created_at"
        );
    }
    let abstract_after = [retired_first, migrated, other_dim]
        .map(|id| stored_vector(&conn, "page_abstract_embeddings", id));
    assert_eq!(abstract_after[0].1, SUCCESSOR);
    assert_eq!(abstract_after[0].3, abstract_before[0].3);
    assert_eq!(abstract_after[0].4, abstract_before[0].4);
    assert_eq!(abstract_after[1], abstract_before[1]);
    assert_eq!(abstract_after[2], abstract_before[2]);

    // Hybrid search and the backfill now count every retired-space page as
    // current, so nothing is re-embedded; the mismatched rows stay stale.
    for (project, expected) in [
        (first, vec![retired_first, migrated]),
        (second, vec![retired_second]),
    ] {
        let mut embedded = store
            .reader
            .embedded_page_ids(ws, project, "google".into(), SUCCESSOR.into(), 768)
            .await
            .expect("embedded ids");
        let mut expected = expected;
        embedded.sort_by_key(|id| *id.as_bytes());
        expected.sort_by_key(|id| *id.as_bytes());
        assert_eq!(embedded, expected);
    }
    let mut mismatch = store
        .reader
        .embedding_meta_for_mismatch("google".into(), SUCCESSOR.into(), 768)
        .await
        .expect("mismatch");
    mismatch.sort();
    assert_eq!(
        mismatch,
        vec![
            (
                "google".into(),
                "models/gemini-embedding-001".into(),
                768,
                1
            ),
            ("google".into(), RETIRED.into(), 1536, 1),
            ("openai-compat".into(), RETIRED.into(), 768, 1),
        ]
    );

    let again = store
        .writer
        .relabel_embedding_model("google".into(), vec![RETIRED.into()], SUCCESSOR.into(), 768)
        .await
        .expect("relabel again");
    assert_eq!(again, 0, "a converged store has nothing left to relabel");
}
