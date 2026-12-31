//! Managed continuity between harnesses, end to end.
//!
//! Each fake harness writes the store its real counterpart keeps and fires the
//! shipped native hook, so the binary, the server and the workstream ledger are
//! the real ones. Unix-only: the fake harnesses are shebang scripts.

#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

use serde_json::{Value, json};

use crate::e2e_support::{ServerGuard, hermetic, start_serve};

const BIN: &str = env!("CARGO_BIN_EXE_ai-memory");
const TOKEN: &str = "managed-continuity-local-test-token";
const FIRST: &str = "a0d5ac62-2501-4780-b783-76d159c56cb3";
const SECOND: &str = "9576275f-7c4e-4709-b372-22d1ad2a0af8";
const THIRD: &str = "e1b0c1de-3f0c-4c55-8b61-0f2f5f3f9c42";
const NESTED: &str = "5b0c8f0e-6a3f-4f0e-9d53-2f1f0c1d7a11";
/// Older than any launch, so these lines never open a conversation.
const PAST_MS: i64 = 1_780_000_000_000;

struct Fixture {
    _server: ServerGuard,
    root: PathBuf,
    base: String,
    // Last field: drops after the server has stopped using the tree.
    _guard: tempfile::TempDir,
}

fn command(root: &Path) -> Command {
    let mut cmd = hermetic(BIN);
    let path = std::env::join_paths(std::iter::once(root.join("bin")).chain(
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
    ))
    .unwrap();
    cmd.env("HOME", root.join("home"))
        .env("AI_MEMORY_HOME", root.join("home"))
        .env("AI_MEMORY_DATA_DIR", root.join("data"))
        .env("AI_MEMORY_AUTH_TOKEN", TOKEN)
        .env("AI_MEMORY_EMBEDDING_PROVIDER", "none")
        .env("AI_MEMORY_BACKFILL_ON_START", "false")
        .env("AI_MEMORY_CONSOLIDATE_ON_SESSION_END", "false")
        .env("AI_MEMORY_AUTO_IMPROVE__SCHEDULER__ENABLED", "false")
        .env("RUST_LOG", "off")
        .env("PATH", path)
        .current_dir(root.join("project"));
    cmd
}

impl Fixture {
    async fn start() -> Self {
        // Outside any checkout: an enclosing one would own the fixture's
        // home and data directories.
        let guard = ai_memory_test_support::tempdir_outside_any_checkout();
        let root = guard.path().canonicalize().unwrap();
        for dir in ["home", "data", "project", "bin"] {
            fs::create_dir(root.join(dir)).unwrap();
        }
        fs::write(
            root.join("project/.ai-memory.toml"),
            "workspace = \"continuity-test\"\nproject = \"managed-continuity\"\n",
        )
        .unwrap();
        let init = Command::new("git")
            .args(["init", "-q"])
            .current_dir(root.join("project"))
            .status()
            .unwrap();
        assert!(init.success(), "git init");
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .unwrap();
        let (server, base) = start_serve(&client, &root.join("serve.log"), |port| {
            let mut cmd = command(&root);
            cmd.args([
                "serve",
                "--transport",
                "http",
                "--bind",
                &format!("127.0.0.1:{port}"),
                "--no-watcher",
            ]);
            cmd
        })
        .await;
        Self {
            _server: server,
            root,
            base,
            _guard: guard,
        }
    }

