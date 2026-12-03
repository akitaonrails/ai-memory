//! PowerShell compatibility-hook UTF-8 stdout, transport, and boundary regression tests.

use std::io::{Read as _, Write as _};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
// `Stdio` is only referenced by the `#[cfg(not(windows))]` pwsh probe below; a
// bare import is an unused-import error on the Windows deny-warnings build.
#[cfg(not(windows))]
use std::process::Stdio;
use std::thread;
use std::time::{Duration, Instant};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crate should live under crates/ai-memory-hooks")
        .to_path_buf()
}

fn optional_powershell_exe() -> Option<&'static str> {
    #[cfg(windows)]
    {
        Some(ai_memory_test_support::powershell_exe())
    }
    #[cfg(not(windows))]
    {
        ["pwsh", "powershell"].into_iter().find(|exe| {
            Command::new(exe)
                .args([
                    "-NoLogo",
                    "-NoProfile",
                    "-NonInteractive",
                    "-Command",
                    "exit 0",
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|status| status.success())
        })
    }
}

fn collect_ps1_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        if path.is_dir() {
            collect_ps1_files(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "ps1") {
            out.push(path);
        }
    }
}

fn strip_write_stdout_helper(source: &str) -> String {
    let mut out = String::new();
    let mut inside_helper = false;
    for line in source.lines() {
        if line.starts_with("function Write-AiMemoryStdout {") {
            inside_helper = true;
            continue;
        }
        if inside_helper {
            if line == "}" {
                inside_helper = false;
            }
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    assert!(
        !inside_helper,
        "Write-AiMemoryStdout closing brace not found"
    );
    out
}

#[test]
fn powershell_hooks_enforce_utf8_stdout_without_bom_or_crlf() {
    let root = repo_root();
    let lib_path = root.join("hooks/lib/ai-memory-hook.ps1");
    let lib_bytes = std::fs::read(&lib_path).unwrap();
    assert!(
        !lib_bytes.starts_with(b"\xef\xbb\xbf"),
        "hooks/lib/ai-memory-hook.ps1 must not carry a UTF-8 BOM"
    );
    assert!(
        !lib_bytes.windows(3).any(|w| w == b"\xef\xbb\xbf"),
        "hooks/lib/ai-memory-hook.ps1 must not embed raw UTF-8 BOM bytes"
    );
    assert!(
        !lib_bytes.contains(&b'\r'),
        "hooks/lib/ai-memory-hook.ps1 must use LF line endings"
    );

    let lib = std::str::from_utf8(&lib_bytes).unwrap();
    assert!(
        lib.contains(
            "try { [Console]::OutputEncoding = New-Object System.Text.UTF8Encoding($false) } catch { }"
        ),
        "load-time UTF-8 OutputEncoding guard missing"
    );
    assert!(
        lib.contains("function Write-AiMemoryStdout {"),
        "Write-AiMemoryStdout helper missing"
    );
    assert_eq!(
        lib.matches(r"(?m)^[\s\uFEFF]*server\s*=").count(),
        2,
        "expected ASCII \\uFEFF BOM escape at both server-marker regex sites"
    );
    assert_eq!(
        lib.matches(r#"-ContentType "application/json; charset=utf-8""#)
            .count(),
        2,
        "both capture POST and spool drain must send application/json; charset=utf-8"
    );
    assert!(
        !lib.contains(r#"-ContentType "application/json" `"#),
        "bare application/json Content-Type remains in hooks/lib/ai-memory-hook.ps1"
    );

    let stripped = strip_write_stdout_helper(lib);
    assert!(
        !stripped.contains("[Console]::Out.Write"),
        "raw [Console]::Out.Write call found outside Write-AiMemoryStdout"
    );
    assert_eq!(
        stripped.matches("Write-AiMemoryStdout ").count(),
        16,
        "all 16 stdout write sites in Invoke-AiMemoryHook must use Write-AiMemoryStdout"
    );

    for rel in [
        "hooks/antigravity-cli/post-tool-use.ps1",
        "hooks/antigravity-cli/pre-tool-use.ps1",
        "hooks/antigravity-cli/stop.ps1",
    ] {
        let content = std::fs::read_to_string(root.join(rel)).unwrap();
        assert!(
            !content.contains("[Console]::Out.Write"),
            "{rel} still uses raw [Console]::Out.Write"
        );
        assert!(
            content.contains("Write-AiMemoryStdout "),
            "{rel} must write via Write-AiMemoryStdout"
        );
    }

    let mut ps1_files = vec![root.join("bin/ai-memory.ps1"), root.join("install.ps1")];
    collect_ps1_files(&root.join("hooks"), &mut ps1_files);
    collect_ps1_files(&root.join("tests"), &mut ps1_files);
    ps1_files.sort();
    for file in ps1_files {
        let bytes = std::fs::read(&file).unwrap();
        assert!(
            !bytes.starts_with(b"\xef\xbb\xbf"),
            "{} must not start with UTF-8 BOM",
            file.display()
        );
        assert!(
            !bytes.contains(&b'\r'),
            "{} must not contain CRLF line endings",
            file.display()
        );
    }
}

fn count_unescaped_pipes(line: &str) -> usize {
    let bytes = line.as_bytes();
    let mut count = 0;
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b'|' && (idx == 0 || bytes[idx - 1] != b'\\') {
            count += 1;
        }
    }
    count
}

#[test]
fn security_boundaries_row_11c_matches_powershell_hook_timeout_lines() {
    let root = repo_root();
    let lib = std::fs::read_to_string(root.join("hooks/lib/ai-memory-hook.ps1")).unwrap();
    let timeouts: Vec<(usize, &str)> = lib
        .lines()
        .enumerate()
        .filter_map(|(idx, line)| {
            let trimmed = line.trim();
            trimmed
                .starts_with("-TimeoutSec ")
                .then_some((idx + 1, trimmed))
        })
        .collect();
    assert_eq!(
        timeouts.len(),
        4,
        "expected 4 -TimeoutSec sites in hooks/lib/ai-memory-hook.ps1, found {timeouts:?}"
    );
    let (drain_line, drain_spec) = timeouts[0];
    let (capture_line, capture_spec) = timeouts[1];
    let (brief_line, brief_spec) = timeouts[2];
    let (handoff_line, handoff_spec) = timeouts[3];
    assert!(drain_spec.starts_with("-TimeoutSec 3"), "{drain_spec}");
    assert!(capture_spec.starts_with("-TimeoutSec 3"), "{capture_spec}");
    assert!(brief_spec.starts_with("-TimeoutSec 2"), "{brief_spec}");
    assert!(handoff_spec.starts_with("-TimeoutSec 2"), "{handoff_spec}");

    let boundaries = std::fs::read_to_string(root.join("docs/security-boundaries.md")).unwrap();
    let row_11c = boundaries
        .lines()
        .find(|line| line.starts_with("| 11c |"))
        .expect("row 11c missing from docs/security-boundaries.md");
    assert_eq!(
        count_unescaped_pipes(row_11c),
        6,
        "row 11c must keep 6 unescaped markdown table pipes: {row_11c}"
    );
    for expected in [
        format!("capture POST at `:{capture_line}`"),
        format!("spool drain at `:{drain_line}`"),
        format!("briefing `:{brief_line}`"),
        format!("handoff `:{handoff_line}`"),
    ] {
        assert!(
            row_11c.contains(&expected),
            "docs/security-boundaries.md row 11c drifted; expected `{expected}` in:\n{row_11c}"
        );
    }
}

fn header_end(bytes: &[u8]) -> Option<usize> {
    bytes.windows(4).position(|window| window == b"\r\n\r\n")
}

fn receive_one_request(listener: TcpListener) -> (String, Vec<u8>) {
    listener.set_nonblocking(true).unwrap();
    // A cold PowerShell start on a loaded windows-latest runner (process spawn +
    // JIT + dot-sourcing the hook lib) can take well over ten seconds before the
    // hook opens its connection; the 10s deadline was marginal and flaked. This
    // window only bounds *failure detection* — a working hook connects in a few
    // seconds regardless, and a genuinely broken hook is caught earlier by the
    // `output.status.success()` assertion — so a generous deadline removes the
    // false negative without masking a real break.
    let deadline = Instant::now() + Duration::from_secs(60);
    let (mut stream, _) = loop {
        match listener.accept() {
            Ok(connection) => break connection,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                assert!(Instant::now() < deadline, "PowerShell hook never connected");
                thread::sleep(Duration::from_millis(10));
            }
            Err(error) => panic!("mock hook server accept failed: {error}"),
        }
    };
    stream.set_nonblocking(false).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();

    let mut request = Vec::new();
    let (body_start, body_len) = loop {
        let mut chunk = [0_u8; 4096];
        let read = stream.read(&mut chunk).expect("read hook request");
        assert!(read > 0, "hook request ended before its headers");
        request.extend_from_slice(&chunk[..read]);
        if let Some(end) = header_end(&request) {
            let headers = String::from_utf8_lossy(&request[..end]);
            let len = headers
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().ok())
                        .flatten()
                })
                .expect("PowerShell request should carry Content-Length");
            break (end + 4, len);
        }
    };
    while request.len() < body_start + body_len {
        let mut chunk = [0_u8; 4096];
        let read = stream.read(&mut chunk).expect("read hook request body");
        assert!(read > 0, "hook request body ended early");
        request.extend_from_slice(&chunk[..read]);
    }

    stream
        .write_all(b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
        .unwrap();
    let headers = String::from_utf8(request[..body_start - 4].to_vec()).unwrap();
    let body = request[body_start..body_start + body_len].to_vec();
    (headers, body)
}

