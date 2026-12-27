//! Every credential format of the shared sanitizer vectors, sent the way a
//! harness sends it (#3279). The vectors prove the rules on a bare string;
//! this proves nothing between `/hook` and the database goes around them: a
//! prompt, a result stored as the text it printed, and a result stored as
//! compact JSON, where the same text arrives with its quotes and line breaks
//! escaped once more. The session page built at the end is checked too, and
//! so is every other table.

use ai_memory_core::{ObservationKind, SessionId};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use tempfile::TempDir;
use tower::ServiceExt;

use crate::router::tests::{make_state, wait_for_kinds};
use crate::router::{HookState, hook_router};

/// `(text to send, the part that must not be stored)`.
fn vectors() -> Vec<(String, String)> {
    let shared: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../tests/fixtures/sanitizer_vectors.json"
    ))
    .unwrap();
    let mut out = Vec::new();
    for credential in shared["credentials"].as_array().unwrap() {
        // Split in the fixture so secret scanners do not flag it.
        let value: String = match credential {
            serde_json::Value::Array(parts) => parts.iter().filter_map(|p| p.as_str()).collect(),
            other => other.as_str().unwrap().to_owned(),
        };
        out.push((format!("use {value} to deploy"), value));
    }
    for field in shared["credential_fields"].as_array().unwrap() {
        out.push((
            field["input"].as_str().unwrap().to_owned(),
            field["secret"].as_str().unwrap().to_owned(),
        ));
    }
    assert!(out.len() > 90, "the fixture moved: {} vectors", out.len());
    out
}

async fn post(state: &HookState, event: &str, agent: &str, body: serde_json::Value) {
    let request = Request::builder()
        .method("POST")
        .uri(format!(
            "/hook?event={event}&agent={agent}&cwd=/repo&workspace=default&project=scratch"
        ))
        .header("content-type", "application/json")
        .body(Body::from(serde_json::to_vec(&body).unwrap()))
        .unwrap();
    let status = hook_router(state.clone())
        .oneshot(request)
        .await
        .unwrap()
        .status();
    assert_eq!(status, StatusCode::ACCEPTED, "{event}");
}

/// Every value of every table, rendered as text, with where it was.
fn every_stored_value(db: &std::path::Path) -> Vec<(String, String)> {
    let conn = rusqlite::Connection::open(db).unwrap();
    let tables: Vec<String> = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let mut out = Vec::new();
    for table in tables {
        let mut stmt = conn.prepare(&format!("SELECT * FROM \"{table}\"")).unwrap();
        let columns: Vec<String> = stmt.column_names().map(str::to_owned).collect();
        let mut rows = stmt.query([]).unwrap();
        while let Some(row) = rows.next().unwrap() {
            for (i, column) in columns.iter().enumerate() {
                let text = match row.get_ref(i).unwrap() {
                    rusqlite::types::ValueRef::Text(bytes)
                    | rusqlite::types::ValueRef::Blob(bytes) => {
                        String::from_utf8_lossy(bytes).into_owned()
                    }
                    _ => continue,
                };
                out.push((format!("{table}.{column}"), text));
            }
        }
    }
    out
}

#[derive(Clone, Copy, Debug)]
enum Carrier {
    Prompt,
    /// Claude Code's Bash result, stored as the text it printed.
    PrintedResult,
    /// Command Code's same object, stored as compact JSON.
    JsonResult,
}

/// Vectors stored as they came when the result is kept as JSON, which escapes
/// them once more. The first three already carry an escape, and the rules look
/// through one layer only. In the others a control character touches the
/// credential: it reaches the sanitizer as the text `\u001b` or `\u0007`, so
/// the control strip (#3346) never sees it. Listed so that the gap cannot grow
/// unseen; drop an entry when the sanitizer learns to look through it.
const NOT_FOUND_IN_JSON: [&str; 9] = [
    r"Bearer ABCDEFGHIJ\u200bBearer",
    r#"curl --user \"admin:"#,
    // #3351's `.netrc` printed inside a JSON result: kept as JSON, its `\n`
    // escapes are escaped a second time.
    r#"{"stdout": "machine git.example.com\n  login ci"#,
    "deploy\u{1b}[0mAKIA",
    "id\u{7}AKIA",
    "cfg\u{1b}[1mDB_PASS=",
    "\u{1b}[1;2AKIA",
    "AKIAFAKE\u{1b}FAKE",
    // #3351's `.netrc` `default` entry after an escape.
    "word\u{1b}[0mdefault login",
];

