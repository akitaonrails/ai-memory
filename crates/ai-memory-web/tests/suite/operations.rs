//! Browser writes, directed delivery and scoped operational views.

use ai_memory_core::{
    ActorContext, AgentKind, AuthLevel, AuthorizedViewer, MessageBox, NewSession, NewUser,
    OwnerFilter, SessionId, TokenCall, UserRole,
};
use ai_memory_store::{GrantLevel, Store};
use ai_memory_web::{api_router, router};
use ai_memory_wiki::Wiki;
use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use serde_json::{Value, json};
use tower::ServiceExt;

async fn fixture() -> (
    tempfile::TempDir,
    Store,
    Wiki,
    ai_memory_core::WorkspaceId,
    ai_memory_core::ProjectId,
    SessionId,
) {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let wiki = Wiki::new(tmp.path(), store.writer.clone()).unwrap();
    let ws = store.writer.get_or_create_workspace("team").await.unwrap();
    let project = store
        .writer
        .get_or_create_project(ws, "app", None)
        .await
        .unwrap();
    let sid = SessionId::new();
    store
        .writer
        .begin_session(NewSession {
            id: sid,
            workspace_id: ws,
            project_id: project,
            agent_kind: AgentKind::Codex,
            cwd: None,
            actor_user: None,
            occurred_at: None,
            origin: None,
            lineage: None,
        })
        .await
        .unwrap();
    (tmp, store, wiki, ws, project, sid)
}

fn body() -> Value {
    json!({"from_workspace":"team","from_project":"app","to_workspace":"team","to_project":"app","to_agent":"codex","subject":"Review <script>test</script>","body":"Please inspect the large context."})
}
fn send() -> axum::http::request::Builder {
    Request::builder()
        .method("POST")
        .uri("/messages")
        .header("content-type", "application/json")
        .header("x-ai-memory-ui", "1")
}
async fn text(response: axum::response::Response) -> String {
    String::from_utf8(
        axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap()
}

#[tokio::test]
async fn operations_project_tabs_have_one_default_panel_and_matching_controls() {
    let (_tmp, store, wiki, _, _, _) = fixture().await;
    let response = router(store.reader.clone(), wiki)
        .oneshot(
            Request::builder()
                .uri("/w/team/app")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let html = text(response).await;
    assert_eq!(
        html.matches("class=\"project-panel\" role=\"tabpanel\"")
            .count(),
        5
    );
    assert_eq!(html.matches("<a id=\"project-tab-").count(), 5);
    for tab in ["overview", "agents", "tokens", "sessions", "knowledge"] {
        let panel = html
            .split(&format!("<section id=\"project-panel-{tab}\""))
            .nth(1)
            .unwrap()
            .split('>')
            .next()
            .unwrap();
        assert_eq!(panel.contains("hidden"), tab != "overview");
        assert!(panel.contains(&format!("aria-labelledby=\"project-tab-{tab}\"")));
        let control = html
            .split(&format!("<a id=\"project-tab-{tab}\""))
            .nth(1)
            .unwrap()
            .split('>')
            .next()
            .unwrap();
        assert!(control.contains(&format!("href=\"w/team/app?tab={tab}\"")));
        assert!(control.contains(&format!("aria-controls=\"project-panel-{tab}\"")));
        assert!(control.contains(&format!("aria-selected=\"{}\"", tab == "overview")));
        assert_eq!(control.contains("tabindex=\"-1\""), tab != "overview");
    }
    let overview = html
        .split("id=\"project-panel-overview\"")
        .nth(1)
        .unwrap()
        .split("id=\"project-panel-agents\"")
        .next()
        .unwrap();
    assert!(overview.contains("Project capture summary") && overview.contains("Mailbox"));
    for detail in [
        "id=\"agents\"",
        "id=\"token-usage\"",
        "id=\"knowledge\"",
        "id=\"session-token-table\"",
    ] {
        assert!(!overview.contains(detail));
    }
}

#[tokio::test]
async fn operations_project_summary_counts_sessions_in_its_workspace() {
    let (_tmp, store, wiki, _, _, _) = fixture().await;
    let other = store.writer.get_or_create_workspace("other").await.unwrap();
    let project = store
        .writer
        .get_or_create_project(other, "app", None)
        .await
        .unwrap();
    for _ in 0..2 {
        store
            .writer
            .begin_session(NewSession {
                id: SessionId::new(),
                workspace_id: other,
                project_id: project,
                agent_kind: AgentKind::Codex,
                cwd: None,
                actor_user: None,
                occurred_at: None,
                origin: None,
                lineage: None,
            })
            .await
            .unwrap();
    }
    let app = router(store.reader.clone(), wiki);
    for (workspace, expected) in [("team", 1), ("other", 2)] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/w/{workspace}/app"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let html = text(response).await;
        assert!(html.contains(&format!(
            "<strong>{expected}</strong><small>Registered activity</small>"
        )));
        assert!(html.contains(&format!(
            "<strong>{expected}</strong><small>Only unfinished sessions</small>"
        )));
    }
}

#[tokio::test]
async fn operations_inbox_filters_initial_agents_by_both_project_coordinates() {
    let (_tmp, store, wiki, ws, _, _) = fixture().await;
    let other_ws = store.writer.get_or_create_workspace("other").await.unwrap();
    for (workspace, name, agent) in [
        (ws, "different", Some(AgentKind::ClaudeCode)),
        (other_ws, "app", Some(AgentKind::GeminiCli)),
        (ws, "empty", None),
    ] {
        let project = store
            .writer
            .get_or_create_project(workspace, name, None)
            .await
            .unwrap();
        if let Some(agent_kind) = agent {
            store
                .writer
                .begin_session(NewSession {
                    id: SessionId::new(),
                    workspace_id: workspace,
                    project_id: project,
                    agent_kind,
                    cwd: None,
                    actor_user: None,
                    occurred_at: None,
                    origin: None,
                    lineage: None,
                })
                .await
                .unwrap();
        }
    }
    let app = router(store.reader.clone(), wiki);
    for (workspace, project, agent) in [
        ("team", "app", Some("codex")),
        ("team", "different", Some("claude-code")),
        ("other", "app", Some("gemini-cli")),
        ("team", "empty", None),
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!(
                        "/inbox?workspace={workspace}&project={project}&agent={}",
                        agent.unwrap_or("codex")
                    ))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let html = text(response).await;
        let select = html
            .split("<select id=\"message-to\"")
            .nth(1)
            .unwrap()
            .split("</select>")
            .next()
            .unwrap();
        assert_eq!(
            select.matches("data-agent=").count(),
            usize::from(agent.is_some())
        );
        for candidate in ["codex", "claude-code", "gemini-cli"] {
            assert_eq!(
                select.contains(&format!("data-agent=\"{candidate}\"")),
                agent == Some(candidate),
                "{workspace}/{project}: {select}"
            );
        }
        let button = html
            .split("<button class=\"primary-button send-button\"")
            .nth(1)
            .unwrap()
            .split('>')
            .next()
            .unwrap();
        assert_eq!(button.contains("disabled"), agent.is_none());
        if agent.is_some() {
            assert!(select.contains(&format!("data-workspace=\"{workspace}\"")));
            assert!(select.contains(&format!("data-project=\"{project}\"")));
            assert!(select.contains("selected"));
            assert!(!select.split('>').next().unwrap().contains("disabled"));
        } else {
            assert!(select.split('>').next().unwrap().contains("disabled"));
            assert!(select.contains("No registered agents in this project"));
        }
    }
}