#[test]
fn powershell_hook_posts_json_as_utf8_bytes() {
    let Some(ps) = optional_powershell_exe() else {
        return;
    };
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let server = format!("http://{}", listener.local_addr().unwrap());
    let receiver = thread::spawn(move || receive_one_request(listener));

    let payload = serde_json::json!({
        "session_id": "utf8-regression",
        "prompt": "中文记忆测试：行动完成 — Validação: não, memória, correção, ação"
    })
    .to_string();
    let script = repo_root()
        .join("hooks")
        .join("lib")
        .join("ai-memory-hook.ps1");
    let script = script.to_string_lossy().replace('\'', "''");
    let program = format!(
        ". '{script}'; function Read-AiMemoryStdin {{ $env:AI_MEMORY_TEST_PAYLOAD }}; \
         Invoke-AiMemoryHook -Event 'user-prompt' -Agent 'codex'"
    );
    let mut cmd = Command::new(ps);
    cmd.args(["-NoLogo", "-NoProfile", "-NonInteractive"]);
    #[cfg(windows)]
    cmd.args(["-ExecutionPolicy", "Bypass"]);
    let output = cmd
        .args(["-Command", &program])
        .env("AI_MEMORY_HOOK_URL", server)
        .env("AI_MEMORY_TEST_PAYLOAD", &payload)
        .output()
        .expect("run PowerShell hook");
    assert!(
        output.status.success(),
        "PowerShell hook failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let (headers, body) = receiver.join().unwrap();
    assert!(
        headers
            .lines()
            .any(|line| line.eq_ignore_ascii_case("Content-Type: application/json; charset=utf-8")),
        "request did not declare UTF-8 JSON: {headers}"
    );
    assert_eq!(body, payload.as_bytes());
    let parsed: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        parsed["prompt"],
        "中文记忆测试：行动完成 — Validação: não, memória, correção, ação"
    );
}

