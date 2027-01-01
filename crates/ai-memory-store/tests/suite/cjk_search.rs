//! Issue #1433: unicode61 treats an unspaced CJK run as one token. The
//! auxiliary index must recover substring queries without changing Latin-only
//! retrieval, scope filters, supersession, or upgraded-store behavior.

use ai_memory_core::{NewPage, PagePath, Tier};
use ai_memory_store::Store;

use super::retrieval_observation_stream::{observe, scope, search, session, session_page};

fn page(
    ws: ai_memory_core::WorkspaceId,
    project: ai_memory_core::ProjectId,
    path: &str,
    title: &str,
    body: &str,
) -> NewPage {
    NewPage {
        workspace_id: ws,
        project_id: project,
        path: PagePath::new(path).unwrap(),
        title: title.into(),
        body: body.into(),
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

#[tokio::test]
async fn page_search_finds_unspaced_cjk_substrings_and_keeps_latin_hits() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, project) = scope(&store, "default", "app").await;

    store
        .writer
        .upsert_page(page(
            ws,
            project,
            "payments.md",
            "支付说明",
            "启用微信支付服务后检查回调。",
        ))
        .await
        .unwrap();
    store
        .writer
        .upsert_page(page(
            ws,
            project,
            "japanese.md",
            "運用手順",
            "本番環境で自動更新機能を確認する。",
        ))
        .await
        .unwrap();
    store
        .writer
        .upsert_page(page(
            ws,
            project,
            "deploy.md",
            "Deploy guide",
            "deploy the service after tests pass",
        ))
        .await
        .unwrap();

    let chinese = store
        .reader
        .search_pages_for_project(ws, project, "微信支付".into(), 10, None)
        .await
        .unwrap();
    assert_eq!(chinese.len(), 1);
    assert_eq!(chinese[0].path.as_str(), "payments.md");

    let japanese = store
        .reader
        .search_pages_for_project(ws, project, "自動更新".into(), 10, None)
        .await
        .unwrap();
    assert_eq!(japanese.len(), 1);
    assert_eq!(japanese[0].path.as_str(), "japanese.md");

    let global = store
        .reader
        .search_pages_with_meta(
            "微信支付".into(),
            10,
            None,
            None,
            ai_memory_store::PageFilter::default(),
        )
        .await
        .unwrap();
    assert_eq!(global.len(), 1);
    assert_eq!(global[0].path.as_str(), "payments.md");

    let mixed = store
        .reader
        .search_pages_for_project(ws, project, "deploy 支付".into(), 10, None)
        .await
        .unwrap();
    let paths: Vec<_> = mixed.iter().map(|hit| hit.path.as_str()).collect();
    assert!(
        paths.contains(&"deploy.md"),
        "Latin stream disappeared: {paths:?}"
    );
    assert!(
        paths.contains(&"payments.md"),
        "CJK stream disappeared: {paths:?}"
    );

    let latin = store
        .reader
        .search_pages_for_project(ws, project, "deploy service".into(), 10, None)
        .await
        .unwrap();
    assert_eq!(latin[0].path.as_str(), "deploy.md");
}

#[tokio::test]
async fn observation_search_and_session_votes_find_cjk_substrings() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, project) = scope(&store, "default", "app").await;
    let session_id = session(&store, ws, project).await;
    observe(
        &store,
        ws,
        project,
        session_id,
        "启用微信支付服务后检查回调",
    )
    .await;
    session_page(
        &store,
        ws,
        project,
        session_id,
        "English-only session summary",
    )
    .await;

    let observations = store
        .reader
        .search_observations_for_project(ws, project, "微信支付".into(), 10)
        .await
        .unwrap();
    assert_eq!(observations.len(), 1);
    assert_eq!(observations[0].session_id, session_id);

    let timeline = store
        .reader
        .session_observations_scoped(
            ws,
            project,
            session_id,
            ai_memory_store::ObservationPage {
                limit: 10,
                offset: 0,
                order: ai_memory_store::ObservationOrder::Asc,
                kinds: None,
                query: Some("微信支付".into()),
            },
        )
        .await
        .unwrap();
    assert_eq!(timeline.total, 1);

    let pages = search(&store, ws, project, "微信支付").await;
    assert!(
        pages
            .iter()
            .any(|(hit, _)| hit.path.as_str() == format!("sessions/{session_id}.md")),
        "the CJK observation stream did not vote for its session page: {pages:?}"
    );
}

