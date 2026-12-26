//! `ai-memory redact` against a real spawned server: the value goes in on
//! stdin and never comes back out.

/// Spawns a server and several subprocesses: slow tier (`cargo tf` / CI).
mod slow {
    use std::io::Write;
    use std::path::Path;
    use std::process::{Output, Stdio};

    use serde_json::Value;

    use crate::e2e_support::{hermetic, start_serve};

    const BIN: &str = env!("CARGO_BIN_EXE_ai-memory");
    const SECRET: &str = "leaked-pass-4242";

    fn cli(data_dir: &Path, base: &str, args: &[&str], stdin: &str) -> Output {
        let mut child = hermetic(BIN)
            .env("HOME", data_dir)
            .env("AI_MEMORY_SERVER_URL", base)
            .arg("--data-dir")
            .arg(data_dir)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // A refused command line exits without reading.
        let _ = child.stdin.take().unwrap().write_all(stdin.as_bytes());
        child.wait_with_output().unwrap()
    }

    #[tokio::test]
    async fn redact_finds_a_value_from_stdin_without_printing_it() {
        let server = tempfile::tempdir().unwrap();
        let client = tempfile::tempdir().unwrap();
        let http = reqwest::Client::new();
        let (_guard, base) = start_serve(&http, &server.path().join("serve.log"), |port| {
            let mut cmd = hermetic(BIN);
            cmd.args([
                "serve",
                "--transport",
                "http",
                "--bind",
                &format!("127.0.0.1:{port}"),
                "--workspace",
                "redact-ws",
                "--project",
                "redact-project",
                "--no-watcher",
            ])
            .env("AI_MEMORY_DATA_DIR", server.path())
            .env("AI_MEMORY_HOME", server.path())
            .env("AI_MEMORY_EMBEDDING_PROVIDER", "none");
            cmd
        })
        .await;
        let wrote = cli(
            client.path(),
            &base,
            &[
                "write-page",
                "--workspace",
                "redact-ws",
                "--project",
                "redact-project",
                "--path",
                "notes/leak.md",
                "--body",
                "-",
            ],
            &format!("the password is {SECRET}"),
        );
        assert!(wrote.status.success(), "{wrote:?}");

        let found = cli(
            client.path(),
            &base,
            &["redact", "--value-stdin", "--json"],
            &format!("{SECRET}\n"),
        );
        assert!(found.status.success(), "{found:?}");
        let findings: Value = serde_json::from_slice(&found.stdout).unwrap();
        assert_eq!(findings["tables"]["pages"], 1, "{findings}");

        let human = cli(client.path(), &base, &["redact", "--value-stdin"], SECRET);
        assert!(human.status.success(), "{human:?}");
        let report = String::from_utf8_lossy(&human.stdout);
        assert!(report.contains("notes/leak.md"), "{report}");
        for output in [&found, &human] {
            for stream in [&output.stdout, &output.stderr] {
                let text = String::from_utf8_lossy(stream);
                assert!(!text.contains(SECRET), "{text}");
            }
        }

        let rescrub = cli(client.path(), &base, &["redact", "--rescrub"], "");
        assert!(rescrub.status.success(), "{rescrub:?}");
        for args in [&["redact"][..], &["redact", "--rescrub", "--value-stdin"]] {
            let refused = cli(client.path(), &base, args, SECRET);
            assert_eq!(refused.status.code(), Some(2), "{refused:?}");
        }
    }
}