/// Send every vector in one session, end it, and read back everything stored.
async fn nothing_leaks_through(carrier: Carrier) {
    let tmp = TempDir::new().unwrap();
    let state = make_state(&tmp).await;
    let sid = SessionId::new();
    let agent = match carrier {
        Carrier::JsonResult => "command-code",
        Carrier::Prompt | Carrier::PrintedResult => "claude-code",
    };
    let mut vectors = vectors();
    if matches!(carrier, Carrier::JsonResult) {
        let all = vectors.len();
        vectors.retain(|(text, _)| !NOT_FOUND_IN_JSON.iter().any(|gap| text.contains(gap)));
        assert_eq!(all - vectors.len(), NOT_FOUND_IN_JSON.len());
    }
    for (n, (text, _)) in vectors.iter().enumerate() {
        let base = serde_json::json!({ "session_id": sid.to_string(), "cwd": "/repo" });
        let (event, extra) = match carrier {
            Carrier::Prompt => (
                "user-prompt-submit",
                serde_json::json!({ "prompt": format!("vector {n}: {text}") }),
            ),
            Carrier::PrintedResult | Carrier::JsonResult => (
                "post-tool-use",
                serde_json::json!({
                    "tool_name": "Bash",
                    "tool_input": { "command": format!("print vector {n}") },
                    "tool_response": { "stdout": text, "stderr": "", "interrupted": false },
                    "tool_use_id": format!("toolu_{n}"),
                }),
            ),
        };
        let mut body = base;
        for (key, value) in extra.as_object().unwrap() {
            body[key] = value.clone();
        }
        post(&state, event, agent, body).await;
    }
    let kind = match carrier {
        Carrier::Prompt => ObservationKind::UserPrompt,
        _ => ObservationKind::PostToolUse,
    };
    // Hooks are stored in the background, in any order: the session must not
    // end, nor be read, before the last vector is in.
    for _ in 0..300 {
        let stored = state.reader.observations_for_session(sid).await.unwrap();
        if stored.iter().filter(|o| o.kind == kind).count() >= vectors.len() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    post(
        &state,
        "session-end",
        agent,
        serde_json::json!({ "session_id": sid.to_string(), "cwd": "/repo" }),
    )
    .await;
    let stored = wait_for_kinds(&state, &sid.to_string(), &[ObservationKind::SessionEnd]).await;
    let bodies: Vec<&str> = stored
        .iter()
        .filter(|o| o.kind == kind)
        .map(|o| o.body.as_str())
        .collect();
    assert_eq!(bodies.len(), vectors.len(), "control: every vector landed");
    let unmarked: Vec<&&str> = bodies
        .iter()
        .filter(|body| !body.contains("[REDACTED:"))
        .collect();
    assert!(
        unmarked.is_empty(),
        "{carrier:?}: stored without a redaction: {unmarked:#?}"
    );

    let mut page = None;
    for _ in 0..300 {
        page = every_stored_value(&tmp.path().join("db/memory.sqlite"))
            .into_iter()
            .find(|(at, text)| at == "pages.path" && text.starts_with("sessions/"));
        if page.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(page.is_some(), "control: the session page was built");
    let values = every_stored_value(&tmp.path().join("db/memory.sqlite"));
    let leaks: Vec<String> = vectors
        .iter()
        .enumerate()
        .filter_map(|(n, (text, secret))| {
            // A result stored as JSON holds the secret escaped, if at all.
            let escaped = serde_json::to_string(secret).unwrap();
            let escaped = escaped.trim_matches('"');
            let holds = |value: &str| value.contains(secret.as_str()) || value.contains(escaped);
            // A secret that another vector keeps as plain text (`tail`) is
            // looked for in this vector's own observation only.
            let shared = vectors
                .iter()
                .any(|(other, _)| other != text && other.contains(secret.as_str()));
            if shared {
                let own = match carrier {
                    Carrier::Prompt => format!("vector {n}: "),
                    _ => format!("tool_call_id: toolu_{n}\n"),
                };
                let body = bodies.iter().find(|body| body.contains(&own));
                assert!(body.is_some(), "control: vector {n} was stored");
                return body
                    .filter(|body| holds(body))
                    .map(|_| format!("observations.body: {text}"));
            }
            values
                .iter()
                .find(|(_, value)| holds(value))
                .map(|(at, _)| format!("{at}: {text}"))
        })
        .collect();
    assert!(leaks.is_empty(), "{carrier:?}: {leaks:#?}");
}

#[tokio::test]
async fn no_known_format_is_stored_from_a_prompt() {
    nothing_leaks_through(Carrier::Prompt).await;
}

#[tokio::test]
async fn no_known_format_is_stored_from_a_printed_tool_result() {
    nothing_leaks_through(Carrier::PrintedResult).await;
}

#[tokio::test]
async fn no_known_format_is_stored_from_a_tool_result_kept_as_json() {
    nothing_leaks_through(Carrier::JsonResult).await;
}