#[tokio::test]
async fn superseded_cjk_text_is_hidden_and_startup_repairs_missing_index_rows() {
    let tmp = tempfile::tempdir().unwrap();
    let mut store = Store::open(tmp.path()).unwrap();
    let (ws, project) = scope(&store, "default", "app").await;
    store
        .writer
        .upsert_page(page(ws, project, "state.md", "状态", "旧版支付服务"))
        .await
        .unwrap();
    store
        .writer
        .upsert_page(page(ws, project, "state.md", "State", "new English state"))
        .await
        .unwrap();
    assert!(
        store
            .reader
            .search_pages_for_project(ws, project, "旧版支付".into(), 10, None)
            .await
            .unwrap()
            .is_empty()
    );

    store
        .writer
        .upsert_page(page(ws, project, "repair.md", "恢复", "需要恢复索引"))
        .await
        .unwrap();
    store.close().await;
    drop(store);

    let db = rusqlite::Connection::open(tmp.path().join("db/memory.sqlite")).unwrap();
    db.execute("DELETE FROM pages_cjk_fts", []).unwrap();
    drop(db);

    store = Store::open(tmp.path()).unwrap();
    let repaired = store
        .reader
        .search_pages_for_project(ws, project, "恢复索引".into(), 10, None)
        .await
        .unwrap();
    assert_eq!(repaired.len(), 1);
    assert_eq!(repaired[0].path.as_str(), "repair.md");

    store.writer.compact().await.unwrap();
    let after_rebuild = store
        .reader
        .search_pages_for_project(ws, project, "恢复索引".into(), 10, None)
        .await
        .unwrap();
    assert_eq!(after_rebuild.len(), 1);
    assert_eq!(after_rebuild[0].path.as_str(), "repair.md");
}