    /// Install `body` as the executable `name`. `hook AGENT CONVERSATION`
    /// fires that agent's SessionStart the way its installed hook does.
    fn harness(&self, name: &str, body: &str) {
        let path = self.root.join("bin").join(name);
        let script = format!(
            "#!/bin/sh\nset -eu\n\
             hook() {{ '{BIN}' hook --event session-start --agent \"$1\" \
             --server-url '{base}' --auth-token '{TOKEN}'; }}\n\
             agy_start() {{ printf '{{\"conversationId\":\"%s\",\"workspacePaths\":[\"%s\"]}}' \
             \"$1\" \"$PWD\" | hook antigravity-cli; }}\n{body}\n",
            base = self.base,
        );
        fs::write(&path, script).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn run(&self, args: &[&str]) -> Output {
        let output = command(&self.root)
            .env("AI_MEMORY_SERVER_URL", &self.base)
            .args(["run", "--no-autowire"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "run {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        output
    }

    fn agy_root(&self) -> PathBuf {
        self.root.join("home/.gemini/antigravity-cli")
    }

    /// The store `agy` keeps for one conversation of this checkout.
    fn conversation(&self, id: &str, reply: &str) {
        let conversations = self.agy_root().join("conversations");
        fs::create_dir_all(&conversations).unwrap();
        let uri = format!("file://{}", self.root.join("project").display());
        let mut workspace = vec![10, u8::try_from(uri.len()).unwrap()];
        workspace.extend_from_slice(uri.as_bytes());
        let mut metadata = vec![10, u8::try_from(workspace.len()).unwrap()];
        metadata.extend_from_slice(&workspace);
        let db = rusqlite::Connection::open(conversations.join(format!("{id}.db"))).unwrap();
        db.execute_batch("CREATE TABLE trajectory_metadata_blob (id TEXT PRIMARY KEY, data BLOB);")
            .unwrap();
        db.execute(
            "INSERT INTO trajectory_metadata_blob (id, data) VALUES ('main', ?1)",
            [metadata],
        )
        .unwrap();
        self.reply(id, 2, reply);
    }

    fn reply(&self, id: &str, step: u64, reply: &str) {
        let logs = self
            .agy_root()
            .join("brain")
            .join(id)
            .join(".system_generated/logs");
        fs::create_dir_all(&logs).unwrap();
        append(
            &logs.join("transcript.jsonl"),
            &json!({"step_index": step, "type": "PLANNER_RESPONSE", "source": "MODEL",
                "content": reply}),
        );
    }

    fn typed(&self, id: &str, display: &str) {
        append(
            &self.agy_root().join("history.jsonl"),
            &self.history_entry(id, display),
        );
    }

    fn history_entry(&self, id: &str, display: &str) -> Value {
        json!({"conversationId": id, "display": display, "timestamp": PAST_MS,
            "workspace": self.root.join("project")})
    }

    /// Shell that records an in-app `/clear` of `id`, as `agy` does right
    /// before the conversation that replaces it starts.
    fn clear_command(&self, id: &str) -> String {
        let mut entry = self.history_entry(id, "/clear");
        entry["type"] = json!("slash_command");
        entry["timestamp"] = json!("@NOW@");
        let entry = entry.to_string().replace("\"@NOW@\"", "%s000");
        format!(
            "printf '{entry}\\n' \"$(($(date +%s) + 1))\" >> '{}'",
            self.agy_root().join("history.jsonl").display()
        )
    }

    fn db(&self) -> rusqlite::Connection {
        rusqlite::Connection::open_with_flags(
            self.root.join("data/db/memory.sqlite"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap()
    }

    /// `(native session, role, content)` of every ledger message, in order.
    fn ledger(&self) -> Vec<(String, String, String)> {
        self.db()
            .prepare(
                "SELECT native_session_id, role, content \
                 FROM workstream_events WHERE role IS NOT NULL ORDER BY sequence",
            )
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    fn latest_run_session(&self) -> Option<String> {
        self.db()
            .query_row(
                "SELECT native_session_id FROM managed_runs ORDER BY started_at DESC LIMIT 1",
                [],
                |row| row.get(0),
            )
            .unwrap()
    }

    /// Only a run pinned to a project id refuses another conversation's
    /// events, which is what a registered checkout gets.
    fn project_id(&self) -> String {
        let id: Vec<u8> = self
            .db()
            .query_row(
                "SELECT id FROM projects WHERE name = 'managed-continuity'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        uuid::Uuid::from_slice(&id).unwrap().to_string()
    }
}

fn append(path: &Path, line: &Value) {
    use std::io::Write as _;
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    writeln!(file, "{line}").unwrap();
}

fn event(session: &str, role: &str, content: &str) -> (String, String, String) {
    (session.into(), role.into(), content.into())
}

/// `agy` used to leave nothing in the ledger, so the next harness started
/// without a word of what it had answered.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn antigravity_replies_reach_the_ledger_and_the_next_harness() {
    let fx = Fixture::start().await;
    fx.conversation(FIRST, "The parser drops the last token.");
    fx.typed(FIRST, "why does the parser fail");
    fx.harness("agy", &format!("agy_start {FIRST} >/dev/null"));
    fx.run(&["agy"]);
    let first = [
        event(FIRST, "user", "why does the parser fail"),
        event(FIRST, "assistant", "The parser drops the last token."),
    ];
    assert_eq!(fx.ledger(), first);

    // A resumed conversation adds only what is new.
    fx.typed(FIRST, "then fix it");
    fx.reply(FIRST, 4, "Fixed in lexer.rs.");
    fx.run(&["agy"]);
    let mut both = first.to_vec();
    both.push(event(FIRST, "user", "then fix it"));
    both.push(event(FIRST, "assistant", "Fixed in lexer.rs."));
    assert_eq!(fx.ledger(), both);

    let received = fx.root.join("claude-context.json");
    fx.harness(
        "claude",
        &format!(
            "while [ $# -gt 0 ]; do [ \"$1\" = --session-id ] && id=$2; shift; done\n\
             printf '{{\"session_id\":\"%s\",\"cwd\":\"%s\",\"source\":\"startup\"}}' \"$id\" \"$PWD\" \
             | hook claude-code > '{}'",
            received.display()
        ),
    );
    fx.run(&["claude"]);
    let context = fs::read_to_string(&received).unwrap();
    for text in ["The parser drops the last token.", "Fixed in lexer.rs."] {
        assert!(context.contains(text), "missing {text:?} in:\n{context}");
    }
}

/// Coming back to a harness resumes a conversation whose session the last run
/// ended. It must still open on where the other harness stopped, however long
/// that answer was.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_resumed_harness_opens_where_the_other_one_stopped() {
    let fx = Fixture::start().await;
    let context = fx.root.join("context.json");
    let received = || fs::read_to_string(&context).unwrap();
    let long = |ending: &str| format!("{} {ending}", "Earlier detail. ".repeat(1_500));
    fx.conversation(FIRST, "The parser drops the last token.");
    fx.typed(FIRST, "why does the parser fail");
    fx.harness(
        "agy",
        &format!("agy_start {FIRST} > '{}'", context.display()),
    );
    let claude = |reply: &str| {
        fx.harness(
            "claude",
            &format!(
                "while [ $# -gt 0 ]; do case \"$1\" in --session-id|--resume) id=$2;; esac; shift; done\n\
                 printf '{{\"session_id\":\"%s\",\"cwd\":\"%s\",\"source\":\"startup\"}}' \"$id\" \"$PWD\" \
                 | hook claude-code > '{}'\n\
                 dir=\"$HOME/.claude/projects/$(printf %s \"$PWD\" | tr -c 'A-Za-z0-9' '-')\"\n\
                 mkdir -p \"$dir\"\n\
                 printf '{{\"type\":\"assistant\",\"uuid\":\"%s\",\"sessionId\":\"%s\",\"cwd\":\"%s\",\"message\":{{\"role\":\"assistant\",\"content\":[{{\"type\":\"text\",\"text\":\"%s\"}}]}}}}\\n' \
                 \"turn-$$\" \"$id\" \"$PWD\" '{reply}' >> \"$dir/$id.jsonl\"",
                context.display()
            ),
        );
    };
    fx.run(&["agy"]);
    claude(&long("Claude stopped here."));
    fx.run(&["claude"]);
    assert!(received().contains("The parser drops the last token."));

    fx.reply(FIRST, 4, &long("Antigravity stopped here."));
    fx.run(&["agy"]);
    assert!(
        received().contains("Claude stopped here."),
        "{}",
        received()
    );

    claude("Done.");
    fx.run(&["claude"]);
    let context: Value = serde_json::from_str(&received()).unwrap();
    let context = context["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    assert!(context.contains("Antigravity stopped here."), "{context}");
    assert!(
        context.chars().count() <= 10_000,
        "Claude Code spills a longer hook response to a file"
    );
}

/// An in-app `/clear` starts a new conversation inside the same `agy`. The run
/// follows it, and the ledger keeps both. A nested `agy -p` fires the same hook
/// with the same inherited run id and must not take the run.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn antigravity_clear_moves_the_run_but_a_nested_agy_does_not() {
    let fx = Fixture::start().await;
    fx.conversation(FIRST, "Before the clear.");
    fx.typed(FIRST, "first task");
    fx.harness("agy", &format!("agy_start {FIRST} >/dev/null"));
    fx.run(&["agy"]);
    let project = fx.project_id();

    fx.conversation(NESTED, "Nested answer.");
    fx.harness(
        "agy",
        &format!("agy_start {FIRST} >/dev/null\nagy_start {NESTED} >/dev/null"),
    );
    fx.run(&["--project-id", &project, "agy"]);
    assert_eq!(fx.latest_run_session().as_deref(), Some(FIRST));

    fx.reply(FIRST, 4, "Last words before the clear.");
    fx.conversation(SECOND, "After the clear.");
    fx.conversation(THIRD, "After another clear.");
    let other = "0c7f5a52-91f5-4a39-8a8e-6a8a53a5b0de";
    fx.conversation(other, "Another nested answer.");
    fx.harness(
        "agy",
        &format!(
            "agy_start {FIRST} >/dev/null\n{}\nagy_start {SECOND} >/dev/null\n\
             agy_start {other} >/dev/null\n{}\nagy_start {THIRD} >/dev/null",
            fx.clear_command(FIRST),
            fx.clear_command(SECOND),
        ),
    );
    fx.run(&["--project-id", &project, "agy"]);
    assert_eq!(fx.latest_run_session().as_deref(), Some(THIRD));
    assert_eq!(
        fx.ledger(),
        [
            event(FIRST, "user", "first task"),
            event(FIRST, "assistant", "Before the clear."),
            event(FIRST, "assistant", "Last words before the clear."),
            event(SECOND, "assistant", "After the clear."),
            event(THIRD, "assistant", "After another clear."),
        ]
    );
    // `agy` never ends a conversation itself, so the run ends all of them.
    let open: i64 = fx
        .db()
        .query_row(
            "SELECT COUNT(*) FROM sessions WHERE ended_at IS NULL",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(open, 0);
}

/// OpenCode 2's shared service keeps the environment of whichever launch
/// started it, so its plugin reports that launch's run. A managed launch needs
/// a server of its own.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_managed_opencode_2_launch_gets_a_private_server() {
    let fx = Fixture::start().await;
    let argv = fx.root.join("opencode-argv.txt");
    fx.harness(
        "opencode",
        &format!(
            "[ \"${{1-}}\" = --version ] && {{ echo 'opencode v2.6.6'; exit 0; }}\n\
             printf '%s\\n' \"$@\" > '{}'",
            argv.display()
        ),
    );
    for (args, expected) in [
        (&["opencode"][..], "--standalone\n"),
        (
            &["opencode", "--server", "http://127.0.0.1:4096"][..],
            "--server\nhttp://127.0.0.1:4096\n",
        ),
    ] {
        fx.run(args);
        assert_eq!(fs::read_to_string(&argv).unwrap(), expected, "{args:?}");
    }
}

/// Codex's shared daemon likewise keeps the environment, and so the run id, of
/// the launch that started it. Codex releases without the daemon reject the
/// option, and `exec` never uses the daemon.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_managed_codex_launch_stays_off_the_shared_daemon() {
    let fx = Fixture::start().await;
    let argv = fx.root.join("codex-argv.txt");
    for (help, args, expected) in [
        ("      --no-daemon", &["codex"][..], "--no-daemon\n"),
        (
            "      --no-daemon",
            &["codex", "exec", "inspect"][..],
            "exec\ninspect\n",
        ),
        (
            "      --no-daemon",
            &["codex", "--remote", "ws://127.0.0.1:4500"][..],
            "--remote\nws://127.0.0.1:4500\n",
        ),
        ("      --no-alt-screen", &["codex"][..], "\n"),
    ] {
        fx.harness(
            "codex",
            &format!(
                "[ \"${{1-}}\" = --help ] && {{ echo '{help}'; exit 0; }}\n\
                 printf '%s\\n' \"$@\" > '{}'",
                argv.display()
            ),
        );
        fx.run(args);
        assert_eq!(
            fs::read_to_string(&argv).unwrap(),
            expected,
            "{help} {args:?}"
        );
    }
}

/// Automatic session adoption rebuilds the launch plan as a Codex resume.
async fn adopted_codex_args(help: &str) -> String {
    let fx = Fixture::start().await;
    let sessions = fx.root.join("home/.codex/sessions/2026/10/05");
    fs::create_dir_all(&sessions).unwrap();
    append(
        &sessions.join(format!("rollout-2026-10-05T20-43-00-{FIRST}.jsonl")),
        &json!({"type": "session_meta", "payload": {"id": FIRST, "cwd": fx.root.join("project")}}),
    );
    let argv = fx.root.join("codex-argv.txt");
    fx.harness(
        "codex",
        &format!(
            "[ \"${{1-}}\" = --help ] && {{ echo '{help}'; exit 0; }}\n\
             printf '%s\\n' \"$@\" > '{}'",
            argv.display()
        ),
    );
    // An automatic run probes whichever `opencode` is on PATH; shadow the
    // contributor's own install so the real one never runs.
    fx.harness("opencode", "echo 1.0.0");

    fx.run(&[]);
    fs::read_to_string(argv).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_adopted_codex_session_stays_off_the_shared_daemon() {
    assert_eq!(
        adopted_codex_args("      --no-daemon").await,
        format!("resume\n--no-daemon\n{FIRST}\n")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_older_codex_can_still_adopt_a_session() {
    assert_eq!(
        adopted_codex_args("      --no-alt-screen").await,
        format!("resume\n{FIRST}\n")
    );
}
