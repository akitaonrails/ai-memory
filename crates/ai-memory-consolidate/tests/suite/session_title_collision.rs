//! The session-page title collision guard must see every latest page of the
//! project, not only the newest 100 the briefing returns (#2960).

use ai_memory_core::{ActorContext, PagePath, SessionId, Tier};
use ai_memory_store::Store;
use ai_memory_wiki::{Wiki, WritePageRequest};
use tempfile::TempDir;

use crate::{disambiguate_colliding_session_title, existing_session_page_titles};

#[tokio::test]
async fn collision_guard_sees_a_title_older_than_the_newest_hundred_pages() {
    let tmp = TempDir::new().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let ws = store
        .writer
        .get_or_create_workspace("default")
        .await
        .unwrap();
    let proj = store
        .writer
        .get_or_create_project(ws, "titles", None)
        .await
        .unwrap();
    let wiki = Wiki::new(tmp.path(), store.writer.clone())
        .unwrap()
        .with_store_reader(store.reader.clone());

    let write = |path: String, title: String| {
        let wiki = &wiki;
        async move {
            wiki.write_page(WritePageRequest {
                workspace_id: ws,
                project_id: proj,
                path: PagePath::new(path).unwrap(),
                frontmatter: serde_json::json!({"title": title}),
                body: format!("{title} body."),
                tier: Tier::Episodic,
                pinned: false,
                title: None,
                admission_ctx: None,
                author_id: None,
                actor: ActorContext::anonymous(),
                evidence: Vec::new(),
                trust_class: None,
            })
            .await
            .unwrap();
        }
    };

    let page_a = SessionId::new();
    let title = "Weekly audit";
    write(format!("sessions/{page_a}.md"), title.to_string()).await;
    // Newer pages push page A out of the briefing's 100-row recent window.
    for i in 0..105 {
        write(format!("notes/n{i}.md"), format!("Note {i}")).await;
    }

    let page_b = SessionId::new();
    let existing =
        existing_session_page_titles(&store.reader, ws, proj, &ActorContext::anonymous(), page_b)
            .await;
    assert!(
        existing.iter().any(|t| t == title),
        "the old session page's title must still be checked"
    );
    let (new_title, _) =
        disambiguate_colliding_session_title(title, &format!("# {title}\n"), &existing, page_b)
            .expect("the colliding title must be suffixed");
    assert!(new_title.contains(&format!("session {}", &page_b.to_string()[..8])));

    // Control: the session's own page never collides with itself.
    let own =
        existing_session_page_titles(&store.reader, ws, proj, &ActorContext::anonymous(), page_a)
            .await;
    assert!(!own.iter().any(|t| t == title));
}

#[tokio::test]
async fn collision_guard_does_not_depend_on_the_briefing() {
    let tmp = TempDir::new().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let ws = store
        .writer
        .get_or_create_workspace("default")
        .await
        .unwrap();
    let proj = store
        .writer
        .get_or_create_project(ws, "titles", None)
        .await
        .unwrap();
    let wiki = Wiki::new(tmp.path(), store.writer.clone())
        .unwrap()
        .with_store_reader(store.reader.clone());

    let page_a = SessionId::new();
    let title = "Weekly audit";
    wiki.write_page(WritePageRequest {
        workspace_id: ws,
        project_id: proj,
        path: PagePath::new(format!("sessions/{page_a}.md")).unwrap(),
        frontmatter: serde_json::json!({"title": title}),
        body: format!("{title} body."),
        tier: Tier::Episodic,
        pinned: false,
        title: None,
        admission_ctx: None,
        author_id: None,
        actor: ActorContext::anonymous(),
        evidence: Vec::new(),
        trust_class: None,
    })
    .await
    .unwrap();

    let conn = rusqlite::Connection::open(store.db_path()).unwrap();
    conn.execute_batch("DROP TABLE agent_messages").unwrap();
    drop(conn);
    let brief = store
        .reader
        .briefing_for_project(
            ws,
            proj,
            100,
            ai_memory_core::OwnerFilter::for_actor_context(&ActorContext::anonymous()),
            false,
        )
        .await;
    assert!(brief.is_err(), "the briefing must fail for this check");

    let page_b = SessionId::new();
    let existing =
        existing_session_page_titles(&store.reader, ws, proj, &ActorContext::anonymous(), page_b)
            .await;
    assert!(
        existing.iter().any(|t| t == title),
        "the guard must still see every latest title"
    );
}