/// #2344: once the startup backfill has persisted its watermark (#2337), an
/// offline maintenance edit that fires a V87 `_au` trigger removes a derived
/// CJK row at or below that watermark. The trigger lowers the matching CJK
/// backfill watermark to the edited rowid, so the next open rebuilds the row
/// and CJK substring search finds the new content again. Without the watermark
/// lowering the reopen resumes past the hole and the search returns nothing —
/// the regression that shipped unrepaired with #2337. This exercises the real
/// maintenance mechanism (a direct source `UPDATE`), not a bare derived-row
/// delete, so the trigger that owns the repair signal is the one under test.
#[tokio::test]
async fn startup_repairs_cjk_rows_edited_offline_past_the_watermark() {
    let tmp = tempfile::tempdir().unwrap();
    let mut store = Store::open(tmp.path()).unwrap();
    let (ws, project) = scope(&store, "default", "app").await;
    store
        .writer
        .upsert_page(page(ws, project, "state.md", "状态", "旧版支付服务"))
        .await
        .unwrap();
    let session_id = session(&store, ws, project).await;
    observe(&store, ws, project, session_id, "旧版微信支付回调").await;
    store.close().await;
    drop(store);

    // A warm open/close persists the backfill watermark at the current max
    // rowid of each source table — the precondition #2337 introduced.
    let warmed = Store::open(tmp.path()).unwrap();
    warmed.close().await;
    drop(warmed);

    // Offline maintenance edits of a page and an observation. Each UPDATE fires
    // the V87 `_au` trigger, which deletes the stale derived CJK row and (with
    // the V105 fix) lowers that index's watermark to the edited rowid.
    {
        let db = rusqlite::Connection::open(tmp.path().join("db/memory.sqlite")).unwrap();
        let page_rowid: i64 = db
            .query_row(
                "SELECT rowid FROM pages WHERE path = 'state.md' ORDER BY rowid DESC LIMIT 1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        db.execute(
            "UPDATE pages SET body = '新版支付服务上线' WHERE rowid = ?1",
            rusqlite::params![page_rowid],
        )
        .unwrap();
        let obs_rowid: i64 = db
            .query_row(
                "SELECT rowid FROM observations WHERE body = '旧版微信支付回调' LIMIT 1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        db.execute(
            "UPDATE observations SET body = '新版微信支付回调' WHERE rowid = ?1",
            rusqlite::params![obs_rowid],
        )
        .unwrap();
        // The triggers removed the derived rows: the holes the reopen must fill.
        for (table, rowid) in [
            ("pages_cjk_fts", page_rowid),
            ("observations_cjk_fts", obs_rowid),
        ] {
            let present: bool = db
                .query_row(
                    &format!("SELECT EXISTS(SELECT 1 FROM {table} WHERE rowid = ?1)"),
                    rusqlite::params![rowid],
                    |row| row.get(0),
                )
                .unwrap();
            assert!(
                !present,
                "the _au trigger must delete the stale {table} row"
            );
        }
    }

    store = Store::open(tmp.path()).unwrap();
    let repaired_page = store
        .reader
        .search_pages_for_project(ws, project, "新版支付".into(), 10, None)
        .await
        .unwrap();
    assert_eq!(
        repaired_page.len(),
        1,
        "a page edited offline was not repaired"
    );
    assert_eq!(repaired_page[0].path.as_str(), "state.md");

    let repaired_obs = store
        .reader
        .search_observations_for_project(ws, project, "新版微信".into(), 10)
        .await
        .unwrap();
    assert_eq!(
        repaired_obs.len(),
        1,
        "an observation edited offline was not repaired"
    );
    assert_eq!(repaired_obs[0].session_id, session_id);
}

#[tokio::test]
async fn cjk_stream_does_not_fuse_back_a_not_excluded_term() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, project) = scope(&store, "default", "app").await;

    store
        .writer
        .upsert_page(page(ws, project, "tokyo.md", "東京", "office notes"))
        .await
        .unwrap();
    // 大阪 only ever appears inside an unspaced run, so unicode61 gives the
    // primary stream no token to match: this page is reachable through the
    // auxiliary CJK stream alone.
    store
        .writer
        .upsert_page(page(
            ws,
            project,
            "osaka.md",
            "Kansai",
            "関西の大阪支社について",
        ))
        .await
        .unwrap();

    // Control: the excluded page IS indexed and IS findable on its own, so an
    // absence below means the operator was honoured, not that nothing matched.
    let osaka = store
        .reader
        .search_pages_for_project(ws, project, "大阪".into(), 10, None)
        .await
        .unwrap();
    let paths: Vec<_> = osaka.iter().map(|hit| hit.path.as_str()).collect();
    assert!(
        paths.contains(&"osaka.md"),
        "control search failed: {paths:?}"
    );

    let excluded = store
        .reader
        .search_pages_for_project(ws, project, "東京 NOT 大阪".into(), 10, None)
        .await
        .unwrap();
    let paths: Vec<_> = excluded.iter().map(|hit| hit.path.as_str()).collect();
    assert!(
        paths.contains(&"tokyo.md"),
        "the requested term lost its page: {paths:?}"
    );
    assert!(
        !paths.contains(&"osaka.md"),
        "the CJK stream fused back the NOT-excluded term: {paths:?}"
    );
}