#[tokio::test]
async fn operations_browser_can_send_to_an_explicit_other_project() {
    let (_tmp, store, wiki, ws, source, _) = fixture().await;
    let target_ws = store.writer.get_or_create_workspace("other").await.unwrap();
    let target = store
        .writer
        .get_or_create_project(target_ws, "app", None)
        .await
        .unwrap();
    store
        .writer
        .begin_session(NewSession {
            id: SessionId::new(),
            workspace_id: target_ws,
            project_id: target,
            agent_kind: AgentKind::ClaudeCode,
            cwd: None,
            actor_user: None,
            occurred_at: None,
            origin: None,
            lineage: None,
        })
        .await
        .unwrap();
    let app = router(store.reader.clone(), wiki);
    let mut value = body();
    value["to_workspace"] = json!("other");
    value["to_agent"] = json!("claude-code");
    let response = app
        .oneshot(send().body(Body::from(value.to_string())).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    let mail = store
        .reader
        .list_messages(target_ws, target, MessageBox::Inbox, 50)
        .await
        .unwrap();
    assert_eq!(mail.len(), 1);
    assert_eq!(mail[0].to_agent, Some(AgentKind::ClaudeCode));
    assert_eq!(mail[0].origin.from_workspace_id, ws);
    assert_eq!(mail[0].origin.from_project_id, source);
    assert_eq!(
        store
            .reader
            .pending_message_count(ws, source)
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn operations_inbox_queue_context_hides_foreign_projects_and_preserves_mail() {
    let (_tmp, store, wiki, ws, project, _) = fixture().await;
    let foreign_ws = store
        .writer
        .get_or_create_workspace("private-team")
        .await
        .unwrap();
    let foreign = store
        .writer
        .get_or_create_project(foreign_ws, "app", None)
        .await
        .unwrap();
    let idle = store
        .writer
        .get_or_create_project(ws, "idle", None)
        .await
        .unwrap();
    for (workspace_id, project_id) in [(foreign_ws, foreign), (ws, idle)] {
        store
            .writer
            .begin_session(NewSession {
                id: SessionId::new(),
                workspace_id,
                project_id,
                agent_kind: AgentKind::Codex,
                cwd: None,
                actor_user: None,
                occurred_at: None,
                origin: None,
                lineage: None,
            })
            .await
            .unwrap();
    }
    let app = router(store.reader.clone(), wiki);
    for workspace in ["team", "private-team", "private-team"] {
        let mut value = body();
        value["to_workspace"] = json!(workspace);
        let response = app
            .clone()
            .oneshot(
                send()
                    .extension(AuthLevel::Root)
                    .body(Body::from(value.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
    }
    let root = text(
        app.clone()
            .oneshot(
                Request::builder()
                    .uri("/inbox?workspace=team&project=idle")
                    .extension(AuthLevel::Root)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    let overview = root
        .split("<section class=\"surface mail-overview\"")
        .nth(1)
        .unwrap()
        .split("</section>")
        .next()
        .unwrap();
    assert!(overview.contains("3 queued"));
    for (workspace, count) in [("team", 1), ("private-team", 2)] {
        let card = overview
            .split(&format!("data-mailbox-workspace=\"{workspace}\""))
            .nth(1)
            .unwrap()
            .split("</a>")
            .next()
            .unwrap();
        assert!(card.contains("data-mailbox-project=\"app\""));
        assert!(card.contains(&format!("{count} queued")));
        assert!(
            overview.contains(&format!("inbox?workspace={workspace}&#38;project=app"))
                || overview.contains(&format!("inbox?workspace={workspace}&amp;project=app"))
        );
    }
    assert!(root.contains("Viewing mailbox:"));
    assert!(root.contains("<strong>team / idle</strong>"));
    assert!(!root.contains("NEW MESSAGE"));
    let default = text(
        app.clone()
            .oneshot(
                Request::builder()
                    .uri("/inbox")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert!(
        !default.contains("<strong>team / idle</strong>"),
        "default must prefer a queued mailbox"
    );
    for id in [project, foreign, idle] {
        store
            .writer
            .set_access_mode(id, ai_memory_store::AccessMode::Restricted)
            .await
            .unwrap();
    }
    let user = store
        .writer
        .create_human_user(
            NewUser {
                username: "mail-reader".into(),
                name: None,
                email: None,
            },
            UserRole::User,
            None,
            false,
        )
        .await
        .unwrap();
    store
        .writer
        .grant_memory(user, project, GrantLevel::Read, None)
        .await
        .unwrap();
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/inbox")
                .extension(AuthLevel::User)
                .extension(AuthorizedViewer(user))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let html = text(response).await;
    assert!(html.contains("<strong>1 queued</strong>"));
    assert!(html.contains("<strong>team / app</strong>"));
    assert!(
        !html.contains("private-team"),
        "restricted project names must not leak through queue context"
    );
    assert!(!html.contains("data-mailbox-project=\"idle\""));
    let root = text(
        app.clone()
            .oneshot(
                Request::builder()
                    .uri("/inbox")
                    .extension(AuthLevel::Root)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert!(root.contains("private-team"));
    assert!(root.contains("<strong>3 queued</strong>"));
    for (uri, expected) in [
        (
            "/inbox?workspace=private-team&project=app",
            StatusCode::FORBIDDEN,
        ),
        ("/inbox?workspace=team", StatusCode::BAD_REQUEST),
        ("/inbox?project=app", StatusCode::BAD_REQUEST),
        (
            "/inbox?workspace=team&project=missing",
            StatusCode::NOT_FOUND,
        ),
    ] {
        assert_eq!(
            app.clone()
                .oneshot(
                    Request::builder()
                        .uri(uri)
                        .extension(AuthLevel::User)
                        .extension(AuthorizedViewer(user))
                        .body(Body::empty())
                        .unwrap()
                )
                .await
                .unwrap()
                .status(),
            expected,
            "{uri}"
        );
    }
    assert_eq!(
        store
            .reader
            .pending_message_count(ws, project)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        store
            .reader
            .pending_message_count(foreign_ws, foreign)
            .await
            .unwrap(),
        2
    );
}

#[tokio::test]
async fn operations_notifications_are_read_only_and_hide_restricted_projects() {
    let (_tmp, store, wiki, ws, project, _) = fixture().await;
    let app = router(store.reader.clone(), wiki);
    let request = |user| {
        let request = Request::builder().uri("/inbox/notifications");
        let request = match user {
            Some(user) => request
                .extension(AuthLevel::User)
                .extension(AuthorizedViewer(user)),
            None => request.extension(AuthLevel::Root),
        };
        request.body(Body::empty()).unwrap()
    };
    let response = app.clone().oneshot(request(None)).await.unwrap();
    assert_eq!(response.headers()["cache-control"], "no-store");
    let empty: Value = serde_json::from_str(&text(response).await).unwrap();
    assert_eq!(empty, json!({"pending":0,"project_count":0,"projects":[]}));
    let foreign_ws = store
        .writer
        .get_or_create_workspace("private-team")
        .await
        .unwrap();
    let mut restricted = Vec::new();
    for (workspace, workspace_id, name, n) in [
        ("team", ws, "app", 1),
        ("private-team", foreign_ws, "app", 2),
        ("team", ws, "mail-0", 1),
        ("team", ws, "mail-1", 1),
        ("team", ws, "mail-2", 1),
        ("team", ws, "mail-3", 1),
        ("team", ws, "mail-4", 1),
        ("team", ws, "mail-5", 1),
    ] {
        let pid = store
            .writer
            .get_or_create_project(workspace_id, name, None)
            .await
            .unwrap();
        if pid != project {
            store
                .writer
                .begin_session(NewSession {
                    id: SessionId::new(),
                    workspace_id,
                    project_id: pid,
                    agent_kind: AgentKind::Codex,
                    cwd: None,
                    actor_user: None,
                    occurred_at: None,
                    origin: None,
                    lineage: None,
                })
                .await
                .unwrap();
            restricted.push(pid);
        }
        for _ in 0..n {
            let mut value = body();
            value["to_workspace"] = json!(workspace);
            value["to_project"] = json!(name);
            assert_eq!(
                app.clone()
                    .oneshot(
                        send()
                            .extension(AuthLevel::Root)
                            .body(Body::from(value.to_string()))
                            .unwrap()
                    )
                    .await
                    .unwrap()
                    .status(),
                StatusCode::CREATED
            );
        }
    }
    let root: Value =
        serde_json::from_str(&text(app.clone().oneshot(request(None)).await.unwrap()).await)
            .unwrap();
    assert_eq!(root["pending"], 9);
    assert_eq!(root["project_count"], 8);
    assert_eq!(root["projects"].as_array().unwrap().len(), 5);
    assert_eq!(
        root["projects"][0],
        json!({"workspace":"private-team","project":"app","pending":2})
    );
    assert!(
        !root.to_string().contains("Review"),
        "notifications must not carry message content"
    );
    for id in restricted.into_iter().chain([project]) {
        store
            .writer
            .set_access_mode(id, ai_memory_store::AccessMode::Restricted)
            .await
            .unwrap();
    }
    let user = store
        .writer
        .create_human_user(
            NewUser {
                username: "notification-reader".into(),
                name: None,
                email: None,
            },
            UserRole::User,
            None,
            false,
        )
        .await
        .unwrap();
    store
        .writer
        .grant_memory(user, project, GrantLevel::Read, None)
        .await
        .unwrap();
    let response = app.clone().oneshot(request(Some(user))).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let visible: Value = serde_json::from_str(&text(response).await).unwrap();
    assert_eq!(
        visible,
        json!({"pending":1,"project_count":1,"projects":[{"workspace":"team","project":"app","pending":1}]})
    );
    assert_eq!(
        store
            .reader
            .pending_message_count(ws, project)
            .await
            .unwrap(),
        1
    );
    let refused = app
        .oneshot(
            Request::builder()
                .uri("/inbox?workspace=private-team&project=app&state=pending")
                .extension(AuthLevel::User)
                .extension(AuthorizedViewer(user))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(refused.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn operations_pending_mail_is_filtered_before_history_pagination() {
    let (_tmp, store, wiki, ws, project, _) = fixture().await;
    let app = router(store.reader.clone(), wiki);
    for n in 0..51 {
        let mut value = body();
        value["subject"] = json!(if n == 0 {
            "Old pending request".to_owned()
        } else {
            format!("Collected request {n}")
        });
        let response = app
            .clone()
            .oneshot(send().body(Body::from(value.to_string())).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
        let row: Value = serde_json::from_str(&text(response).await).unwrap();
        if n > 0 {
            store
                .writer
                .pop_message(
                    ai_memory_core::MessageClaim {
                        workspace_id: ws,
                        project_id: project,
                        claiming_agent: AgentKind::Codex,
                        claiming_session: None,
                        claiming_environment: None,
                        claiming_user: None,
                    },
                    Some(row["message_id"].as_str().unwrap().parse().unwrap()),
                )
                .await
                .unwrap()
                .unwrap();
        }
    }
    let get = |uri| Request::builder().uri(uri).body(Body::empty()).unwrap();
    let all = text(
        app.clone()
            .oneshot(get("/inbox?workspace=team&project=app&state="))
            .await
            .unwrap(),
    )
    .await;
    assert!(!all.contains("Old pending request"));
    assert!(
        all.contains("offset=50&amp;state="),
        "All-history pagination must preserve the explicit empty state filter"
    );
    let tail = text(
        app.clone()
            .oneshot(get("/inbox?workspace=team&project=app&state=&offset=50"))
            .await
            .unwrap(),
    )
    .await;
    assert!(tail.contains("Old pending request"));
    let default = text(
        app.clone()
            .oneshot(get("/inbox?workspace=team&project=app"))
            .await
            .unwrap(),
    )
    .await;
    assert!(default.contains("Old pending request"));
    assert!(!default.contains("Collected request"));

    let filtered = text(
        app.clone()
            .oneshot(get("/inbox?workspace=team&project=app&state=pending"))
            .await
            .unwrap(),
    )
    .await;
    assert!(filtered.contains("Old pending request"));
    assert!(!filtered.contains("Collected request"));
    assert_eq!(filtered.matches("class=\"mail-row\"").count(), 1);
    let collected = text(
        app.clone()
            .oneshot(get("/inbox?workspace=team&project=app&state=claimed"))
            .await
            .unwrap(),
    )
    .await;
    assert!(!collected.contains("Old pending request"));
    assert_eq!(collected.matches("class=\"mail-row\"").count(), 50);
    assert_eq!(
        app.oneshot(get("/inbox?workspace=team&project=app&state=unknown"))
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        store
            .reader
            .pending_message_count(ws, project)
            .await
            .unwrap(),
        1
    );
}

#[tokio::test]
async fn operations_pending_mail_skips_expired_messages_before_pagination() {
    let (_tmp, store, wiki, ws, project, _) = fixture().await;
    let app = router(store.reader.clone(), wiki);
    let live = queue_message(&app).await;
    // A full page of newer messages expires before the next forget sweep.
    for _ in 0..50 {
        queue_message(&app).await;
    }
    let live_id = live.parse::<ai_memory_core::MessageId>().unwrap();
    rusqlite::Connection::open(store.db_path())
        .unwrap()
        .execute(
            "UPDATE agent_messages SET expires_at = ?1 WHERE id <> ?2",
            rusqlite::params![
                jiff::Timestamp::now().as_microsecond() - 1,
                live_id.as_bytes()
            ],
        )
        .unwrap();
    assert_eq!(
        store
            .reader
            .pending_message_count(ws, project)
            .await
            .unwrap(),
        1
    );

    for suffix in ["", "&state=pending", "&box=outbox&state=pending", "&state="] {
        let request = Request::builder()
            .uri(format!("/inbox?workspace=team&project=app{suffix}"))
            .body(Body::empty())
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let page = text(response).await;
        let rows = page.matches(r#"class="mail-row""#).count();
        if suffix == "&state=" {
            assert_eq!(rows, 50, "all history still includes unswept mail");
            assert_eq!(page.matches(r#"data-state="expired""#).count(), 50);
            assert!(!page.contains(r#"data-message-action="begin""#));
        } else {
            assert_eq!(
                rows, 1,
                "pending rows should match the badge for {suffix:?}"
            );
            assert!(page.contains(&live), "the live message belongs on page one");
            if suffix.is_empty() {
                assert!(page.contains(r#"data-message-action="begin""#));
            }
        }
    }
}

#[tokio::test]
async fn operations_browser_send_and_inbox_reads_preserve_pending_state() {
    let (_tmp, store, wiki, ws, project, _) = fixture().await;
    let app = router(store.reader.clone(), wiki);
    let response = app
        .clone()
        .oneshot(send().body(Body::from(body().to_string())).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    let result: Value = serde_json::from_str(&text(response).await).unwrap();
    assert!(result["message_id"].is_string());
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/inbox?workspace=team&project=app")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let html = text(response).await;
    assert!(html.contains("Review &lt;script&gt;test&lt;/script&gt;"));
    assert!(!html.contains("Review <script>"));
    assert!(html.contains("Queued"));
    assert!(html.contains("Codex"));
    assert!(html.contains("Please inspect the large context."));
    assert_eq!(
        store
            .reader
            .pending_message_count(ws, project)
            .await
            .unwrap(),
        1
    );
    let mail = store
        .reader
        .list_messages(ws, project, MessageBox::Inbox, 50)
        .await
        .unwrap();
    assert_eq!(mail[0].to_agent, Some(AgentKind::Codex));
}

#[tokio::test]
async fn operations_browser_send_refuses_cross_origin_unknown_recipient_and_empty_body() {
    let (_tmp, store, wiki, ws, project, _) = fixture().await;
    let app = router(store.reader.clone(), wiki);
    let mut unknown = body();
    unknown["to_agent"] = json!("claude-code");
    let mut empty = body();
    empty["body"] = json!("");
    for value in [unknown, empty] {
        assert_eq!(
            app.clone()
                .oneshot(send().body(Body::from(value.to_string())).unwrap())
                .await
                .unwrap()
                .status(),
            StatusCode::BAD_REQUEST
        );
    }
    assert_eq!(
        app.clone()
            .oneshot(
                send()
                    .header("host", "localhost:49374")
                    .header("origin", "https://foreign.example")
                    .body(Body::from(body().to_string()))
                    .unwrap()
            )
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/messages")
                    .header("content-type", "application/json")
                    .body(Body::from(body().to_string()))
                    .unwrap()
            )
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        store
            .reader
            .pending_message_count(ws, project)
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn operations_message_write_obeys_root_user_and_project_grants() {
    let (_tmp, store, wiki, ws, project, _) = fixture().await;
    store
        .writer
        .set_access_mode(project, ai_memory_store::AccessMode::Restricted)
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
            None,
            false,
        )
        .await
        .unwrap();
    store
        .writer
        .grant_memory(user, project, GrantLevel::Read, None)
        .await
        .unwrap();
    let app = router(store.reader.clone(), wiki);
    let request = || {
        send()
            .extension(AuthLevel::User)
            .extension(AuthorizedViewer(user))
            .body(Body::from(body().to_string()))
            .unwrap()
    };
    assert_eq!(
        app.clone().oneshot(request()).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        app.clone()
            .oneshot(send().body(Body::from(body().to_string())).unwrap())
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    store
        .writer
        .grant_memory(user, project, GrantLevel::Write, None)
        .await
        .unwrap();
    assert_eq!(
        app.clone().oneshot(request()).await.unwrap().status(),
        StatusCode::CREATED
    );
    assert_eq!(
        app.oneshot(
            send()
                .extension(AuthLevel::Root)
                .body(Body::from(body().to_string()))
                .unwrap()
        )
        .await
        .unwrap()
        .status(),
        StatusCode::CREATED
    );
    assert_eq!(
        store
            .reader
            .pending_message_count(ws, project)
            .await
            .unwrap(),
        2
    );
}

#[tokio::test]
async fn operations_browser_messages_use_the_configured_sanitizer_and_admission() {
    use ai_memory_core::{SanitizeConfig, Sanitizer};
    use ai_memory_wiki::{AdmissionChain, AdmissionOp, FailurePolicy, WebhookConfig};
    let (_tmp, store, wiki, ws, project, _) = fixture().await;
    let wiki = wiki.with_sanitizer(
        Sanitizer::new(&SanitizeConfig {
            extra_patterns: vec!["PRIVATE_MARKER".into()],
            allowlist: Vec::new(),
        })
        .unwrap(),
    );
    let mut value = body();
    value["body"] = json!("Inspect PRIVATE_MARKER safely");
    value["subject"] = json!("PRIVATE_MARKER");
    assert_eq!(
        router(store.reader.clone(), wiki.clone())
            .oneshot(send().body(Body::from(value.to_string())).unwrap())
            .await
            .unwrap()
            .status(),
        StatusCode::CREATED
    );
    let mail = store
        .reader
        .list_messages(ws, project, MessageBox::Inbox, 50)
        .await
        .unwrap();
    assert!(!mail[0].body.contains("PRIVATE_MARKER"));
    assert!(!mail[0].subject.as_ref().unwrap().contains("PRIVATE_MARKER"));
    let app = router(store.reader.clone(), wiki.clone());
    let id = mail[0].id.to_string();
    let scope = json!({"workspace": "team", "project": "app"});
    let mut saved = scope.clone();
    saved["subject"] = json!("PRIVATE_MARKER");
    saved["body"] = json!("Edited PRIVATE_MARKER safely");
    for (action, payload) in [("edit", scope), ("save", saved)] {
        let response = app
            .clone()
            .oneshot(
                edit(&id, action)
                    .body(Body::from(payload.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{action}");
    }
    let mail = store
        .reader
        .list_messages(ws, project, MessageBox::Inbox, 50)
        .await
        .unwrap();
    assert!(mail[0].body.starts_with("Edited "));
    assert!(!mail[0].body.contains("PRIVATE_MARKER"));
    assert!(!mail[0].subject.as_ref().unwrap().contains("PRIVATE_MARKER"));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/deny", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            axum::Router::new().route(
                "/deny",
                axum::routing::post(|| async { StatusCode::FORBIDDEN }),
            ),
        )
        .await
        .unwrap()
    });
    let chain = AdmissionChain::new(vec![WebhookConfig {
        name: "deny-browser-mail".into(),
        url,
        timeout_ms: 2_000,
        failure_policy: FailurePolicy::Reject,
        events: vec![AdmissionOp::MessageSend],
        blocking: true,
        projects: Vec::new(),
        headers: Vec::new(),
    }])
    .unwrap();
    let wiki = wiki
        .with_store_reader(store.reader.clone())
        .with_admission_chain(chain);
    assert_eq!(
        router(store.reader.clone(), wiki)
            .oneshot(send().body(Body::from(body().to_string())).unwrap())
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        store
            .reader
            .pending_message_count(ws, project)
            .await
            .unwrap(),
        1
    );
    server.abort();
}

#[tokio::test]
async fn operations_agent_totals_and_session_drilldown_do_not_multiply_tokens() {
    let (_tmp, store, wiki, ws, project, sid) = fixture().await;
    let calls: Vec<_> = (0..3)
        .map(|i| TokenCall {
            context: None,
            call_id: format!("call-{i}"),
            input_tokens: 100,
            output_tokens: 30,
            cache_read_tokens: 400,
            cache_write_tokens: 20,
            model: Some("test-model".into()),
        })
        .collect();
    store.writer.upsert_token_calls(sid, calls).await.unwrap();
    let report = store
        .reader
        .agent_usage(ws, project, OwnerFilter::Any)
        .await
        .unwrap();
    assert_eq!(report[0].input, 300);
    assert_eq!(report[0].calls, 3);
    assert_eq!(report[0].sessions, 1);
    let app = router(store.reader.clone(), wiki);
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/w/team/app/agents/codex")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let html = text(response).await;
    assert!(html.contains("Codex"));
    assert!(html.contains(&sid.to_string()));
    assert!(html.contains("href=\"#agent-sessions\""));
    assert!(html.contains("?tab=tokens&calls_agent=codex#token-usage"));
    let response = app
        .oneshot(
            Request::builder()
                .uri(format!("/w/team/app/s/{sid}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let html = text(response).await;
    assert!(html.contains("test-model"));
    assert!(html.contains("call-2"));
    let foreign = store
        .reader
        .session_token_usage(
            ai_memory_core::WorkspaceId::new(),
            project,
            sid,
            OwnerFilter::Any,
        )
        .await
        .unwrap();
    assert_eq!(foreign.call_count, 0);
}

#[tokio::test]
async fn operations_message_requires_write_access_to_both_project_coordinates() {
    let (_tmp, store, wiki, ws, source, _) = fixture().await;
    let target = store
        .writer
        .get_or_create_project(ws, "destination", None)
        .await
        .unwrap();
    store
        .writer
        .begin_session(NewSession {
            id: SessionId::new(),
            workspace_id: ws,
            project_id: target,
            agent_kind: AgentKind::Codex,
            cwd: None,
            actor_user: None,
            occurred_at: None,
            origin: None,
            lineage: None,
        })
        .await
        .unwrap();
    for project in [source, target] {
        store
            .writer
            .set_access_mode(project, ai_memory_store::AccessMode::Restricted)
            .await
            .unwrap();
    }
    let user = store
        .writer
        .create_human_user(
            NewUser {
                username: "writer".into(),
                name: None,
                email: None,
            },
            UserRole::User,
            None,
            false,
        )
        .await
        .unwrap();
    store
        .writer
        .grant_memory(user, source, GrantLevel::Write, None)
        .await
        .unwrap();
    store
        .writer
        .grant_memory(user, target, GrantLevel::Read, None)
        .await
        .unwrap();
    let app = router(store.reader.clone(), wiki);
    for (from, to) in [("app", "destination"), ("destination", "app")] {
        let mut value = body();
        value["from_project"] = json!(from);
        value["to_project"] = json!(to);
        let response = app
            .clone()
            .oneshot(
                send()
                    .extension(AuthLevel::User)
                    .extension(AuthorizedViewer(user))
                    .body(Body::from(value.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }
    assert_eq!(
        store
            .reader
            .pending_message_count(ws, target)
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        store
            .reader
            .pending_message_count(ws, source)
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn operations_agent_aggregates_and_drilldowns_apply_ownership_before_totals() {
    let (_tmp, store, _wiki, ws, project, _) = fixture().await;
    let alice = ai_memory_core::IdentityKey::User("alice".into()).storage_key();
    let bob = ai_memory_core::IdentityKey::User("bob".into()).storage_key();
    let mut sessions = Vec::new();
    for (owner, tokens) in [(alice.clone(), 100), (bob, 900)] {
        let sid = SessionId::new();
        store
            .writer
            .begin_session(NewSession {
                id: sid,
                workspace_id: ws,
                project_id: project,
                agent_kind: AgentKind::Codex,
                cwd: None,
                actor_user: Some(owner),
                occurred_at: None,
                origin: None,
                lineage: None,
            })
            .await
            .unwrap();
        store
            .writer
            .upsert_token_calls(
                sid,
                vec![TokenCall {
                    context: None,
                    call_id: sid.to_string(),
                    input_tokens: tokens,
                    output_tokens: 5,
                    cache_read_tokens: 0,
                    cache_write_tokens: 0,
                    model: None,
                }],
            )
            .await
            .unwrap();
        sessions.push(sid);
    }
    let filter = OwnerFilter::User(alice);
    let totals = store
        .reader
        .agent_usage(ws, project, filter.clone())
        .await
        .unwrap();
    assert_eq!(totals[0].sessions, 2); // Shared legacy sessions remain readable.
    assert_eq!(totals[0].input, 100);
    assert_eq!(totals[0].calls, 1);
    let rows = store
        .reader
        .agent_sessions(ws, project, AgentKind::Codex, filter.clone(), 0)
        .await
        .unwrap();
    assert!(rows.iter().any(|s| s.session_id == sessions[0]));
    assert!(!rows.iter().any(|s| s.session_id == sessions[1]));
    let foreign = store
        .reader
        .session_token_usage(ws, project, sessions[1], filter)
        .await
        .unwrap();
    assert_eq!(foreign.call_count, 0);
}

#[tokio::test]
async fn operations_root_drilldowns_reach_every_users_sessions_and_users_stay_owned() {
    // The dashboard counts every user's sessions; root's drilldowns must reach
    // them (#1867), while a user still sees only their own and shared ones.
    let (_tmp, store, wiki, ws, project, shared) = fixture().await;
    let mut users = Vec::new();
    for name in ["alice", "bob"] {
        let id = store
            .writer
            .create_human_user(
                NewUser {
                    username: name.into(),
                    name: None,
                    email: None,
                },
                UserRole::User,
                None,
                false,
            )
            .await
            .unwrap();
        let sid = SessionId::new();
        store
            .writer
            .begin_session(NewSession {
                id: sid,
                workspace_id: ws,
                project_id: project,
                agent_kind: AgentKind::Codex,
                cwd: None,
                actor_user: Some(ai_memory_core::IdentityKey::User(name.into()).storage_key()),
                occurred_at: None,
                origin: None,
                lineage: None,
            })
            .await
            .unwrap();
        store.writer.end_session(sid, None).await.unwrap();
        users.push((name, id, sid));
    }
    let (_, alice, alice_session) = users[0];
    let (_, _, bob_session) = users[1];
    let as_alice = |uri: &str| {
        Request::builder()
            .uri(uri)
            .extension(AuthLevel::User)
            .extension(AuthorizedViewer(alice))
            .extension(ActorContext {
                user: Some("alice".into()),
                ..ActorContext::anonymous()
            })
            .body(Body::empty())
            .unwrap()
    };
    let as_root = |uri: &str| {
        Request::builder()
            .uri(uri)
            .extension(AuthLevel::Root)
            .extension(ActorContext {
                user: Some("admin".into()),
                ..ActorContext::anonymous()
            })
            .body(Body::empty())
            .unwrap()
    };
    let app = router(store.reader.clone(), wiki.clone());
    let api = api_router(store.reader.clone(), wiki);

    for uri in ["/w/team/app/agents/codex", "/w/team/app?tab=sessions"] {
        let user_view = text(app.clone().oneshot(as_alice(uri)).await.unwrap()).await;
        assert!(user_view.contains(&alice_session.to_string()), "{uri}");
        assert!(user_view.contains(&shared.to_string()), "{uri}");
        assert!(
            !user_view.contains(&bob_session.to_string()),
            "{uri}: foreign session"
        );
        let root_view = text(app.clone().oneshot(as_root(uri)).await.unwrap()).await;
        for sid in [alice_session, bob_session, shared] {
            assert!(
                root_view.contains(&sid.to_string()),
                "{uri}: root misses {sid}"
            );
        }
    }

    let bob_page = format!("/w/team/app/s/{bob_session}");
    assert_eq!(
        app.clone()
            .oneshot(as_alice(&bob_page))
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        app.oneshot(as_root(&bob_page)).await.unwrap().status(),
        StatusCode::OK
    );

    let list = "/workspaces/team/projects/app/sessions?include_open=true";
    let user_list = text(api.clone().oneshot(as_alice(list)).await.unwrap()).await;
    assert!(user_list.contains(&alice_session.to_string()));
    assert!(!user_list.contains(&bob_session.to_string()));
    let root_list = text(api.clone().oneshot(as_root(list)).await.unwrap()).await;
    assert!(root_list.contains(&bob_session.to_string()));
    let bob_observations =
        format!("/workspaces/team/projects/app/sessions/{bob_session}/observations");
    assert_eq!(
        api.clone()
            .oneshot(as_alice(&bob_observations))
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        api.oneshot(as_root(&bob_observations))
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
}

#[tokio::test]
async fn operations_legacy_login_requires_an_explicit_nonpersistent_write_token() {
    let (_tmp, store, wiki, _, _, _) = fixture().await;
    let app = router(store.reader.clone(), wiki);
    for legacy in [false, true] {
        let mut request = Request::builder().uri("/inbox?workspace=team&project=app");
        if legacy {
            request = request.extension(ai_memory_core::LegacyBrowserAuth);
        }
        let response = app
            .clone()
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let html = text(response).await;
        assert_eq!(html.contains("id=\"message-access-token\""), legacy);
        if legacy {
            let input = html
                .split("<input id=\"message-access-token\"")
                .nth(1)
                .unwrap()
                .split('>')
                .next()
                .unwrap();
            assert!(
                input.contains("type=\"password\"")
                    && input.contains("autocomplete=\"off\"")
                    && input.contains("required")
            );
            assert!(!input.contains("value=") && !input.contains("name="));
        }
    }
}

#[tokio::test]
async fn operations_response_search_and_pagination_cover_the_full_project_and_session() {
    use ai_memory_core::{TokenCallContext, TokenToolRef, TokenToolRelation};

    let (_tmp, store, wiki, _, _, sid) = fixture().await;
    let mut calls: Vec<TokenCall> = (0..57)
        .map(|n| TokenCall {
            context: None,
            call_id: format!("response-{n}"),
            input_tokens: if n == 56 { 1 } else { 1000 },
            output_tokens: 1,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            model: Some(if n == 56 {
                "unique-tiny-model".into()
            } else {
                "bulk-model".into()
            }),
        })
        .collect();
    // Capture accepts up to 64 characters for both labels, even when their
    // UTF-8 encodings exceed the length of the dashboard's text fields.
    let label = "工具".repeat(32);
    let encoded = crate::templates::encode_segment(&label);
    calls[0].model = Some(label.clone());
    calls[0].context = Some(TokenCallContext {
        tools: vec![TokenToolRef {
            id: "tool-1".into(),
            name: label,
            relation: TokenToolRelation::Requested,
            is_error: None,
        }],
        ..Default::default()
    });
    store.writer.upsert_token_calls(sid, calls).await.unwrap();
    let app = router(store.reader.clone(), wiki);
    for base in ["/w/team/app".into(), format!("/w/team/app/s/{sid}")] {
        for (query, count, contains) in [
            ("", 50, false),
            ("?calls_q=unique-tiny-model", 1, true),
            (&format!("?calls_model={encoded}"), 1, false),
            ("?calls_offset=50", 7, true),
            ("?calls_signal=signals", 0, false),
        ] {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .uri(format!("{base}{query}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            let status = response.status();
            let html = text(response).await;
            assert_eq!(status, StatusCode::OK, "{base}{query}: {html}");
            assert!(html.contains("Captured calls</span><strong>57</strong>"));
            assert_eq!(html.matches("<tr data-call-row").count(), count);
            let results = html
                .split("<div class=\"usage-results\">")
                .nth(1)
                .unwrap()
                .split("<p class=\"usage-note\">")
                .next()
                .unwrap();
            assert_eq!(results.contains("unique-tiny-model"), contains);
            if query.is_empty() {
                let filter = format!("calls_tool={encoded}");
                let link = results
                    .split("href=\"")
                    .filter_map(|part| part.split_once('"'))
                    .map(|(href, _)| href)
                    .find(|href| href.contains(&filter))
                    .expect("link to this tool");
                let link = link.replace("&#38;", "&").replace("&amp;", "&");
                let (href, _) = link.split_once('#').unwrap();
                let uri = format!("/{href}");
                let req = Request::builder().uri(uri).body(Body::empty()).unwrap();
                let filtered = app.clone().oneshot(req).await.unwrap();
                assert_eq!(filtered.status(), StatusCode::OK, "{base} tool link");
                assert_eq!(text(filtered).await.matches("<tr data-call-row").count(), 1);
            }
        }
        for query in [
            "?calls_sort=unknown",
            "?calls_signal=unknown",
            "?calls_agent=invalid",
            "?calls_session=not-uuid",
            &format!("?calls_tool={}", "a".repeat(129)),
            &format!("?calls_model={}", "a".repeat(129)),
            &format!("?calls_turn={encoded}"),
            "?calls_from=tomorrow",
            "?calls_from=2026-10-02&calls_until=2026-10-01",
        ] {
            assert_eq!(
                app.clone()
                    .oneshot(
                        Request::builder()
                            .uri(format!("{base}{query}"))
                            .body(Body::empty())
                            .unwrap()
                    )
                    .await
                    .unwrap()
                    .status(),
                StatusCode::BAD_REQUEST
            );
        }
    }
}

fn edit(id: &str, action: &str) -> axum::http::request::Builder {
    Request::builder()
        .method("POST")
        .uri(format!("/messages/{id}/{action}"))
        .header("content-type", "application/json")
        .header("x-ai-memory-ui", "1")
}

fn codex_claim(
    ws: ai_memory_core::WorkspaceId,
    project: ai_memory_core::ProjectId,
) -> ai_memory_core::MessageClaim {
    ai_memory_core::MessageClaim {
        workspace_id: ws,
        project_id: project,
        claiming_agent: AgentKind::Codex,
        claiming_session: None,
        claiming_environment: None,
        claiming_user: None,
    }
}

async fn queue_message(app: &axum::Router) -> String {
    let response = app
        .clone()
        .oneshot(send().body(Body::from(body().to_string())).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    let created: Value = serde_json::from_str(&text(response).await).unwrap();
    created["message_id"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn inbox_counts_all_held_messages_beyond_the_history_limit() {
    let (_tmp, store, wiki, ws, project, _) = fixture().await;
    store
        .writer
        .get_or_create_project(ws, "other", None)
        .await
        .unwrap();
    let app = router(store.reader.clone(), wiki);
    for _ in 0..101 {
        let id = queue_message(&app).await.parse().unwrap();
        store
            .writer
            .begin_message_edit(ws, project, id)
            .await
            .unwrap()
            .unwrap();
    }
    queue_message(&app).await;

    for (name, expected) in [("app", true), ("other", false)] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!(
                        "/inbox?workspace=team&project={name}&state=pending"
                    ))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let page = text(response).await;
        assert_eq!(page.contains("held for editing"), expected, "{name}");
        if expected {
            assert!(page.contains("101 held for editing"));
        }
    }
    assert_eq!(
        store
            .reader
            .pending_message_count(ws, project)
            .await
            .unwrap(),
        1
    );
}

#[tokio::test]
async fn operations_edit_holds_a_queued_message_until_it_is_saved_or_discarded() {
    let (_tmp, store, wiki, ws, project, _) = fixture().await;
    let app = router(store.reader.clone(), wiki);
    let scope = json!({"workspace": "team", "project": "app"});
    let id = queue_message(&app).await;

    let held = app
        .clone()
        .oneshot(
            edit(&id, "edit")
                .body(Body::from(scope.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(held.status(), StatusCode::OK);
    let held: Value = serde_json::from_str(&text(held).await).unwrap();
    assert_eq!(held["state"], "editing");
    assert_eq!(held["body"], "Please inspect the large context.");
    assert_eq!(
        store
            .reader
            .pending_message_count(ws, project)
            .await
            .unwrap(),
        0,
        "a held message leaves the queue"
    );
    assert!(
        store
            .writer
            .pop_message(codex_claim(ws, project), None)
            .await
            .unwrap()
            .is_none()
    );

    let page = text(
        app.clone()
            .oneshot(
                Request::builder()
                    .uri("/inbox?workspace=team&project=app")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert!(page.contains("1 held for editing"), "{page}");
    let held_rows = text(
        app.clone()
            .oneshot(
                Request::builder()
                    .uri("/inbox?workspace=team&project=app&state=editing")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert!(held_rows.contains("data-message-action=\"resume\""));
    assert!(held_rows.contains("data-message-action=\"release\""));
    assert!(!held_rows.contains("data-message-action=\"begin\""));

    let mut edited = scope.clone();
    edited["subject"] = json!("Updated subject");
    edited["body"] = json!("Updated request body.");
    let saved = app
        .clone()
        .oneshot(
            edit(&id, "save")
                .body(Body::from(edited.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(saved.status(), StatusCode::OK);
    assert_eq!(
        store
            .reader
            .pending_message_count(ws, project)
            .await
            .unwrap(),
        1
    );
    let popped = store
        .writer
        .pop_message(codex_claim(ws, project), None)
        .await
        .unwrap()
        .expect("the saved message is back in the queue");
    assert_eq!(popped.body, "Updated request body.");
    assert_eq!(popped.subject.as_deref(), Some("Updated subject"));

    let second = queue_message(&app).await;
    for action in ["edit", "release"] {
        let response = app
            .clone()
            .oneshot(
                edit(&second, action)
                    .body(Body::from(scope.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{action}");
    }
    let back = store
        .writer
        .pop_message(codex_claim(ws, project), None)
        .await
        .unwrap()
        .expect("a discarded edit returns the message to the queue");
    assert_eq!(back.body, "Please inspect the large context.");
}

#[tokio::test]
async fn operations_edit_refuses_foreign_collected_and_malformed_requests() {
    let (_tmp, store, wiki, ws, project, _) = fixture().await;
    store
        .writer
        .get_or_create_project(ws, "other", None)
        .await
        .unwrap();
    let app = router(store.reader.clone(), wiki);
    let scope = json!({"workspace": "team", "project": "app"});
    let id = queue_message(&app).await;
    let status = |request: Request<Body>| {
        let app = app.clone();
        async move { app.oneshot(request).await.unwrap().status() }
    };

    assert_eq!(
        status(
            Request::builder()
                .method("POST")
                .uri(format!("/messages/{id}/edit"))
                .header("content-type", "application/json")
                .body(Body::from(scope.to_string()))
                .unwrap()
        )
        .await,
        StatusCode::FORBIDDEN,
        "the UI header is required"
    );
    assert_eq!(
        status(
            edit(&id, "edit")
                .header("origin", "https://elsewhere.example")
                .header("host", "localhost")
                .body(Body::from(scope.to_string()))
                .unwrap()
        )
        .await,
        StatusCode::FORBIDDEN,
        "a cross-origin edit is refused"
    );
    assert_eq!(
        status(
            edit("not-a-message-id", "edit")
                .body(Body::from(scope.to_string()))
                .unwrap()
        )
        .await,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        status(
            edit(&ai_memory_core::MessageId::new().to_string(), "edit")
                .body(Body::from(scope.to_string()))
                .unwrap()
        )
        .await,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        status(
            edit(&id, "edit")
                .body(Body::from(
                    json!({"workspace": "team", "project": "other"}).to_string()
                ))
                .unwrap()
        )
        .await,
        StatusCode::NOT_FOUND,
        "a message cannot be held through another project's mailbox"
    );
    assert_eq!(
        store
            .reader
            .pending_message_count(ws, project)
            .await
            .unwrap(),
        1,
        "the refused requests left the message queued"
    );

    // Saving or releasing a message nobody is editing changes nothing.
    for action in ["save", "release"] {
        let mut payload = scope.clone();
        payload["body"] = json!("replacement");
        assert_eq!(
            status(
                edit(&id, action)
                    .body(Body::from(payload.to_string()))
                    .unwrap()
            )
            .await,
            StatusCode::CONFLICT,
            "{action}"
        );
    }
    assert_eq!(
        status(
            edit(&id, "edit")
                .body(Body::from(scope.to_string()))
                .unwrap()
        )
        .await,
        StatusCode::OK,
        "the owning mailbox can hold the same message"
    );
    assert_eq!(
        status(
            edit(&id, "save")
                .body(Body::from(
                    json!({"workspace": "team", "project": "app", "body": "  "}).to_string()
                ))
                .unwrap()
        )
        .await,
        StatusCode::BAD_REQUEST,
        "an empty message cannot be saved"
    );
    assert_eq!(
        status(
            edit(&id, "release")
                .body(Body::from(scope.to_string()))
                .unwrap()
        )
        .await,
        StatusCode::OK
    );

    // Collected mail is final.
    store
        .writer
        .pop_message(codex_claim(ws, project), Some(id.parse().unwrap()))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        status(
            edit(&id, "edit")
                .body(Body::from(scope.to_string()))
                .unwrap()
        )
        .await,
        StatusCode::CONFLICT
    );
}

#[tokio::test]
async fn operations_edit_needs_write_access_to_the_sender_project_too() {
    let (_tmp, store, wiki, ws, source, _) = fixture().await;
    let dest = store
        .writer
        .get_or_create_project(ws, "dest", None)
        .await
        .unwrap();
    for project in [source, dest] {
        store
            .writer
            .set_access_mode(project, ai_memory_store::AccessMode::Restricted)
            .await
            .unwrap();
    }
    let user = store
        .writer
        .create_human_user(
            NewUser {
                username: "alice".into(),
                name: None,
                email: None,
            },
            UserRole::User,
            None,
            false,
        )
        .await
        .unwrap();
    store
        .writer
        .grant_memory(user, dest, GrantLevel::Write, None)
        .await
        .unwrap();
    store
        .writer
        .grant_memory(user, source, GrantLevel::Read, None)
        .await
        .unwrap();
    let id = store
        .writer
        .insert_message(sanitized(ai_memory_core::NewAgentMessage {
            from_workspace_id: ws,
            from_project_id: source,
            from_agent: AgentKind::Other,
            from_session_id: None,
            from_owner_user: None,
            to_workspace_id: ws,
            to_project_id: dest,
            to_agent: Some(AgentKind::Codex),
            to_session: None,
            subject: Some("from the source project".into()),
            body: "do the thing".into(),
            nature: ai_memory_core::MessageNature::Unknown,
            intent: None,
            to_environment: None,
            evidence: None,
            expires_at: None,
            broadcast: false,
        }))
        .await
        .unwrap()
        .to_string();
    let app = router(store.reader.clone(), wiki);
    let scope = json!({"workspace": "team", "project": "dest"});
    let as_user = |action: &str| {
        let mut payload = scope.clone();
        payload["subject"] = json!("Edited subject");
        payload["body"] = json!("Edited request.");
        edit(&id, action)
            .extension(AuthLevel::User)
            .extension(AuthorizedViewer(user))
            .body(Body::from(payload.to_string()))
            .unwrap()
    };

    for action in ["edit", "save", "release"] {
        let anonymous = edit(&id, action)
            .extension(AuthLevel::Anonymous)
            .body(Body::from(scope.to_string()))
            .unwrap();
        assert_eq!(
            app.clone().oneshot(anonymous).await.unwrap().status(),
            StatusCode::UNAUTHORIZED,
            "{action}: an anonymous caller cannot edit a human operator's mail"
        );
    }
    for action in ["edit", "save", "release"] {
        let response = app.clone().oneshot(as_user(action)).await.unwrap();
        assert_eq!(
            response.status(),
            StatusCode::FORBIDDEN,
            "{action}: mailbox write access cannot rewrite a sender with only read access"
        );
        // The up-front scope check refuses it; the writer's re-check is only
        // the backstop. Every backstop answer (edit/release and save word it
        // differently) says "Check project access"; no up-front refusal does.
        let body = text(response).await;
        assert!(!body.contains("Check project access"), "{action}: {body}");
    }
    assert_eq!(
        store.reader.pending_message_count(ws, dest).await.unwrap(),
        1
    );
    store
        .writer
        .grant_memory(user, source, GrantLevel::Write, None)
        .await
        .unwrap();
    store
        .writer
        .grant_memory(user, dest, GrantLevel::Read, None)
        .await
        .unwrap();
    for action in ["edit", "save", "release"] {
        let response = app.clone().oneshot(as_user(action)).await.unwrap();
        assert_eq!(
            response.status(),
            StatusCode::FORBIDDEN,
            "{action}: sender write access cannot rewrite a read-only mailbox"
        );
        // The up-front scope check refuses it; the writer's re-check is only
        // the backstop. Every backstop answer (edit/release and save word it
        // differently) says "Check project access"; no up-front refusal does.
        let body = text(response).await;
        assert!(!body.contains("Check project access"), "{action}: {body}");
    }
    assert_eq!(
        store.reader.pending_message_count(ws, dest).await.unwrap(),
        1
    );
    store
        .writer
        .grant_memory(user, dest, GrantLevel::Write, None)
        .await
        .unwrap();
    assert_eq!(
        app.clone().oneshot(as_user("edit")).await.unwrap().status(),
        StatusCode::OK
    );
    assert_eq!(
        store.reader.pending_message_count(ws, dest).await.unwrap(),
        0
    );

    // Recheck authorization on a held message: a grant may change after Edit.
    for restricted in [source, dest] {
        store
            .writer
            .grant_memory(user, restricted, GrantLevel::Read, None)
            .await
            .unwrap();
        for action in ["save", "release"] {
            assert_eq!(
                app.clone().oneshot(as_user(action)).await.unwrap().status(),
                StatusCode::FORBIDDEN,
                "{action}: losing either write grant must keep the message held"
            );
        }
        assert_eq!(
            store.reader.pending_message_count(ws, dest).await.unwrap(),
            0
        );
        store
            .writer
            .grant_memory(user, restricted, GrantLevel::Write, None)
            .await
            .unwrap();
    }
    assert_eq!(
        app.clone().oneshot(as_user("save")).await.unwrap().status(),
        StatusCode::OK
    );
    assert_eq!(
        store.reader.pending_message_count(ws, dest).await.unwrap(),
        1
    );
    assert_eq!(
        app.clone().oneshot(as_user("edit")).await.unwrap().status(),
        StatusCode::OK
    );
    assert_eq!(
        app.oneshot(
            edit(&id, "release")
                .extension(AuthLevel::Root)
                .body(Body::from(scope.to_string()))
                .unwrap()
        )
        .await
        .unwrap()
        .status(),
        StatusCode::OK,
        "root can release a held message"
    );
    let popped = store
        .writer
        .pop_message(codex_claim(ws, dest), Some(id.parse().unwrap()))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(popped.body, "Edited request.");
}

fn as_proxy(builder: axum::http::request::Builder, payload: &Value) -> Request<Body> {
    builder
        .extension(AuthLevel::User)
        .extension(ActorContext {
            user: Some("carol-proxied".into()),
            ..ActorContext::default()
        })
        .body(Body::from(payload.to_string()))
        .unwrap()
}

async fn add_operator(store: &Store, username: &str) -> ai_memory_core::UserId {
    store
        .writer
        .create_human_user(
            NewUser {
                username: username.into(),
                name: None,
                email: None,
            },
            UserRole::User,
            None,
            false,
        )
        .await
        .unwrap()
}

/// #3060: a trusted-proxy user (`AuthLevel::User` without a database user,
/// `ScopeCaller::ProxyUser`) can compose, hold, rewrite and release mail on an
/// ordinary project from the browser, as it can through `/messages/send`.
#[tokio::test]
async fn operations_edit_admits_a_trusted_proxy_user_on_an_open_project() {
    let (_tmp, store, wiki, ws, project, _) = fixture().await;
    add_operator(&store, "alice").await;
    let app = router(store.reader.clone(), wiki);

    let sent = app
        .clone()
        .oneshot(as_proxy(send(), &body()))
        .await
        .unwrap();
    assert_eq!(sent.status(), StatusCode::CREATED);
    let sent: Value = serde_json::from_str(&text(sent).await).unwrap();
    let id = sent["message_id"].as_str().unwrap().to_owned();
    let scope = json!({"workspace": "team", "project": "app"});
    let mut edited = scope.clone();
    edited["subject"] = json!("Proxy subject");
    edited["body"] = json!("Proxy request.");
    for (action, payload) in [
        ("edit", &scope),
        ("save", &edited),
        ("edit", &scope),
        ("release", &scope),
    ] {
        assert_eq!(
            app.clone()
                .oneshot(as_proxy(edit(&id, action), payload))
                .await
                .unwrap()
                .status(),
            StatusCode::OK,
            "{action}"
        );
    }
    let popped = store
        .writer
        .pop_message(codex_claim(ws, project), Some(id.parse().unwrap()))
        .await
        .unwrap()
        .expect("the released message is back in the queue");
    assert_eq!(popped.body, "Proxy request.");
    assert_eq!(popped.subject.as_deref(), Some("Proxy subject"));
}

type Coordinate = (ai_memory_core::WorkspaceId, ai_memory_core::ProjectId);

async fn insert_mail(store: &Store, from: Coordinate, to: Coordinate) -> String {
    store
        .writer
        .insert_message(sanitized(ai_memory_core::NewAgentMessage {
            from_workspace_id: from.0,
            from_project_id: from.1,
            from_agent: AgentKind::Other,
            from_session_id: None,
            from_owner_user: None,
            to_workspace_id: to.0,
            to_project_id: to.1,
            to_agent: Some(AgentKind::Codex),
            to_session: None,
            to_environment: None,
            subject: Some("queued".into()),
            body: "do the thing".into(),
            nature: ai_memory_core::MessageNature::Unknown,
            evidence: None,
            intent: None,
            expires_at: None,
            broadcast: false,
        }))
        .await
        .unwrap()
        .to_string()
}

/// #3060: admitting a trusted-proxy user to browser mailbox writes must not
/// make it unrestricted. It stays out of private profiles, mail sent from
/// one, and the reserved workspace profile, while a database user still needs
/// a grant on a restricted project and an anonymous caller still signs in.
#[tokio::test]
async fn operations_edit_keeps_a_trusted_proxy_user_out_of_private_and_reserved_scopes() {
    use ai_memory_core::profile::{
        EffectiveProfileShare, WORKSPACE_PROFILE_PROJECT, user_profile_project,
    };

    let (_tmp, store, wiki, ws, project, _) = fixture().await;
    let alice = add_operator(&store, "alice").await;
    let locked = store
        .writer
        .get_or_create_project(ws, "locked", None)
        .await
        .unwrap();
    store
        .writer
        .set_access_mode(locked, ai_memory_store::AccessMode::Restricted)
        .await
        .unwrap();
    let alice_profile = ai_memory_store::create_profile_scope(
        &store.reader,
        &store.writer,
        EffectiveProfileShare::User,
        ws,
        Some(alice),
    )
    .await
    .unwrap();
    let alice_profile = (alice_profile.workspace_id, alice_profile.project_id);
    let ws_profile = store
        .writer
        .get_or_create_project(ws, WORKSPACE_PROFILE_PROJECT, None)
        .await
        .unwrap();
    let app = router(store.reader.clone(), wiki);
    let status = |request: Request<Body>| {
        let app = app.clone();
        async move { app.oneshot(request).await.unwrap().status() }
    };
    let as_alice = |id: &str, action: &str, payload: &Value| {
        edit(id, action)
            .extension(AuthLevel::User)
            .extension(AuthorizedViewer(alice))
            .body(Body::from(payload.to_string()))
            .unwrap()
    };

    let scope = json!({"workspace": "team", "project": "app"});
    let open_mail = insert_mail(&store, (ws, project), (ws, project)).await;
    for action in ["edit", "save", "release"] {
        assert_eq!(
            status(
                edit(&open_mail, action)
                    .body(Body::from(scope.to_string()))
                    .unwrap()
            )
            .await,
            StatusCode::UNAUTHORIZED,
            "{action}: an anonymous caller must sign in"
        );
    }

    let locked_mail = insert_mail(&store, (ws, locked), (ws, locked)).await;
    let locked_scope = json!({"workspace": "team", "project": "locked"});
    assert_eq!(
        status(as_alice(&locked_mail, "edit", &locked_scope)).await,
        StatusCode::FORBIDDEN,
        "a database user without a grant cannot hold restricted mail"
    );
    store
        .writer
        .grant_memory(alice, locked, GrantLevel::Write, None)
        .await
        .unwrap();
    assert_eq!(
        status(as_alice(&locked_mail, "edit", &locked_scope)).await,
        StatusCode::OK,
        "a write grant admits the same database user"
    );

    let profile_scope = json!({"workspace": "default", "project": user_profile_project(alice)});
    let ws_profile_scope = json!({"workspace": "team", "project": WORKSPACE_PROFILE_PROJECT});
    let into_profile = insert_mail(&store, alice_profile, alice_profile).await;
    let from_profile = insert_mail(&store, alice_profile, (ws, project)).await;
    let into_ws_profile = insert_mail(&store, (ws, ws_profile), (ws, ws_profile)).await;
    for (case, id, payload) in [
        ("a private profile mailbox", &into_profile, &profile_scope),
        ("mail sent from a private profile", &from_profile, &scope),
        (
            "the reserved workspace profile",
            &into_ws_profile,
            &ws_profile_scope,
        ),
    ] {
        for action in ["edit", "save", "release"] {
            assert_eq!(
                status(as_proxy(edit(id, action), payload)).await,
                StatusCode::FORBIDDEN,
                "{action}: a proxy user cannot touch {case}"
            );
        }
    }
    for ((mailbox_ws, mailbox), pending) in [
        (alice_profile, 1),
        ((ws, project), 2),
        ((ws, ws_profile), 1),
    ] {
        assert_eq!(
            store
                .reader
                .pending_message_count(mailbox_ws, mailbox)
                .await
                .unwrap(),
            pending,
            "the refused requests left the mail queued"
        );
    }

    assert_eq!(
        status(as_proxy(edit(&open_mail, "edit"), &scope)).await,
        StatusCode::OK,
        "the same proxy user can still hold mail on the open project"
    );
    assert_eq!(
        status(as_alice(&into_profile, "edit", &profile_scope)).await,
        StatusCode::OK,
        "the profile's owner can hold mail in it"
    );

    // The composer shares the gate: a proxy user cannot send from or into a
    // private profile either, while the open project stays reachable.
    let profile_project = user_profile_project(alice);
    let mut from_private = body();
    from_private["from_workspace"] = json!("default");
    from_private["from_project"] = json!(profile_project);
    let mut into_private = body();
    into_private["to_workspace"] = json!("default");
    into_private["to_project"] = json!(profile_project);
    for (case, payload) in [
        ("from a private profile", &from_private),
        ("into a private profile", &into_private),
    ] {
        assert_eq!(
            status(as_proxy(send(), payload)).await,
            StatusCode::FORBIDDEN,
            "a proxy user cannot compose {case}"
        );
    }
    assert_eq!(
        status(as_proxy(send(), &body())).await,
        StatusCode::CREATED,
        "the same proxy user can compose on the open project"
    );

    // Root keeps its unrestricted mailbox access on a restricted project it
    // holds no grant for.
    let root_locked = insert_mail(&store, (ws, locked), (ws, locked)).await;
    assert_eq!(
        status(
            edit(&root_locked, "edit")
                .extension(AuthLevel::Root)
                .body(Body::from(locked_scope.to_string()))
                .unwrap()
        )
        .await,
        StatusCode::OK,
        "root holds restricted mail without a grant"
    );
}

#[tokio::test]
async fn operations_inbox_and_outbox_tabs_keep_their_default_state_until_filtered() {
    let (_tmp, store, wiki, ws, project, sid) = fixture().await;
    let app = router(store.reader.clone(), wiki);

    let send_subject = |subject: &str| {
        let mut payload = body();
        payload["subject"] = json!(subject);
        let req = send().body(Body::from(payload.to_string())).unwrap();
        let app = app.clone();
        async move {
            let response = app.oneshot(req).await.unwrap();
            assert_eq!(response.status(), StatusCode::CREATED);
            let created: Value = serde_json::from_str(&text(response).await).unwrap();
            created["message_id"]
                .as_str()
                .unwrap()
                .parse::<ai_memory_core::MessageId>()
                .unwrap()
        }
    };

    let _pending_id = send_subject("Pending mailbox item").await;
    let claimed_id = send_subject("Claimed mailbox item").await;
    store
        .writer
        .pop_message(
            ai_memory_core::MessageClaim {
                workspace_id: ws,
                project_id: project,
                claiming_agent: AgentKind::Codex,
                claiming_session: Some(sid),
                claiming_user: None,
                claiming_environment: None,
            },
            Some(claimed_id),
        )
        .await
        .unwrap()
        .expect("claimed message");

    let tab_href = |html: &str, label: &str| -> String {
        let nav = html
            .split("<nav class=\"segmented-tabs\"")
            .nth(1)
            .unwrap()
            .split("</nav>")
            .next()
            .unwrap();
        let before_label = nav.split(&format!(">{label}</a>")).next().unwrap();
        before_label
            .rsplit("href=\"")
            .next()
            .unwrap()
            .split('"')
            .next()
            .unwrap()
            .replace("&amp;", "&")
    };
    let fetch = |uri: &str| {
        let app = app.clone();
        let uri = uri.to_owned();
        async move {
            let response = app
                .oneshot(Request::builder().uri(&uri).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK, "{uri}");
            text(response).await
        }
    };

    // Unfiltered inbox shows pending only and links to unfiltered outbox.
    let inbox_html = fetch("/inbox?workspace=team&project=app").await;
    assert!(inbox_html.contains("Pending mailbox item"));
    assert!(!inbox_html.contains("Claimed mailbox item"));
    let outbox_href = tab_href(&inbox_html, "Sent");
    assert!(!outbox_href.contains("state="), "{outbox_href}");
    assert!(outbox_href.contains("box=outbox"), "{outbox_href}");

    // Following the Sent tab shows both claimed and pending sent messages,
    // and links back to unfiltered inbox without `&state=`.
    let outbox_html = fetch(&format!("/{outbox_href}")).await;
    assert!(outbox_html.contains("Pending mailbox item"));
    assert!(outbox_html.contains("Claimed mailbox item"));
    let inbox_href = tab_href(&outbox_html, "Received");
    assert!(!inbox_href.contains("state="), "{inbox_href}");

    // Following the Received tab back restores the pending-only default.
    let back_inbox_html = fetch(&format!("/{inbox_href}")).await;
    assert!(back_inbox_html.contains("Pending mailbox item"));
    assert!(!back_inbox_html.contains("Claimed mailbox item"));

    // Explicit `?state=claimed` stays sticky on both tabs.
    let claimed_html = fetch("/inbox?workspace=team&project=app&state=claimed").await;
    assert!(!claimed_html.contains("Pending mailbox item"));
    assert!(claimed_html.contains("Claimed mailbox item"));
    assert!(tab_href(&claimed_html, "Received").contains("&state=claimed"));
    assert!(tab_href(&claimed_html, "Sent").contains("&state=claimed"));

    // Explicit `?state=` (all states) stays sticky on both tabs.
    let all_html = fetch("/inbox?workspace=team&project=app&state=").await;
    assert!(all_html.contains("Pending mailbox item"));
    assert!(all_html.contains("Claimed mailbox item"));
    assert!(tab_href(&all_html, "Received").ends_with("&state="));
    assert!(tab_href(&all_html, "Sent").ends_with("&state="));
}

/// Seal a handoff or message as the writer requires, with the built-in rules.
fn sanitized<T: ai_memory_core::Scrub>(value: T) -> ai_memory_core::Sanitized<T> {
    ai_memory_core::Sanitized::new(value, &ai_memory_core::Sanitizer::builtin())
}