#[test]
fn powershell_hook_stdout_round_trips_utf8_under_cp850_without_bom_or_0x1a() {
    let Some(ps) = optional_powershell_exe() else {
        return;
    };
    let tmp = tempfile::tempdir().unwrap();
    let repo_dir = tmp.path().join("repo");
    std::fs::create_dir_all(&repo_dir).unwrap();
    let data_dir = tmp.path().join("data");
    std::fs::create_dir_all(&data_dir).unwrap();

    let script = repo_root()
        .join("hooks")
        .join("lib")
        .join("ai-memory-hook.ps1");
    let script = script.to_string_lossy().replace('\'', "''");
    let payload = serde_json::json!({
        "session_id": "cp850-utf8",
        "cwd": repo_dir.to_string_lossy(),
    })
    .to_string();
    let expected_handoff = "a → b — decisões 🧠 中文";
    let program = format!(
        "try {{ [System.Text.Encoding]::RegisterProvider([System.Text.CodePagesEncodingProvider]::Instance) }} catch {{ }}; \
         [Console]::OutputEncoding = [System.Text.Encoding]::GetEncoding(850); \
         if ([Console]::OutputEncoding.CodePage -ne 850) {{ throw 'failed to force CP850' }}; \
         . '{script}'; \
         function Read-AiMemoryStdin {{ $env:AI_MEMORY_TEST_PAYLOAD }}; \
         function Invoke-WebRequest {{ \
             param([switch] $UseBasicParsing, [switch] $NoProxy, [int] $TimeoutSec, [int] $MaximumRedirection, [string] $Method = 'Get', [string] $Uri, $Headers, [string] $ContentType, $Body) \
             if ($Method -eq 'Post') {{ return [pscustomobject]@{{ StatusCode = 202; Content = '' }} }}; \
             return [pscustomobject]@{{ StatusCode = 200; Content = $env:AI_MEMORY_TEST_HANDOFF }} \
         }}; \
         Invoke-AiMemoryHook -Event 'session-start' -Agent 'claude-code' -FetchHandoff -SessionStartEnvelope"
    );

    let mut cmd = Command::new(ps);
    cmd.args(["-NoLogo", "-NoProfile", "-NonInteractive"]);
    #[cfg(windows)]
    cmd.args(["-ExecutionPolicy", "Bypass"]);
    let output = cmd
        .args(["-Command", &program])
        .env("HOME", tmp.path())
        .env("USERPROFILE", tmp.path())
        .env("AI_MEMORY_DATA_DIR", &data_dir)
        .env("AI_MEMORY_TEST_PAYLOAD", &payload)
        .env("AI_MEMORY_TEST_HANDOFF", expected_handoff)
        .output()
        .expect("run PowerShell CP850 stdout test");
    assert!(
        output.status.success(),
        "PowerShell CP850 stdout test failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        !output.stdout.starts_with(&[0xEF, 0xBB, 0xBF]),
        "stdout must not start with UTF-8 BOM: {:?}",
        &output.stdout[..output.stdout.len().min(8)]
    );
    assert!(
        !output.stdout.contains(&0x1A),
        "stdout must not contain CP850 0x1A substitution byte: {:?}",
        output.stdout
    );
    let parsed: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("stdout must be valid UTF-8 JSON");
    assert_eq!(
        parsed["hookSpecificOutput"]["additionalContext"],
        expected_handoff
    );
}