#[tokio::test]
async fn near_groups_require_both_terms_within_the_requested_distance() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, project) = scope(&store, "default", "app").await;
    for (path, title, body) in [
        ("near.md", "Travel", "東京 大阪"),
        ("far.md", "Travel", "東京 京都 大阪"),
        ("one.md", "my-payment-gateway", "東京"),
    ] {
        store
            .writer
            .upsert_page(page(ws, project, path, title, body))
            .await
            .unwrap();
    }

    for (query, expected) in [
        ("NEAR(東京 大阪, 0)", vec!["near.md"]),
        ("NEAR(東京 大阪)", vec!["far.md", "near.md"]),
        ("title:NEAR(payment gateway, 0)", vec!["one.md"]),
        ("title : NEAR(payment gateway, 0)", vec!["one.md"]),
        ("body :NEAR(東京 大阪, 0)", vec!["near.md"]),
        ("title : NEAR (東京 大阪, 0)", vec![]),
        (
            "title:gateway OR NEAR(東京 大阪, 0)",
            vec!["near.md", "one.md"],
        ),
    ] {
        let hits = store
            .reader
            .search_pages_for_project(ws, project, query.into(), 10, None)
            .await
            .unwrap();
        let mut paths: Vec<_> = hits.iter().map(|hit| hit.path.as_str()).collect();
        paths.sort_unstable();
        assert_eq!(paths, expected, "{query}");
    }
}

#[tokio::test]
async fn cjk_stream_honours_column_filters() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, project) = scope(&store, "default", "app").await;

    store
        .writer
        .upsert_page(page(
            ws,
            project,
            "titled.md",
            "支付服务概要",
            "English body",
        ))
        .await
        .unwrap();
    store
        .writer
        .upsert_page(page(
            ws,
            project,
            "bodied.md",
            "Callback notes",
            "启用微信支付服务后检查回调。",
        ))
        .await
        .unwrap();

    store
        .writer
        .upsert_page(page(
            ws,
            project,
            "支付服务.md",
            "Path notes",
            "English body",
        ))
        .await
        .unwrap();

    // Control: every column carries 支付服务 and all three pages are
    // reachable through the CJK stream. Excluding a body/path-only match
    // below therefore proves the column filter held.
    let unqualified = store
        .reader
        .search_pages_for_project(ws, project, "支付服务".into(), 10, None)
        .await
        .unwrap();
    let paths: Vec<_> = unqualified.iter().map(|hit| hit.path.as_str()).collect();
    assert!(
        paths.contains(&"titled.md"),
        "control search failed: {paths:?}"
    );
    assert!(
        paths.contains(&"bodied.md"),
        "control search failed: {paths:?}"
    );

    assert!(
        paths.contains(&"支付服务.md"),
        "path control failed: {paths:?}"
    );

    for (query, expected) in [
        ("title:支付服务", vec!["titled.md"]),
        ("(title:支付服务)", vec!["titled.md"]),
        ("((title:支付服务))", vec!["titled.md"]),
        ("body:支付服务", vec!["bodied.md"]),
        ("(body:支付服务)", vec!["bodied.md"]),
        ("((body:支付服务))", vec!["bodied.md"]),
        (
            "(title:支付服务 OR body:支付服务)",
            vec!["bodied.md", "titled.md"],
        ),
        (
            "((title:支付服务) OR (body:支付服务))",
            vec!["bodied.md", "titled.md"],
        ),
    ] {
        let hits = store
            .reader
            .search_pages_for_project(ws, project, query.into(), 10, None)
            .await
            .unwrap();
        let mut paths: Vec<_> = hits.iter().map(|hit| hit.path.as_str()).collect();
        paths.sort_unstable();
        assert_eq!(paths, expected, "project query={query}");

        let hits = store
            .reader
            .search_pages_with_meta(query.into(), 10, None, None, Default::default())
            .await
            .unwrap();
        let mut paths: Vec<_> = hits.iter().map(|hit| hit.path.as_str()).collect();
        paths.sort_unstable();
        assert_eq!(paths, expected, "global query={query}");
    }
}

#[tokio::test]
async fn cjk_search_finds_a_word_written_with_the_iteration_mark() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, project) = scope(&store, "default", "app").await;

    store
        .writer
        .upsert_page(page(
            ws,
            project,
            "daily.md",
            "運用",
            "日々の作業ログを残す。",
        ))
        .await
        .unwrap();
    store
        .writer
        .upsert_page(page(
            ws,
            project,
            "country.md",
            "概要",
            "日本の明日の予定。",
        ))
        .await
        .unwrap();

    // Control: the decoy IS indexed and IS findable on its own terms, so its
    // absence below means 日々 matched as a unit rather than nothing matching.
    let decoy = store
        .reader
        .search_pages_for_project(ws, project, "日本".into(), 10, None)
        .await
        .unwrap();
    let paths: Vec<_> = decoy.iter().map(|hit| hit.path.as_str()).collect();
    assert!(
        paths.contains(&"country.md"),
        "control search failed: {paths:?}"
    );

    let iterated = store
        .reader
        .search_pages_for_project(ws, project, "日々".into(), 10, None)
        .await
        .unwrap();
    let paths: Vec<_> = iterated.iter().map(|hit| hit.path.as_str()).collect();
    assert!(
        paths.contains(&"daily.md"),
        "日々 was not findable as a unit: {paths:?}"
    );
    assert!(
        !paths.contains(&"country.md"),
        "日々 degraded to a bare 日 character match: {paths:?}"
    );
}

#[tokio::test]
async fn arabic_vocalized_and_indic_numerals_search_works() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, project) = scope(&store, "default", "demo-project").await;

    store
        .writer
        .upsert_page(page(
            ws,
            project,
            "team-hr.md",
            "خطة الموارد البشرية ٢٠٢٦",
            "أَحْمَدُ المَنْصُورُ يقود مشروع إدارة المعرفة والتوثيق.",
        ))
        .await
        .unwrap();

    // Unvocalized search against vocalized Tashkeel content
    let hits_name = store
        .reader
        .search_pages_for_project(ws, project, "احمد المنصور".into(), 10, None)
        .await
        .unwrap();
    assert_eq!(hits_name.len(), 1);
    assert_eq!(hits_name[0].path.as_str(), "team-hr.md");

    // Bare Alef + ASCII digits against Hamza-Alef + Eastern Arabic-Indic digits
    let hits_admin = store
        .reader
        .search_pages_for_project(ws, project, "ادارة 2026".into(), 10, None)
        .await
        .unwrap();
    assert_eq!(hits_admin.len(), 1);
    assert_eq!(hits_admin[0].path.as_str(), "team-hr.md");
}

#[tokio::test]
async fn arabic_punctuation_separated_words_are_searchable_independently() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, project) = scope(&store, "default", "demo-project").await;

    store
        .writer
        .upsert_page(page(
            ws,
            project,
            "slash.md",
            "إدارة/المعرفة",
            "بوابة التوثيق",
        ))
        .await
        .unwrap();
    store
        .writer
        .upsert_page(page(ws, project, "comma.md", "اللغات", "العربية،الإنجليزية"))
        .await
        .unwrap();
    store
        .writer
        .upsert_page(page(ws, project, "hyphen.md", "الفريق", "أحمد-المنصور"))
        .await
        .unwrap();

    for (query, expected_path) in [
        ("اداره", "slash.md"),
        ("المعرفه", "slash.md"),
        ("العربيه", "comma.md"),
        ("الانجليزيه", "comma.md"),
        ("احمد", "hyphen.md"),
        ("المنصور", "hyphen.md"),
    ] {
        let hits = store
            .reader
            .search_pages_for_project(ws, project, query.into(), 10, None)
            .await
            .unwrap();
        let paths: Vec<_> = hits.iter().map(|hit| hit.path.as_str()).collect();
        assert_eq!(
            paths,
            vec![expected_path],
            "punctuation-separated token failed for query={query}: {paths:?}"
        );
    }
}

#[tokio::test]
async fn arabic_indic_numeral_search_is_non_vacuous() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, project) = scope(&store, "default", "demo-project").await;

    // Contains only Eastern Arabic-Indic digits — no Arabic words shared with queries below.
    store
        .writer
        .upsert_page(page(ws, project, "year-only.md", "archive", "٢٠٢٦"))
        .await
        .unwrap();
    store
        .writer
        .upsert_page(page(ws, project, "year-era.md", "archive", "٢٠٢٦م"))
        .await
        .unwrap();
    store
        .writer
        .upsert_page(page(ws, project, "decoy.md", "archive", "١٩٩٩"))
        .await
        .unwrap();

    // Extended Arabic-Indic (Persian) digits find Eastern Arabic-Indic digits.
    let hits_extended = store
        .reader
        .search_pages_for_project(ws, project, "۲۰۲۶".into(), 10, None)
        .await
        .unwrap();
    let paths: Vec<_> = hits_extended.iter().map(|hit| hit.path.as_str()).collect();
    assert_eq!(paths, vec!["year-only.md"]);

    // ASCII digits alongside an unrelated Arabic word still match Eastern Arabic-Indic digits.
    let hits_mixed = store
        .reader
        .search_pages_for_project(ws, project, "غيرموجود 2026".into(), 10, None)
        .await
        .unwrap();
    let paths: Vec<_> = hits_mixed.iter().map(|hit| hit.path.as_str()).collect();
    assert_eq!(paths, vec!["year-only.md"]);

    // Attached ASCII digits + Arabic letter matches attached Indic digits + Arabic letter.
    let hits_era = store
        .reader
        .search_pages_for_project(ws, project, "2026م".into(), 10, None)
        .await
        .unwrap();
    let paths: Vec<_> = hits_era.iter().map(|hit| hit.path.as_str()).collect();
    assert_eq!(paths, vec!["year-era.md"]);
}

/// Issue #2817: natural-language CJK questions and non-contiguous compounds
/// arrive without spaces, so requiring every bigram in a run to appear
/// contiguously returns zero lexical hits. Expanding runs of 3+ CJK scalars
/// into bounded bigram `OR` terms alongside the contiguous phrase recovers
/// lexical recall across every CJK search path while keeping exact phrase
/// matches ranked ahead of partial matches and leaving quoted phrases and Latin
/// queries unchanged.
#[tokio::test]
async fn unspaced_cjk_questions_match_across_streams_and_rank_exact_phrases_first() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, project) = scope(&store, "default", "skills-index").await;

    store
        .writer
        .upsert_page(page(
            ws,
            project,
            "on-demand-skills.md",
            "按需加载技能",
            "对于不在当前列表中的低频技能，代理可以通过检索目录按需加载对应的指令文件。",
        ))
        .await
        .unwrap();
    store
        .writer
        .upsert_page(page(
            ws,
            project,
            "role-stack.md",
            "工程师职责",
            "工作角色聚焦分布式存储研发，主要技术栈包括 Rust 与 SQLite。",
        ))
        .await
        .unwrap();
    // Make the exact-phrase page substantially longer than the partial-match
    // pages so BM25 document-length normalization cannot hand it a free win.
    store
        .writer
        .upsert_page(page(
            ws,
            project,
            "exact-env.md",
            "说明文档",
            "这里记录详细的系统架构背景、日常维护流程、备份校验步骤、故障排查清单以及配置设备环境说明和后续跟进事项。",
        ))
        .await
        .unwrap();
    store
        .writer
        .upsert_page(page(
            ws,
            project,
            "split-env.md",
            "说明文档",
            "设备与环境配置说明",
        ))
        .await
        .unwrap();
    store
        .writer
        .upsert_page(page(
            ws,
            project,
            "reversed-env.md",
            "说明文档",
            "环境与设备",
        ))
        .await
        .unwrap();
    store
        .writer
        .upsert_page(page(ws, project, "single-env.md", "说明文档", "仅设备说明"))
        .await
        .unwrap();
    store
        .writer
        .upsert_page(page(
            ws,
            project,
            "deploy.md",
            "Deploy guide",
            "deploy the service after tests pass",
        ))
        .await
        .unwrap();

    // 1. Unspaced natural-language Chinese questions hit FTS (`fts_rank.is_some()`).
    let question_hits = search(&store, ws, project, "如何按需加载不在当前列表里的低频技能").await;
    assert!(!question_hits.is_empty());
    assert_eq!(question_hits[0].0.path.as_str(), "on-demand-skills.md");
    assert!(
        question_hits[0].1.fts_rank.is_some(),
        "expected non-zero FTS rank on unspaced CJK question: {:?}",
        question_hits[0].1
    );

    let role_hits = search(&store, ws, project, "我的工作角色和主要技术栈是什么？").await;
    assert!(!role_hits.is_empty());
    assert_eq!(role_hits[0].0.path.as_str(), "role-stack.md");
    assert!(role_hits[0].1.fts_rank.is_some());

    // 2. Non-contiguous compound `设备环境` finds exact, split, reversed, and
    // single-word pages, with the exact contiguous match strictly ranked #1
    // and two-word matches strictly outranking the single-word match.
    let compound_hits = search(&store, ws, project, "设备环境").await;
    let compound_paths: Vec<_> = compound_hits
        .iter()
        .map(|(hit, _)| hit.path.as_str())
        .collect();
    assert_eq!(
        compound_paths[0], "exact-env.md",
        "exact contiguous match must outrank partial bigram matches: {compound_paths:?}"
    );
    let split_pos = compound_paths
        .iter()
        .position(|p| *p == "split-env.md")
        .expect("split-env.md missing");
    let reversed_pos = compound_paths
        .iter()
        .position(|p| *p == "reversed-env.md")
        .expect("reversed-env.md missing");
    let single_pos = compound_paths
        .iter()
        .position(|p| *p == "single-env.md")
        .expect("single-env.md missing");
    assert!(
        split_pos < single_pos && reversed_pos < single_pos,
        "two-word bigram hits must outrank single-word hit: {compound_paths:?}"
    );

    // 3. Quoted CJK phrases stay on the primary exact stream without bigram
    // widening, and mixed Latin + CJK queries still find both scripts.
    let quoted = store
        .reader
        .search_pages_for_project(ws, project, "\"环境与设备\"".into(), 10, None)
        .await
        .unwrap();
    let quoted_paths: Vec<_> = quoted.iter().map(|hit| hit.path.as_str()).collect();
    assert_eq!(quoted_paths, vec!["reversed-env.md"]);

    let mixed = search(&store, ws, project, "deploy 设备环境").await;
    let mixed_paths: Vec<_> = mixed.iter().map(|(hit, _)| hit.path.as_str()).collect();
    assert!(mixed_paths.contains(&"deploy.md"));
    assert!(mixed_paths.contains(&"split-env.md"));

    // 4. Sibling call-site parity: `global=true` (`search_pages_with_meta`),
    // `as_of` (`search_pages_for_project_at`), `similar_existing_pages`, and
    // `observations_cjk_fts` (raw search, timeline search, R1 session votes).
    let global = store
        .reader
        .search_pages_with_meta(
            "如何按需加载不在当前列表里的低频技能".into(),
            10,
            None,
            None,
            ai_memory_store::PageFilter::default(),
        )
        .await
        .unwrap();
    assert!(!global.is_empty());
    assert_eq!(global[0].path.as_str(), "on-demand-skills.md");

    let as_of = store
        .reader
        .search_pages_for_project_at(
            ws,
            project,
            "如何按需加载不在当前列表里的低频技能".into(),
            10,
            i64::MAX / 2,
            true,
        )
        .await
        .unwrap();
    assert!(!as_of.is_empty());
    assert_eq!(as_of[0].0.path.as_str(), "on-demand-skills.md");

    let similar = store
        .reader
        .similar_existing_pages(
            ws,
            project,
            ai_memory_core::PageId::new(),
            "notes/new-skill-note.md",
            "如何按需加载低频技能",
            None,
            3,
        )
        .await
        .unwrap();
    assert!(
        similar
            .iter()
            .any(|hint| hint.path == "on-demand-skills.md"),
        "similar_existing_pages missed unspaced CJK overlap: {similar:?}"
    );

    let session_id = session(&store, ws, project).await;
    observe(
        &store,
        ws,
        project,
        session_id,
        "对于不在当前列表中的低频技能，代理按需加载指令",
    )
    .await;
    session_page(
        &store,
        ws,
        project,
        session_id,
        "English session summary without CJK terms",
    )
    .await;

    let obs_hits = store
        .reader
        .search_observations_for_project(
            ws,
            project,
            "如何按需加载不在当前列表里的低频技能".into(),
            10,
        )
        .await
        .unwrap();
    assert_eq!(obs_hits.len(), 1);
    assert_eq!(obs_hits[0].session_id, session_id);

    let timeline = store
        .reader
        .session_observations_scoped(
            ws,
            project,
            session_id,
            ai_memory_store::ObservationPage {
                limit: 10,
                offset: 0,
                order: ai_memory_store::ObservationOrder::Asc,
                kinds: None,
                query: Some("如何按需加载不在当前列表里的低频技能".into()),
            },
        )
        .await
        .unwrap();
    assert_eq!(timeline.total, 1);

    let voted = search(&store, ws, project, "如何按需加载不在当前列表里的低频技能").await;
    assert!(
        voted
            .iter()
            .any(|(hit, _)| hit.path.as_str() == format!("sessions/{session_id}.md")),
        "R1 observation stream did not vote for its session page on unspaced CJK question: {voted:?}"
    );

    // 5. >4 KiB distinct-CJK DoS guard runs cleanly through live SQLite FTS5.
    let huge_cjk: String = (0..2_000u32)
        .map(|i| char::from_u32(0x4e00 + i).unwrap())
        .collect();
    let _ = search(&store, ws, project, &huge_cjk).await;
    let _ = store
        .reader
        .search_observations_for_project(ws, project, huge_cjk, 10)
        .await
        .unwrap();
}

#[tokio::test]
async fn direct_insert_rolls_back_if_the_auxiliary_index_rejects_the_row() {
    use ai_memory_core::{NewObservation, ObservationKind, Sanitized, Sanitizer};
    use ai_memory_store::StoreError;

    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (workspace_id, project_id) = scope(&store, "test", "atomic").await;
    let session_id = session(&store, workspace_id, project_id).await;
    let db = rusqlite::Connection::open(store.db_path()).unwrap();
    let obs = Sanitized::new(
        NewObservation {
            workspace_id,
            project_id,
            session_id,
            occurred_at: None,
            kind: ObservationKind::UserPrompt,
            title: "probe".into(),
            body: "orchardtoken 大東京駅".into(),
            importance: 5,
            extension: None,
            source_event: None,
            file_path: None,
            trust_class: None,
        },
        &Sanitizer::builtin(),
    );

    let counts = || {
        db.query_row(
            "SELECT (SELECT COUNT(*) FROM observations),
                    (SELECT COUNT(*) FROM observations_fts WHERE observations_fts MATCH 'orchardtoken'),
                    (SELECT COUNT(*) FROM observations_cjk_fts)",
            [],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            },
        )
        .unwrap()
    };
    let before = counts();
    // Reserve only the next auxiliary rowid so the base INSERT and its FTS
    // trigger can succeed before the second index rejects the write.
    let reserved: i64 = db
        .query_row(
            "SELECT COALESCE(MAX(rowid), 0) + 1 FROM observations",
            [],
            |row| row.get(0),
        )
        .unwrap();
    db.execute(
        "INSERT INTO observations_cjk_fts(rowid, title, body) VALUES (?1, 'reserved', '')",
        rusqlite::params![reserved],
    )
    .unwrap();
    let err = store
        .writer
        .insert_observation(obs.clone())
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
    assert_eq!(
        db.execute(
            "DELETE FROM observations_cjk_fts WHERE rowid = ?1",
            rusqlite::params![reserved]
        )
        .unwrap(),
        1
    );
    let after_error = counts();
    store.writer.insert_observation(obs).await.unwrap();
    let after_retry = counts();
    assert_eq!(
        (after_error, after_retry),
        (before, (before.0 + 1, before.1 + 1, before.2 + 1)),
        "failed insert must leave neither the row nor its indexes; retry must add exactly one"
    );
}
