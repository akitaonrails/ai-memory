//! Packaging asset regression tests.

#[cfg(unix)]
use std::io::BufRead as _;
use std::path::{Path, PathBuf};
#[cfg(any(unix, windows))]
use std::process::Command;
#[cfg(unix)]
use std::process::Stdio;

#[cfg(unix)]
fn sha256_file(path: &Path) -> String {
    use sha2::{Digest as _, Sha256};

    ai_memory_core::lower_hex(Sha256::digest(std::fs::read(path).unwrap()))
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crate should live under crates/ai-memory-cli")
        .to_path_buf()
}

fn read_repo(path: &str) -> String {
    let path = repo_root().join(path);
    std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()))
        .replace("\r\n", "\n")
}

#[test]
fn setup_agent_dsh_uses_the_scripts_staged_for_the_host() {
    let temp = tempfile::tempdir().unwrap();
    let mount = temp.path().join("mount");
    let host = temp.path().join("Host hooks");
    let output = super::e2e_support::hermetic(env!("CARGO_BIN_EXE_ai-memory"))
        .arg("--data-dir")
        .arg(temp.path().join("data"))
        .args(["setup-agent", "--agent", "dsh", "--source"])
        .arg(repo_root().join("hooks"))
        .arg("--to")
        .arg(&mount)
        .arg("--host-prefix")
        .arg(&host)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    // The printed hooks.json sits between the instructions and the Cordis patch.
    let stdout = String::from_utf8(output.stdout).unwrap();
    let payload = serde_json::Deserializer::from_str(&stdout[stdout.find('{').unwrap()..])
        .into_iter::<serde_json::Value>()
        .next()
        .unwrap()
        .unwrap();
    let hooks = payload["hooks"].as_object().unwrap();
    assert_eq!(hooks.len(), 7);
    for (event, handlers) in hooks {
        let command = handlers[0]["hooks"][0]["command"].as_str().unwrap();
        #[cfg(windows)]
        let command = {
            use base64::Engine as _;
            let (_, encoded) = command.split_once("-EncodedCommand ").unwrap();
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(encoded)
                .unwrap();
            let units: Vec<_> = bytes
                .chunks_exact(2)
                .map(|u| u16::from_le_bytes([u[0], u[1]]))
                .collect();
            String::from_utf16(&units).unwrap()
        };
        let ext = if cfg!(windows) { "ps1" } else { "sh" };
        let stem = match event.as_str() {
            "SessionStart" => "session-start",
            "UserPromptSubmit" => "user-prompt-submit",
            "PreToolUse" => "pre-tool-use",
            "PostToolUse" => "post-tool-use",
            "Stop" => "stop",
            "SubagentStart" => "subagent-start",
            "SubagentStop" => "subagent-stop",
            _ => panic!("unexpected DSH event {event}"),
        };
        let script = Path::new("dsh").join(format!("{stem}.{ext}"));
        assert!(mount.join(&script).is_file());
        let expected = host.join(script);
        assert!(
            command.contains(expected.to_str().unwrap()),
            "{event}: {command}"
        );
    }
}

#[test]
fn setup_agent_rejects_a_bundle_without_hook_scripts() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("bundle");
    let agent_source = source.join("claude-code");
    std::fs::create_dir_all(&agent_source).unwrap();
    std::fs::write(agent_source.join("README.md"), "No hook scripts here.").unwrap();

    for (language, message) in [
        ("en", "No hook scripts found in"),
        ("pt-BR", "Nenhum script de hook encontrado em"),
    ] {
        let destination = temp.path().join(language);
        let output = super::e2e_support::hermetic(env!("CARGO_BIN_EXE_ai-memory"))
            .arg("--data-dir")
            .arg(temp.path().join("data"))
            .args(["--language", language, "setup-agent", "--source"])
            .arg(&source)
            .arg("--to")
            .arg(&destination)
            .output()
            .unwrap();
        assert!(!output.status.success(), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(message), "{stderr}");
        assert!(stderr.contains("claude-code"), "{stderr}");
        assert!(!destination.exists());
    }
}

// Unix-only alongside run_wrapper_on_fake_macos below — these helpers'
// former Git Bash arms existed to run the wrapper test on Windows, which
// the fake-uname executable-bit limitation rules out anyway.
#[cfg(unix)]
fn shell_script_command(script: &Path) -> Command {
    Command::new(script)
}

#[cfg(unix)]
// Preserve the script path as `$0` without directly execing a just-written file,
// which can transiently return ETXTBSY under parallel Linux test load.
fn freshly_written_shell_script_command(script: &Path) -> Command {
    let mut command = Command::new("bash");
    command.arg(script);
    command
}

#[cfg(unix)]
fn shell_path(path: &Path) -> String {
    path.display().to_string()
}

// Unix-only: the macOS simulation works by shadowing `uname` with a fake
// script earlier in PATH, which requires setting its executable bit. NTFS
// has no mode bits, so on a Windows host MSYS bash skips the non-executable
// fake and the real `uname.exe` reports MSYS_NT-* — the Darwin arm under
// test can never fire there.
#[cfg(unix)]
fn run_wrapper_on_fake_macos(args: &[&str]) -> String {
    let tmp = tempfile::tempdir().unwrap();
    let docker_args = tmp.path().join("docker-args.txt");
    let docker = tmp.path().join("docker");
    let uname = tmp.path().join("uname");
    std::fs::write(
        &docker,
        format!(
            "#!/usr/bin/env bash\nprintf '%s\\n' \"$@\" > {}\n",
            shell_path(&docker_args)
        ),
    )
    .unwrap();
    std::fs::write(&uname, "#!/usr/bin/env bash\nprintf 'Darwin\\n'\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&docker, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(&uname, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    let path = format!(
        "{}:{}",
        shell_path(tmp.path()),
        std::env::var("PATH").unwrap_or_default()
    );
    let mut command = shell_script_command(&repo_root().join("bin/ai-memory"));
    let output = command
        .args(args)
        .env("PATH", path)
        .env("AI_MEMORY_DOCKER", shell_path(&docker))
        // This helper asserts container argv. `install-hooks` defaults to the
        // native host client now; opt into the documented script fallback so
        // that subcommand still exercises the container-routing contract.
        .env("AI_MEMORY_HOOK_PLATFORM", "posix")
        .env("AI_MEMORY_NO_VERSION_CHECK", "1")
        .env("AI_MEMORY_DATA_VOLUME", "test-ai-memory-data")
        .env("HOME", shell_path(tmp.path()))
        .env_remove("AI_MEMORY_SERVER_URL")
        .env_remove("CLAUDE_CONFIG_DIR")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "wrapper failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    std::fs::read_to_string(docker_args).unwrap()
}

#[test]
fn systemd_units_use_explicit_native_paths() {
    let system = read_repo("packaging/systemd/ai-memory.service");
    assert!(system.contains("--data-dir /var/lib/ai-memory"));
    assert!(system.contains("--config /etc/ai-memory/config.toml"));
    assert!(system.contains("EnvironmentFile=-/etc/ai-memory/env"));
    assert!(system.contains("StateDirectory=ai-memory"));
    assert!(system.contains("ReadWritePaths=/var/lib/ai-memory"));
    assert!(!system.contains("/var/local"));

    let user = read_repo("packaging/systemd/ai-memory-user.service");
    assert!(user.contains("--data-dir %h/.local/share/ai-memory"));
    assert!(user.contains("--config %h/.config/ai-memory/config.toml"));
    assert!(user.contains("EnvironmentFile=-%h/.config/ai-memory/env"));
    assert!(!user.contains("/var/lib/ai-memory"));
}

/// The system manager can apply the full sandbox the NixOS module already
/// ships (`nix/systemd-sandbox.nix`); the user manager cannot. The packaged
/// FHS system unit carried only the light set, so a compromised server on an
/// AUR/RPM install kept a much wider kernel surface than the same binary on
/// NixOS.
#[test]
fn systemd_system_unit_applies_the_full_sandbox_hardening() {
    let system = read_repo("packaging/systemd/ai-memory.service");
    for directive in [
        "CapabilityBoundingSet=",
        "AmbientCapabilities=",
        "MemoryDenyWriteExecute=true",
        "RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6",
        "RestrictNamespaces=true",
        "RestrictRealtime=true",
        "RestrictSUIDSGID=true",
        "LockPersonality=true",
        "PrivateDevices=true",
        "RemoveIPC=true",
        "ProtectKernelTunables=true",
        "ProtectKernelModules=true",
        "ProtectKernelLogs=true",
        "ProtectControlGroups=true",
        "ProtectClock=true",
        "ProtectHostname=true",
        "SystemCallArchitectures=native",
        "UMask=0077",
    ] {
        assert!(
            system
                .lines()
                .any(|line| line.trim_start().starts_with(directive)),
            "the system unit must carry {directive}"
        );
    }
    // Every directive the NixOS sandbox sets must stay in the FHS system
    // unit, so a new Nix-only hardening line fails here instead of drifting.
    let nix = read_repo("nix/systemd-sandbox.nix");
    let nix_keys: Vec<&str> = nix
        .lines()
        .map(str::trim)
        .filter_map(|line| line.split_once(" = ").map(|(key, _)| key))
        .filter(|key| key.chars().next().is_some_and(char::is_uppercase))
        .collect();
    assert!(
        nix_keys.len() >= 20,
        "parsed too few Nix sandbox keys: {nix_keys:?}"
    );
    for key in nix_keys {
        assert!(
            system
                .lines()
                .any(|line| line.trim_start().starts_with(&format!("{key}="))),
            "the system unit must carry the Nix sandbox directive {key}"
        );
    }
}

// Each of these makes systemd drop capabilities from the bounding set, which an
// unprivileged `systemd --user` manager cannot do: on systemd 259 the unit then
// exits 218/CAPABILITIES before the binary runs (#2781).
#[test]
fn systemd_user_unit_does_not_touch_the_capability_bounding_set() {
    let user = read_repo("packaging/systemd/ai-memory-user.service");
    for directive in [
        "AmbientCapabilities=",
        "CapabilityBoundingSet=",
        "PrivateDevices=",
        "ProtectClock=",
        "ProtectHostname=",
        "ProtectKernelLogs=",
        "ProtectKernelModules=",
    ] {
        assert!(
            !user
                .lines()
                .any(|line| line.trim_start().starts_with(directive)),
            "{directive} stops the user unit from starting"
        );
    }
}

const LAUNCHD_AGENT_PLIST: &str = "packaging/launchd/com.github.akitaonrails.ai-memory.plist";

#[test]
fn launchd_agent_plist_is_home_independent_and_unthrottled() {
    let agent = read_repo(LAUNCHD_AGENT_PLIST);

    // launchd expands nothing: no %h, no $HOME, no ~. Every path in a plist is
    // a literal, so the two the template cannot know stay placeholders.
    assert!(agent.contains("__AI_MEMORY_BIN__"));
    assert!(agent.contains("__HOME__/Library/Logs/ai-memory/"));
    for unexpandable in ["%h", "$HOME", "${HOME}", "~/"] {
        assert!(
            !agent.contains(unexpandable),
            "launchd would take {unexpandable} literally instead of expanding it"
        );
    }

    // The macOS data dir and the config file inside it are already the binary's
    // defaults, so passing them would only reintroduce a home-dependent path.
    assert!(!agent.contains("--data-dir"));
    assert!(!agent.contains("--config"));

    // An unset ProcessType makes launchd throttle CPU and I/O bandwidth, which
    // the hook ingress budget cannot absorb. Adaptive keys off XPC
    // transactions, which ai-memory never opens, so it decays to Background.
    assert!(agent.contains("<key>ProcessType</key>\n  <string>Interactive</string>"));

    assert!(agent.contains("<key>RunAtLoad</key>\n  <true/>"));
    assert!(agent.contains("<key>KeepAlive</key>\n  <true/>"));

    // launchd's inherited soft limit can be 256 descriptors, which a busy
    // server exhausts (#2936). The macOS-only plutil test checks the type.
    assert!(agent.contains(
        "<key>SoftResourceLimits</key>\n  <dict>\n    <key>NumberOfFiles</key>\n    <integer>65536</integer>\n  </dict>"
    ));

    // launchctl addresses the job by Label, so a Label that disagrees with the
    // filename silently invalidates every bootout/kickstart command we publish.
    let label = Path::new(LAUNCHD_AGENT_PLIST)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .expect("the plist path has a file stem");
    assert!(agent.contains(&format!("<key>Label</key>\n  <string>{label}</string>")));
}

// Substring assertions cannot see malformed XML, and a plist launchd refuses to
// parse fails at bootstrap time with no useful diagnostic.
#[cfg(target_os = "macos")]
#[test]
fn launchd_agent_plist_is_a_valid_property_list() {
    let path = repo_root().join(LAUNCHD_AGENT_PLIST);
    let output = Command::new("plutil")
        .arg("-lint")
        .arg(&path)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "plutil -lint rejected {}: {}{}",
        path.display(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(target_os = "macos")]
#[test]
fn launchd_agent_sets_a_soft_file_limit_for_busy_servers() {
    let output = Command::new("plutil")
        .args([
            "-extract",
            "SoftResourceLimits.NumberOfFiles",
            "raw",
            "-expect",
            "integer",
            "-o",
            "-",
        ])
        .arg(repo_root().join(LAUNCHD_AGENT_PLIST))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "65536");
}

#[test]
fn macos_release_tarball_ships_the_launchd_agent_plist() {
    let release = read_repo(".github/workflows/release.yml");
    assert!(release.contains("cp -a packaging/launchd \"dist/$artifact/packaging/launchd\""));
    assert!(
        release.contains(LAUNCHD_AGENT_PLIST),
        "the macOS tarball smoke test must prove the plist actually shipped"
    );
}

/// Source lock: Unix release packing must disable macOS AppleDouble sidecars
/// (`._*`) so Linux runners and macOS producers emit the same archive layout
/// upgrade's allowlist expects (see `extracts_archive_built_like_release_yml`).
#[test]
fn unix_release_tarball_packing_disables_appledouble_sidecars() {
    let release = read_repo(".github/workflows/release.yml");
    let pack = "COPYFILE_DISABLE=1 tar -C \"dist/$artifact\" -czf \"$artifact.tar.gz\" .";
    assert!(
        release.matches(pack).count() >= 2,
        "Linux and macOS release pack steps must set COPYFILE_DISABLE=1"
    );
}

/// Drift lock for #1025: every top-level name staged into a release archive
/// by `release.yml` must be extractable or listed in upgrade's exact support
/// consts (`RELEASE_SUPPORT_*`). Direction is release → allowlist (Windows
/// correctly omits `packaging/`). Catching a new `dist/$artifact/share`
/// without an allowlist update keeps CI red before a live tarball upgrade
/// fails after checksum.
#[test]
fn release_yml_staged_top_levels_are_upgrade_allowlisted() {
    let release = read_repo(".github/workflows/release.yml");
    let staged = release_yml_staged_top_levels(&release);
    assert!(
        staged.contains("hooks") && staged.contains("docs") && staged.contains("crates"),
        "sanity: release.yml must still stage shared top-levels; got {staged:?}"
    );
    // The Windows zip is staged in the reusable workflow release.yml calls.
    let windows = read_repo(".github/workflows/windows-release.yml");
    let windows_staged = release_yml_staged_top_levels(&windows);
    assert!(
        windows_staged.contains("ai-memory.exe") && windows_staged.contains("README.md"),
        "sanity: windows-release.yml must still stage the Windows zip; got {windows_staged:?}"
    );
    let staged: std::collections::BTreeSet<String> =
        staged.into_iter().chain(windows_staged).collect();

    let upgrade = read_repo("crates/ai-memory-cli/src/commands/upgrade.rs");
    let dirs = const_str_slice_body(&upgrade, "RELEASE_SUPPORT_DIRS");
    let files = const_str_slice_body(&upgrade, "RELEASE_SUPPORT_FILES");
    for name in &staged {
        // Runtime extract targets live outside the support consts.
        if matches!(name.as_str(), "hooks" | "ai-memory" | "ai-memory.exe") {
            continue;
        }
        let quoted = format!("\"{name}\"");
        assert!(
            dirs.contains(&quoted) || files.contains(&quoted),
            "release.yml stages top-level `{name}` but it is missing from \
             RELEASE_SUPPORT_DIRS/FILES in upgrade.rs"
        );
    }
}

/// First path components under `dist/$artifact/…` and `$stage/…`, plus
/// README.md/LICENSE when the workflow copies them onto the stage root.
fn release_yml_staged_top_levels(release: &str) -> std::collections::BTreeSet<String> {
    let mut tops = std::collections::BTreeSet::new();
    for prefix in ["dist/$artifact/", "$stage/"] {
        let mut search = release;
        while let Some(idx) = search.find(prefix) {
            let after = &search[idx + prefix.len()..];
            let end = after
                .find(|c: char| c == '"' || c == '\'' || c == '`' || c == '\\' || c.is_whitespace())
                .unwrap_or(after.len());
            let rel = &after[..end];
            if let Some(top) = rel
                .split('/')
                .next()
                .filter(|s| is_release_top_level_name(s))
            {
                tops.insert(top.to_string());
            }
            // Always advance so an empty relative path cannot spin forever.
            search = &search[idx + 1..];
        }
    }
    if release.contains("cp README.md LICENSE \"dist/$artifact/\"")
        || release.contains("Copy-Item README.md, LICENSE $stage")
    {
        tops.insert("README.md".to_string());
        tops.insert("LICENSE".to_string());
    }
    tops
}

/// Reject globs / comment noise (e.g. `"$stage/*"` in release.yml prose).
fn is_release_top_level_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

fn const_str_slice_body<'a>(src: &'a str, name: &str) -> &'a str {
    let marker = format!("const {name}:");
    let start = src
        .find(&marker)
        .unwrap_or_else(|| panic!("upgrade.rs must declare {name}"));
    let from = &src[start..];
    let end = from
        .find(';')
        .unwrap_or_else(|| panic!("{name} const must end with ';'"));
    &from[..end]
}

/// The AUR job rewrites the `sha256sums` placeholders with `sed` and pushes.
/// If the template is ever reformatted the sed silently no-ops and makepkg
/// installs an unverified tarball, so the job must refuse to publish while a
/// placeholder survives. The guard reads only sha256sums lines: the source
/// PKGBUILD also exports `TAILWIND_SKIP`, so a plain grep for `SKIP` would
/// refuse every correctly rewritten release.
#[test]
fn aur_publish_runs_the_hash_guard_after_the_rewrite() {
    let release = read_repo(".github/workflows/release.yml");
    let aur_job = release
        .split("\n  aur:\n")
        .nth(1)
        .expect("release.yml has an aur job");
    let sed_pos = aur_job
        .find("s/^sha256sums_aarch64=")
        .expect("the aur job rewrites the binary sha256sums");
    let guard_pos = aur_job
        .find("scripts/check-aur-pkgbuild-hashes.sh\" \"$source_pkgbuild\" \"$bin_pkgbuild\"")
        .expect("the aur job runs the hash guard on both generated PKGBUILDs");
    let publish_pos = aur_job
        .find("publish_pkg ")
        .expect("the aur job publishes the packages");
    assert!(
        sed_pos < guard_pos && guard_pos < publish_pos,
        "the hash guard must run after the sed rewrites and before publishing"
    );
}

#[cfg(unix)]
#[test]
fn aur_hash_guard_refuses_placeholders_and_accepts_rewritten_pkgbuilds() {
    let script = repo_root().join("scripts/check-aur-pkgbuild-hashes.sh");
    let run = |files: &[&Path]| {
        let mut command = Command::new("bash");
        command.arg(&script).args(files);
        command.output().unwrap()
    };
    let tmp = tempfile::tempdir().unwrap();
    let source = tmp.path().join("PKGBUILD.source");
    let bin = tmp.path().join("PKGBUILD.bin");
    let source_template = read_repo("packaging/aur/PKGBUILD");
    let bin_template = read_repo("packaging/aur/PKGBUILD-bin");
    assert!(
        source_template.contains("TAILWIND_SKIP"),
        "the fixture must keep the SKIP-named variable that a naive grep trips on"
    );

    std::fs::write(&source, &source_template).unwrap();
    std::fs::write(&bin, &bin_template).unwrap();
    let refused = run(&[&source, &bin]);
    assert!(
        !refused.status.success(),
        "unrewritten templates must be refused"
    );
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(stderr.contains("sha256sums=('SKIP')"), "{stderr}");
    assert!(stderr.contains("sha256sums_aarch64=('SKIP')"), "{stderr}");

    // The same rewrite the release job's sed performs.
    let hash = "a".repeat(64);
    let rewrite = |text: &str| {
        text.lines()
            .map(|line| match line.split_once("=('SKIP')") {
                Some((key, "")) if key.starts_with("sha256sums") => format!("{key}=('{hash}')"),
                _ => line.to_owned(),
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    std::fs::write(&source, rewrite(&source_template)).unwrap();
    std::fs::write(&bin, rewrite(&bin_template)).unwrap();
    let accepted = run(&[&source, &bin]);
    assert!(
        accepted.status.success(),
        "rewritten PKGBUILDs must pass: {}",
        String::from_utf8_lossy(&accepted.stderr)
    );

    // One placeholder left in one file is still a refusal.
    std::fs::write(
        &bin,
        rewrite(&bin_template).replacen(
            &format!("sha256sums_x86_64=('{hash}')"),
            "sha256sums_x86_64=('SKIP')",
            1,
        ),
    )
    .unwrap();
    assert!(!run(&[&source, &bin]).status.success());
}

#[test]
fn aur_packages_install_all_native_assets() {
    for path in ["packaging/aur/PKGBUILD", "packaging/aur/PKGBUILD-bin"] {
        let pkgbuild = read_repo(path);
        assert!(pkgbuild.contains("/usr/bin/ai-memory"), "{path}");
        assert!(pkgbuild.contains("/usr/share/ai-memory"), "{path}");
        assert!(
            pkgbuild.contains("/usr/lib/systemd/system/ai-memory.service"),
            "{path}"
        );
        assert!(
            pkgbuild.contains("/usr/lib/systemd/user/ai-memory.service"),
            "{path}"
        );
        assert!(
            pkgbuild.contains("/usr/lib/sysusers.d/ai-memory.conf"),
            "{path}"
        );
        assert!(
            pkgbuild.contains("/usr/lib/tmpfiles.d/ai-memory.conf"),
            "{path}"
        );
        assert!(pkgbuild.contains("etc/ai-memory/config.toml"), "{path}");
        assert!(pkgbuild.contains("etc/ai-memory/env"), "{path}");
        assert!(
            pkgbuild.contains("install -Dm0640 packaging/env/ai-memory.env"),
            "{path}"
        );
    }

    // The from-source PKGBUILD builds and runs `check()` on the AUR host.
    // Two things keep that green (see #677): `!lto` avoids the release-LTO
    // link step that OOM-killed the build on constrained AUR builders, and
    // pinning CARGO_HOME to the real registry before the HOME override lets
    // the `--frozen` check() resolve the packages build() already fetched.
    let src_pkgbuild = read_repo("packaging/aur/PKGBUILD");
    assert!(
        src_pkgbuild.contains("options=('!debug' '!lto')"),
        "from-source PKGBUILD must disable LTO to survive constrained AUR builders"
    );
    let cargo_home = src_pkgbuild
        .find("export CARGO_HOME=")
        .expect("check() must pin CARGO_HOME");
    let home_override = src_pkgbuild
        .find(r#"export HOME="$srcdir/test-home""#)
        .expect("check() must override HOME");
    assert!(
        cargo_home < home_override,
        "CARGO_HOME must be pinned to the real registry before HOME is repointed, \
         or --frozen check() cannot resolve the fetched packages"
    );

    let install = read_repo("packaging/aur/ai-memory.install");
    assert!(install.contains("sudo -u ai-memory ai-memory --data-dir /var/lib/ai-memory"));
    assert!(!install.contains("sudo ai-memory --data-dir /var/lib/ai-memory"));

    let bin_pkgbuild = read_repo("packaging/aur/PKGBUILD-bin");
    assert!(bin_pkgbuild.contains("source_x86_64"));
    assert!(bin_pkgbuild.contains("source_aarch64"));
    assert!(bin_pkgbuild.contains("linux-x86_64.tar.gz"));
    assert!(bin_pkgbuild.contains("linux-aarch64.tar.gz"));
}

#[test]
fn docker_source_build_uses_vendored_tailwind() {
    let dockerfile = read_repo("docker/Dockerfile");
    assert!(dockerfile.contains("cargo build --locked --release -p ai-memory-cli"));
    assert!(
        dockerfile.contains("COPY Cargo.toml Cargo.lock rust-toolchain.toml deny.toml LICENSE ./"),
        "the source builder must copy files embedded by ai-memory-cli"
    );
    assert!(
        dockerfile.contains("COPY CHANGELOG.md ./"),
        "the source builder must include bundled release notes"
    );
    assert!(
        !dockerfile.contains("TAILWIND"),
        "the vendored stylesheet is the default; the image build must not opt into a regeneration"
    );
}

/// The shipped compose templates are what an operator copies to a homelab
/// host holding bearer tokens and LLM keys. A mutable `:latest` tag on
/// ai-memory itself turns `docker compose pull` into an unreviewed upgrade,
/// and the release already publishes a versioned tag (`docs/deploy.md` says
/// to pin a version rather than `latest`); the templates should pin it
/// rather than track the floating tag.
#[test]
fn docker_compose_templates_do_not_track_latest() {
    let cargo = read_repo("Cargo.toml");
    let workspace_version = cargo
        .lines()
        .find_map(|line| line.strip_prefix("version = \""))
        .and_then(|rest| rest.strip_suffix('"'))
        .expect("workspace Cargo.toml has a version line");
    let release = read_repo("bin/release");
    for file in [
        "docker/docker-compose.prod.yml.example",
        "docker/compose.tls.caddy.yml",
        "docker/compose.tls.cloudflared.yml",
    ] {
        // `bin/release` rewrites the pin, or the release commit fails this
        // test the moment Cargo.toml is bumped.
        assert!(
            release.contains(&format!("$REPO_ROOT/{file}")),
            "bin/release must pin {file} to the release version"
        );
        let text = read_repo(file);
        let image_lines: Vec<&str> = text
            .lines()
            .map(str::trim)
            .filter(|line| line.starts_with("image:") && line.contains("akitaonrails/ai-memory"))
            .collect();
        assert_eq!(
            image_lines.len(),
            1,
            "{file} must name the ai-memory image exactly once: {image_lines:?}"
        );
        for trimmed in image_lines {
            assert!(
                !trimmed.ends_with(":latest"),
                "{file} tracks a mutable ai-memory tag: {trimmed}"
            );
            // The pinned tag must be the version the workspace ships, so
            // the template does not drift from Cargo.toml between releases.
            assert!(
                trimmed.ends_with(&format!(":{workspace_version}")),
                "{file} pins a tag that is not the workspace version: {trimmed}"
            );
        }
    }
}

/// The process-guard env seams (`AI_MEMORY_TEST_FORCE_SIBLING_PIDS`,
/// `AI_MEMORY_TEST_NO_PROCESS_GUARD`) exist so the destructive-command tests
/// can exercise the refusal path without a real sibling. They must not be
/// reachable in a release build: any process that can set an env var would
/// otherwise be able to switch the live-writer guard off.
#[test]
fn process_guard_test_seams_are_gated_to_debug_builds() {
    let source = read_repo("crates/ai-memory-cli/src/process_guard.rs");
    let code_lines: Vec<&str> = source
        .lines()
        .filter(|line| !line.trim().starts_with("//"))
        .collect();
    let joined = code_lines.join("\n");
    let mut seen_seam = false;
    for (idx, line) in code_lines.iter().enumerate() {
        if !line.contains("AI_MEMORY_TEST_") {
            continue;
        }
        seen_seam = true;
        // The gate sits in the enclosing statement, which rustfmt may wrap
        // over a few lines; look at the surrounding window.
        let start = idx.saturating_sub(4);
        let end = (idx + 2).min(code_lines.len());
        let window = code_lines[start..end].join("\n");
        assert!(
            window.contains("test_seams_enabled()"),
            "line {} reads a test seam without the debug-build gate:\n{window}",
            idx + 1
        );
    }
    assert!(seen_seam, "expected the process_guard seams to still exist");
    assert!(
        joined.matches("test_seams_enabled()").count() >= 2,
        "both seams must consult the debug-build gate"
    );
}

#[test]
fn docker_context_excludes_operator_deployment_files() {
    let dockerignore = read_repo(".dockerignore");
    let protected_suffix = concat!(
        "# Operator-specific deployment files. Keep this block last so a later negation\n",
        "# cannot re-include credentials or host configuration in the build context.\n",
        "/bin/deploy.env\n",
        "/docker/.env.production\n",
        "/docker/docker-compose.prod.yml\n",
    );

    assert!(
        dockerignore.ends_with(protected_suffix),
        "operator deployment exclusions must remain the final Docker ignore rules"
    );
}

#[test]
fn docker_publish_jobs_use_prebuilt_binaries() {
    let dockerfile = read_repo("docker/Dockerfile");
    assert!(dockerfile.contains("FROM runtime-base AS runtime-prebuilt-amd64"));
    assert!(dockerfile.contains("FROM runtime-base AS runtime-prebuilt-arm64"));
    assert!(dockerfile.contains("dist/docker/ai-memory-linux-x86_64/ai-memory"));
    assert!(dockerfile.contains("dist/docker/ai-memory-linux-aarch64/ai-memory"));

    let release = read_repo(".github/workflows/release.yml");
    assert!(release.contains("artifact: ai-memory-linux-x86_64"));
    assert!(release.contains("artifact: ai-memory-linux-aarch64"));
    assert!(release.contains("artifact: ai-memory-macos-aarch64"));
    assert!(release.contains("artifact: ai-memory-macos-x86_64"));
    assert!(release.contains("needs: [binary, android, macos, windows, rpm, validate-version]"));
    // The Android tarball reaches the release through the same ai-memory-*
    // artifact download as the other targets, not a second workflow.
    assert!(release.contains("name: ai-memory-android-aarch64"));
    assert!(release.contains("target: runtime-prebuilt-amd64"));
    assert!(release.contains("target: runtime-prebuilt-arm64"));

    let ci = read_repo(".github/workflows/ci.yml");
    assert!(ci.contains("ci-ai-memory-${{ matrix.artifact }}"));
    // The release-build matrix is a conditional expression since the
    // fast-CI split: Linux always, the macOS legs on full-ci/dispatch.
    // The full branch must keep every release artifact and runner.
    assert!(ci.contains(r#"{"artifact": "linux-x86_64", "runner": "ubuntu-22.04"}"#));
    assert!(ci.contains(r#"{"artifact": "macos-aarch64", "runner": "macos-15"}"#));
    assert!(ci.contains(r#"{"artifact": "macos-x86_64", "runner": "macos-15-intel"}"#));
    // and the reduced branch still builds the Linux artifact docker uses
    assert!(
        ci.matches(r#"{"artifact": "linux-x86_64", "runner": "ubuntu-22.04"}"#)
            .count()
            >= 2
    );
    assert!(ci.contains("--target runtime-prebuilt-amd64"));
}

/// The runtime image is distroless (#3124): no shell, so nothing the runtime
/// stages, the shipped Compose templates or the wrapper run inside it may need
/// one. The docker-smoke CI job proves the built image; this pins the sources.
#[test]
fn docker_runtime_is_distroless_and_needs_no_shell() {
    let dockerfile = read_repo("docker/Dockerfile");
    let runtime = dockerfile
        .split_once("AS runtime-base")
        .map(|(_, rest)| rest)
        .expect("Dockerfile has a runtime-base stage");
    let base_line = dockerfile
        .lines()
        .find(|line| line.ends_with("AS runtime-distroless"))
        .expect("Dockerfile names its distroless base");
    assert!(
        base_line.starts_with("FROM gcr.io/distroless/cc-debian12:nonroot@sha256:"),
        "the runtime base must be digest-pinned distroless: {base_line}"
    );
    assert!(
        dockerfile.contains("FROM runtime-distroless AS runtime-base"),
        "runtime-base must build on the distroless stage"
    );
    for forbidden in ["RUN ", "apt-get", "useradd", "/bin/sh", "CMD-SHELL"] {
        assert!(
            !runtime.contains(forbidden),
            "the runtime stages must not need a shell or package manager: {forbidden}"
        );
    }
    assert!(runtime.contains(r#"ENTRYPOINT ["/usr/bin/tini", "--", "/usr/local/bin/ai-memory"]"#));
    assert!(runtime.contains(r#"CMD ["/usr/local/bin/ai-memory", "healthcheck""#));
    assert!(runtime.contains("COPY --from=runtime-rootfs --chown=1000:1000 /rootfs-data /data"));
    assert_eq!(runtime.matches("USER ai-memory").count(), 3);
    assert!(dockerfile.contains("ai-memory:x:1000:1000:ai-memory:/data:/sbin/nologin"));

    for file in [
        "docker/docker-compose.yml",
        "docker/docker-compose.prod.yml.example",
        "docker/compose.tls.caddy.yml",
        "docker/compose.tls.cloudflared.yml",
        "docker/multiuser-test/compose.yml",
    ] {
        let compose = read_repo(file);
        for forbidden in ["CMD-SHELL", "sh -c", "/bin/sh", "curl ", "wget "] {
            assert!(
                !compose.contains(forbidden),
                "{file} must not run {forbidden:?} in the shell-free ai-memory image"
            );
        }
    }
    for wrapper in ["bin/ai-memory", "bin/ai-memory.ps1"] {
        assert!(
            !read_repo(wrapper).contains("--entrypoint"),
            "{wrapper} must not override the image entrypoint with a shell"
        );
    }
}

// Like run_wrapper_on_fake_macos's fake docker, but the wrapper is spawned with
// stdin on a pipe: the shape every `cat page.md | ai-memory write-page --body -`
// (and every CI/cron) invocation actually has.
#[cfg(unix)]
fn run_wrapper_with_piped_stdin(args: &[&str], stdin_payload: &str) -> String {
    use std::io::Write as _;

    let tmp = tempfile::tempdir().unwrap();
    let docker_args = tmp.path().join("docker-args.txt");
    let docker = tmp.path().join("docker");
    std::fs::write(
        &docker,
        format!(
            "#!/usr/bin/env bash\nprintf '%s\\n' \"$@\" > {}\n",
            shell_path(&docker_args)
        ),
    )
    .unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&docker, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    let mut child = shell_script_command(&repo_root().join("bin/ai-memory"))
        .args(args)
        .env("AI_MEMORY_DOCKER", shell_path(&docker))
        .env("AI_MEMORY_NO_VERSION_CHECK", "1")
        .env("AI_MEMORY_DATA_VOLUME", "test-ai-memory-data")
        .env("HOME", shell_path(tmp.path()))
        .env_remove("AI_MEMORY_SERVER_URL")
        .env_remove("CLAUDE_CONFIG_DIR")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .expect("stdin was piped")
        .write_all(stdin_payload.as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "wrapper failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    std::fs::read_to_string(docker_args).unwrap()
}

#[test]
fn docker_wrappers_keep_stdin_attached_independently_of_tty_allocation() {
    let posix = read_repo("bin/ai-memory");
    assert!(
        posix.contains("TTY_ARGS=(-i)"),
        "POSIX wrapper must attach stdin before inspecting terminal state"
    );
    assert!(
        posix.contains("TTY_ARGS+=(-t)"),
        "POSIX wrapper must add TTY allocation separately"
    );
    assert!(
        !posix.contains("TTY_ARGS=(-it)"),
        "combined flags can drop stdin when only stdout is redirected"
    );
    assert!(
        posix.contains("CLAUDE_CODE_SESSION_ID"),
        "POSIX wrapper must forward Claude's session id into the bridge container"
    );
    assert!(
        posix.contains("  MUSE_SESSION_ID \\"),
        "POSIX wrapper must forward Muse's session id into the bridge container"
    );
    assert!(posix.contains("git -C \"${PWD}\" rev-parse --show-toplevel"));
    assert!(posix.contains("AI_MEMORY_SCOPE_CWD=/scope${SCOPE_REL}"));
    assert!(posix.contains("${SCOPE_ROOT}:/scope:ro"));

    let powershell = read_repo("bin/ai-memory.ps1");
    assert!(
        powershell.contains("$DockerArgs = @(\"run\", \"--rm\", \"-i\")"),
        "PowerShell wrapper must attach stdin before inspecting console state"
    );
    assert!(
        powershell.contains("$DockerArgs += \"-t\""),
        "PowerShell wrapper must add TTY allocation separately"
    );
    assert!(
        !powershell.contains("$DockerArgs += \"-it\""),
        "PowerShell must not couple stdin attachment to TTY allocation"
    );
    assert!(
        powershell.contains("\"CLAUDE_CODE_SESSION_ID\""),
        "PowerShell wrapper must forward Claude's session id into the bridge container"
    );
    assert!(
        powershell.contains("\"MUSE_SESSION_ID\""),
        "PowerShell wrapper must forward Muse's session id into the bridge container"
    );
    assert!(powershell.contains("AI_MEMORY_SCOPE_CWD=$ScopeCwd"));
    assert!(powershell.contains("${ScopeRoot}:/scope:ro"));
}

#[cfg(unix)]
#[test]
fn posix_wrapper_auto_selects_podman_when_docker_is_unavailable() {
    let tmp = tempfile::tempdir().unwrap();
    let podman_args = tmp.path().join("podman-args.txt");
    let scripts = [
        (
            "podman",
            format!(
                "#!/bin/bash\n\
                 if [ \"${{1:-}}\" = info ]; then\n\
                 \x20 printf '[name=seccomp]\\n'\n\
                 \x20 exit 0\n\
                 fi\n\
                 printf '%s\\n' \"$@\" > {}\n",
                shell_path(&podman_args)
            ),
        ),
        (
            "id",
            "#!/bin/bash\ncase \"$1\" in -u) printf '1000\\n' ;; -g) printf '1000\\n' ;; esac\n"
                .to_owned(),
        ),
        ("uname", "#!/bin/bash\nprintf 'Linux\\n'\n".to_owned()),
        (
            "getenforce",
            "#!/bin/bash\nprintf 'Disabled\\n'\n".to_owned(),
        ),
        (
            "grep",
            "#!/bin/bash\n\
             pattern=\"${@: -1}\"\n\
             input=\"\"\n\
             while IFS= read -r line; do input=\"${input}${line}\"; done\n\
             case \"${input}\" in *\"${pattern}\"*) exit 0 ;; *) exit 1 ;; esac\n"
                .to_owned(),
        ),
    ];
    for (name, body) in scripts {
        let path = tmp.path().join(name);
        std::fs::write(&path, body).unwrap();
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    let output = Command::new("/bin/bash")
        .arg(repo_root().join("bin/ai-memory"))
        .arg("status")
        .env("PATH", tmp.path())
        .env("HOME", tmp.path())
        .env("AI_MEMORY_NO_TTY", "1")
        .env("AI_MEMORY_NO_VERSION_CHECK", "1")
        .env("AI_MEMORY_DATA_VOLUME", "test-ai-memory-data")
        .env_remove("AI_MEMORY_DOCKER")
        .env_remove("AI_MEMORY_IMAGE")
        .env_remove("AI_MEMORY_SERVER_URL")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "wrapper failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let args = std::fs::read_to_string(podman_args).unwrap();
    let flags: Vec<_> = args.lines().collect();
    assert_eq!(
        flags.first(),
        Some(&"run"),
        "Podman was not invoked: {args}"
    );
    assert!(
        flags.contains(&"docker.io/akitaonrails/ai-memory:latest"),
        "default image must not require Podman short-name resolution: {args}"
    );
}

const WRAPPER_FORWARDED_PROVIDER_KEYS: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_OAUTH_TOKEN",
    "OPENAI_API_KEY",
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "VOYAGE_API_KEY",
    "COPILOT_GITHUB_TOKEN",
    "GITHUB_COPILOT_API_TOKEN",
    "COPILOT_API_URL",
    "LLM_API_KEY",
    "AI_MEMORY_LLM_API_KEY_FILE",
    "EMBEDDING_API_KEY",
    "OPENCODE_API_KEY",
    "AWS_BEARER_TOKEN_BEDROCK",
    "AWS_REGION",
    "AWS_DEFAULT_REGION",
    // Vertex AI (#3122).
    "GOOGLE_APPLICATION_CREDENTIALS",
    "GOOGLE_CLOUD_PROJECT",
    "GOOGLE_CLOUD_LOCATION",
    "CLOUDSDK_CONFIG",
];

#[test]
fn wrapper_forwards_every_supported_provider_api_key() {
    // The wrapper runs the server in a container, so any provider credential
    // the operator exports must be on the `-e` forwarding allowlist or it
    // never reaches the process and the provider reports "not configured".
    // Gemini/Google were missing while every other provider key was
    // forwarded (#698), so the guard names each key the config layer reads.
    let wrapper = read_repo("bin/ai-memory");
    for key in WRAPPER_FORWARDED_PROVIDER_KEYS {
        assert!(
            wrapper.contains(&format!("  {key} \\")),
            "wrapper must forward {key} into the container"
        );
    }
}

#[test]
fn powershell_wrapper_forwards_every_supported_provider_api_key() {
    // Same contract as the POSIX wrapper: Docker Desktop on Windows still
    // runs the CLI inside a Linux helper, so a host-exported Gemini /
    // Copilot / OpenCode key that is not on this allowlist never reaches
    // Config::load and the provider reports "not configured".
    let wrapper = read_repo("bin/ai-memory.ps1");
    let allowlist = wrapper
        .split_once("foreach ($Name in @(")
        .and_then(|(_, rest)| rest.split_once(")) {"))
        .map(|(allowlist, _)| allowlist)
        .expect("PowerShell wrapper env allowlist");
    for key in WRAPPER_FORWARDED_PROVIDER_KEYS {
        assert!(
            allowlist
                .lines()
                .any(|line| line.trim() == format!("\"{key}\",")
                    || line.trim() == format!("\"{key}\"")),
            "PowerShell wrapper must list {key} in the helper env allowlist"
        );
    }
    for key in [
        "AI_MEMORY_COPILOT_CLIENT_ID",
        "AI_MEMORY_WORKSTREAM_ID",
        "AI_MEMORY_MESSAGING__ENVIRONMENT",
        "AI_MEMORY_LANGUAGE",
        "CLAUDE_CONFIG_DIR",
        "CODEX_HOME",
        "COPILOT_HOME",
        "GEMINI_CLI_HOME",
        "GROK_HOME",
        "JUNIE_HOME",
        "KIMI_CODE_HOME",
        "KIRO_HOME",
        "HERMES_HOME",
        "HERMES_DATA_DIR_SUFFIX",
        "PRIME_AGENT_CODING_AGENT_DIR",
        "CLINE_MCP_SETTINGS_PATH",
        "MINIMAX_DATA_DIR",
        "ATOMCODE_HOME",
        "QWEN_HOME",
        "QWEN_RUNTIME_DIR",
        "OMP_PROFILE",
        "PI_PROFILE",
        "PI_CODING_AGENT_DIR",
        "PI_CONFIG_DIR",
    ] {
        assert!(
            allowlist
                .lines()
                .any(|line| line.trim() == format!("\"{key}\",")
                    || line.trim() == format!("\"{key}\"")),
            "PowerShell wrapper must list {key} in the helper env allowlist"
        );
    }
}

#[test]
fn docker_wrappers_share_the_same_agent_relocation_allowlist() {
    let expected_path_relocation_vars = [
        "CLAUDE_CONFIG_DIR",
        "CODEX_HOME",
        "COPILOT_HOME",
        "GEMINI_CLI_HOME",
        "GROK_HOME",
        "JUNIE_HOME",
        "KIMI_CODE_HOME",
        "KIRO_HOME",
        "HERMES_HOME",
        "PRIME_AGENT_CODING_AGENT_DIR",
        "CLINE_MCP_SETTINGS_PATH",
        "MINIMAX_DATA_DIR",
        "ATOMCODE_HOME",
        "QWEN_HOME",
        "QWEN_RUNTIME_DIR",
        "PI_CODING_AGENT_DIR",
        // Not agent roots, but host paths the Linux helper must see as
        // /host-home/... all the same (#3122).
        "GOOGLE_APPLICATION_CREDENTIALS",
        "CLOUDSDK_CONFIG",
    ];
    let expected_name_only_relocation_vars = [
        "HERMES_DATA_DIR_SUFFIX",
        "OMP_PROFILE",
        "PI_PROFILE",
        "PI_CONFIG_DIR",
    ];
    let expected_all_relocation_vars = [
        "CLAUDE_CONFIG_DIR",
        "CODEX_HOME",
        "COPILOT_HOME",
        "GEMINI_CLI_HOME",
        "GROK_HOME",
        "JUNIE_HOME",
        "KIMI_CODE_HOME",
        "KIRO_HOME",
        "HERMES_HOME",
        "HERMES_DATA_DIR_SUFFIX",
        "PRIME_AGENT_CODING_AGENT_DIR",
        "CLINE_MCP_SETTINGS_PATH",
        "MINIMAX_DATA_DIR",
        "ATOMCODE_HOME",
        "QWEN_HOME",
        "QWEN_RUNTIME_DIR",
        "OMP_PROFILE",
        "PI_PROFILE",
        "PI_CODING_AGENT_DIR",
        "PI_CONFIG_DIR",
    ];

    let posix = read_repo("bin/ai-memory");
    let posix_env_loop = posix
        .split_once("ENV_ARGS=()\nfor var in \\\n")
        .and_then(|(_, rest)| rest.split_once("\ndo\n"))
        .map(|(body, _)| body)
        .expect("POSIX wrapper ENV_ARGS loop");
    let posix_vars: Vec<&str> = posix_env_loop
        .lines()
        .map(|line| line.trim().trim_end_matches('\\').trim())
        .filter(|line| !line.is_empty())
        .collect();

    let powershell = read_repo("bin/ai-memory.ps1");
    let ps1_allowlist = powershell
        .split_once("foreach ($Name in @(")
        .and_then(|(_, rest)| rest.split_once(")) {"))
        .map(|(body, _)| body)
        .expect("PowerShell wrapper env allowlist");
    let ps1_vars: Vec<&str> = ps1_allowlist
        .lines()
        .filter_map(|line| {
            let item = line.trim().trim_end_matches(',').trim();
            item.strip_prefix('"')?.strip_suffix('"')
        })
        .collect();

    // `bin/ai-memory.ps1` sets `AI_MEMORY_HOOK_PLATFORM=windows` and
    // `AI_MEMORY_HOOKS_HOST_ROOT=...` unconditionally in `$DockerArgs`; every
    // other variable in `ENV_ARGS` must match `bin/ai-memory.ps1` in order.
    let posix_minus_hook_defaults: Vec<&str> = posix_vars
        .iter()
        .copied()
        .filter(|name| {
            !matches!(
                *name,
                "AI_MEMORY_HOOK_PLATFORM" | "AI_MEMORY_HOOKS_HOST_ROOT"
            )
        })
        .collect();
    assert_eq!(
        posix_minus_hook_defaults, ps1_vars,
        "POSIX and PowerShell wrapper env allowlists drifted"
    );

    // Keep host desktop XDG_CONFIG_HOME out of both wrappers so Linux helper
    // defaults never change unexpectedly when XDG_CONFIG_HOME is exported.
    assert!(!posix_vars.contains(&"XDG_CONFIG_HOME"));
    assert!(!ps1_vars.contains(&"XDG_CONFIG_HOME"));

    for var in expected_all_relocation_vars {
        assert!(
            posix_vars.contains(&var) && ps1_vars.contains(&var),
            "both wrappers must forward relocation variable {var}"
        );
    }

    let mapped_body = powershell
        .split_once("$HomeMappedRelocationVars = @(")
        .and_then(|(_, rest)| rest.split_once(')'))
        .map(|(body, _)| body)
        .expect("PowerShell $HomeMappedRelocationVars list");
    let mapped_vars: Vec<&str> = mapped_body
        .lines()
        .filter_map(|line| {
            let item = line.trim().trim_end_matches(',').trim();
            item.strip_prefix('"')?.strip_suffix('"')
        })
        .collect();
    assert_eq!(
        mapped_vars, expected_path_relocation_vars,
        "PowerShell $HomeMappedRelocationVars must list every path-valued relocation variable"
    );
    for var in expected_name_only_relocation_vars {
        assert!(
            !mapped_vars.contains(&var),
            "name-only relocation variable {var} must not be rewritten as a path"
        );
    }
    assert!(
        powershell.contains("\"$Name=/host-home$RelocSuffix\"")
            && powershell.contains("\"$Name=/host-home\""),
        "PowerShell wrapper must rewrite $HOME-rooted relocation paths into /host-home"
    );
}

#[test]
fn docker_wrappers_mount_external_archive_dirs_and_verify_host_writes_contract() {
    let posix = read_repo("bin/ai-memory");
    assert!(
        posix.contains("${HOST_ARCHIVE_DIR}:/host-archive:ro")
            && posix.contains("${HOST_ARCHIVE_DIR}:/host-archive"),
        "POSIX wrapper must mount external archive parent dirs at /host-archive (:ro for readers)"
    );
    assert!(
        posix.contains("install-instructions | install-skills | uninstall | backup | backup-agents | export-okf | restore-agents)"),
        "POSIX wrapper must include export-okf in WRITES_HOST_FILES"
    );
    assert!(
        posix.contains("[ ! -s \"${EXPECTED_HOST_ARCHIVE}\" ]"),
        "POSIX wrapper must verify non-empty host archive output after container exit"
    );

    let powershell = read_repo("bin/ai-memory.ps1");
    assert!(
        powershell.contains("${HostArchiveDir}:/host-archive:ro")
            && powershell.contains("${HostArchiveDir}:/host-archive"),
        "PowerShell wrapper must mount host archive parent dirs at /host-archive (:ro for readers)"
    );
    assert!(
        powershell.contains("(Get-Item -LiteralPath $ExpectedHostArchive).Length -le 0"),
        "PowerShell wrapper must verify non-empty host archive output after container exit"
    );
}

#[cfg(unix)]
#[test]
fn posix_wrapper_mounts_external_archive_dirs_and_verifies_host_output() {
    let fake_home = tempfile::tempdir().unwrap();
    let work_root = tempfile::tempdir().unwrap();
    let work_sub = work_root.path().join("subdir");
    std::fs::create_dir_all(&work_sub).unwrap();
    let ext_tmp = tempfile::tempdir().unwrap();
    let canon_ext = std::fs::canonicalize(ext_tmp.path()).unwrap();
    let canon_work_root = std::fs::canonicalize(work_root.path()).unwrap();

    let bin_dir = tempfile::tempdir().unwrap();
    let docker_args_file = bin_dir.path().join("docker-args.txt");
    let docker = bin_dir.path().join("docker");
    // Fake docker records argv and, in the default case,
    // simulates writing a gzip archive into the bind-mounted /host-archive dir
    // (or directly to the host path when inside $HOME / $PWD).
    std::fs::write(
        &docker,
        "#!/usr/bin/env bash\n\
         set -euo pipefail\n\
         if [ \"${1:-}\" = info ]; then\n\
           printf '[name=seccomp,profile=default]\\n'\n\
           exit 0\n\
         fi\n\
         printf '%s\\n' \"$@\" >\"${AI_MEMORY_TEST_DOCKER_ARGS}\"\n\
         if [ \"${AI_MEMORY_TEST_BACKUP_RESULT}\" = engine-error ]; then exit 125; fi\n\
         if [ \"${AI_MEMORY_TEST_BACKUP_RESULT}\" = exit-42 ]; then exit 42; fi\n\
         if [ \"${AI_MEMORY_TEST_BACKUP_RESULT}\" = empty ]; then\n\
           for a in \"$@\"; do\n\
             if [ \"$a\" = AI_MEMORY_WRAPPER_EMPTY_BACKUP_STATUS=1 ]; then exit 42; fi\n\
           done\n\
           exit 0\n\
         fi\n\
         if [ \"${AI_MEMORY_TEST_BACKUP_RESULT}\" = unshared ]; then\n\
           exit 0\n\
         fi\n\
         host_archive_dir=\"\"\n\
         prev=\"\"\n\
         dest=\"\"\n\
         for a in \"$@\"; do\n\
           if [ \"$prev\" = \"-v\" ]; then\n\
             case \"$a\" in\n\
               *:/host-archive) host_archive_dir=\"${a%:/host-archive}\" ;;\n\
             esac\n\
           fi\n\
           if [ \"$prev\" = \"--project\" ]; then\n\
             prev=\"\"\n\
             continue\n\
           fi\n\
           case \"$a\" in\n\
             --to=*) dest=\"${a#--to=}\" ;;\n\
             -o=*) dest=\"${a#-o=}\" ;;\n\
             --*)\n\
               if [ \"$prev\" = \"--to\" ] || [ \"$prev\" = \"-o\" ]; then dest=\"$a\"; fi\n\
               ;;\n\
             -o?*) dest=\"${a#-o}\" ;;\n\
             *)\n\
               if [ \"$prev\" = \"--to\" ] || [ \"$prev\" = \"-o\" ]; then dest=\"$a\"; fi\n\
               ;;\n\
           esac\n\
           prev=\"$a\"\n\
         done\n\
         case \"$dest\" in\n\
           /host-archive/*)\n\
             if [ -n \"$host_archive_dir\" ]; then\n\
               printf 'gzip-bytes' >\"${host_archive_dir}/${dest#/host-archive/}\"\n\
             fi\n\
             ;;\n\
         esac\n\
         exit 0\n",
    )
    .unwrap();
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&docker, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    let run_case = |args: &[&str], backup_result: &str| -> (std::process::Output, String) {
        let _ = std::fs::remove_file(&docker_args_file);
        let output = shell_script_command(&repo_root().join("bin/ai-memory"))
            .current_dir(&work_sub)
            .args(args)
            .env("AI_MEMORY_DOCKER", &docker)
            .env("AI_MEMORY_TEST_DOCKER_ARGS", &docker_args_file)
            .env("AI_MEMORY_TEST_BACKUP_RESULT", backup_result)
            .env("AI_MEMORY_NO_TTY", "1")
            .env("AI_MEMORY_NO_VERSION_CHECK", "1")
            .env("AI_MEMORY_DATA_VOLUME", "test-ai-memory-data")
            .env("HOME", fake_home.path())
            .env_remove("AI_MEMORY_SERVER_URL")
            .env_remove("AI_MEMORY_DATA_DIR")
            .output()
            .unwrap();
        let recorded = std::fs::read_to_string(&docker_args_file).unwrap_or_default();
        (output, recorded)
    };

    // 1. Writer subcommands targeting external /tmp paths (all flag spellings) + ../ escape.
    let snap = ext_tmp.path().join("snap.tar.gz");
    let (out, recorded) = run_case(&["backup", "--to", &snap.to_string_lossy()], "write");
    assert!(
        out.status.success(),
        "backup --to /tmp/... failed: stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        recorded.contains(&format!("-v\n{}:/host-archive\n", canon_ext.display())),
        "expected rw /host-archive mount; got {recorded}"
    );
    assert!(
        recorded.contains("--to\n/host-archive/snap.tar.gz"),
        "expected --to rewritten to /host-archive/snap.tar.gz; got {recorded}"
    );
    assert!(snap.metadata().unwrap().len() > 0);

    // A locale before the command must not send the archive to the disposable
    // container filesystem or bypass verification on the host.
    let localized = ext_tmp.path().join("localized.tar.gz");
    let (out, recorded) = run_case(
        &[
            "--language=es-AR",
            "backup",
            "--to",
            &localized.to_string_lossy(),
        ],
        "write",
    );
    assert!(out.status.success());
    assert!(recorded.contains("--language=es-AR\nbackup\n--to\n/host-archive/localized.tar.gz"));
    assert!(localized.metadata().unwrap().len() > 0);

    let okf = ext_tmp.path().join("okf.tar.gz");
    let (out, recorded) = run_case(
        &[
            "export-okf",
            "--project",
            "-o",
            &format!("-o={}", okf.display()),
        ],
        "write",
    );
    assert!(
        out.status.success(),
        "export-okf -o=... failed: stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        recorded.contains("--project\n-o\n-o=/host-archive/okf.tar.gz"),
        "value of --project must be skipped and -o= rewritten; got {recorded}"
    );
    assert!(okf.metadata().unwrap().len() > 0);

    let inline_short = ext_tmp.path().join("inline.tar.gz");
    let (out, recorded) = run_case(
        &["backup-agents", &format!("-o{}", inline_short.display())],
        "write",
    );
    assert!(out.status.success());
    assert!(
        recorded.contains("-o/host-archive/inline.tar.gz"),
        "expected -o<path> rewritten; got {recorded}"
    );
    assert!(inline_short.metadata().unwrap().len() > 0);

    let (out, recorded) = run_case(&["backup", "--to=../escaped.tar.gz"], "write");
    assert!(out.status.success());
    assert!(
        recorded.contains(&format!(
            "-v\n{}:/host-archive\n",
            canon_work_root.display()
        )),
        "expected ../ path escaping /work to mount canonical parent; got {recorded}"
    );
    assert!(recorded.contains("--to=/host-archive/escaped.tar.gz"));
    assert!(work_root.path().join("escaped.tar.gz").exists());

    // 2. Simulated unshared VM / remote DOCKER_HOST: container exits 0 without
    // creating the host file -> wrapper MUST exit non-zero naming the host path.
    let unshared = ext_tmp.path().join("unshared.tar.gz");
    let (out, _) = run_case(&["backup", "--to", &unshared.to_string_lossy()], "unshared");
    assert!(
        !out.status.success(),
        "unshared/remote daemon leaving host archive absent must fail"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains(&canon_ext.join("unshared.tar.gz").display().to_string()),
        "diagnostic must name the missing host archive path; got {stderr}"
    );

    let empty = ext_tmp.path().join("empty.tar.gz");
    let empty_args = ["backup-agents", "--to", &empty.to_string_lossy()];
    let (out, _) = run_case(&empty_args, "empty");
    assert!(out.status.success(), "{out:?}");
    assert!(!empty.exists());
    let (out, _) = run_case(&empty_args, "unshared");
    assert_eq!(
        out.status.code(),
        Some(1),
        "old image did not write an archive"
    );
    let (out, _) = run_case(&empty_args, "engine-error");
    assert_eq!(out.status.code(), Some(125));

    // In-$PWD target (NEEDS_ARCHIVE_MOUNT=0, EXPECTED_HOST_ARCHIVE set) also succeeds on empty selection.
    let (out, recorded) = run_case(&["backup-agents", "--to", "./empty-local.tar.gz"], "empty");
    assert!(out.status.success(), "{out:?}");
    assert!(!recorded.contains("/host-archive"));
    assert!(recorded.contains("AI_MEMORY_WRAPPER_EMPTY_BACKUP_STATUS=1"));
    assert!(!work_sub.join("empty-local.tar.gz").exists());

    // Negative control: REPORT_EMPTY_BACKUP is scoped strictly to backup-agents; backup --to exiting 42 stays 42.
    let (out, recorded) = run_case(&["backup", "--to", &empty.to_string_lossy()], "exit-42");
    assert_eq!(out.status.code(), Some(42));
    assert!(!recorded.contains("AI_MEMORY_WRAPPER_EMPTY_BACKUP_STATUS"));

    // backup-agents --dry-run creates no file by design, so exit 0 is preserved.
    let dry = ext_tmp.path().join("dry.tar.gz");
    let (out, recorded) = run_case(
        &["backup-agents", "--dry-run", "--to", &dry.to_string_lossy()],
        "empty",
    );
    assert!(
        out.status.success(),
        "backup-agents --dry-run must not fail host archive check: {stderr}"
    );
    assert!(recorded.contains("--to\n/host-archive/dry.tar.gz"));
    assert!(!recorded.contains("AI_MEMORY_WRAPPER_EMPTY_BACKUP_STATUS"));

    // Previewing an archive in a yet-to-be-created directory can still list assets.
    let preview_path = "./new/snapshot.tar.gz";
    let (out, recorded) = run_case(
        &["backup-agents", "--dry-run", "--to", preview_path],
        "empty",
    );
    assert!(
        out.status.success(),
        "backup-agents preview rejected a missing output parent: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(recorded.contains("--to\n./new/snapshot.tar.gz"));
    assert!(!recorded.contains(":/host-archive"));
    assert!(!work_sub.join("new").exists());

    // 3. Intentional /data container path stays untouched and skips host check.
    let (out, recorded) = run_case(&["backup", "--to", "/data/snap.tar.gz"], "unshared");
    assert!(
        out.status.success(),
        "/data/snap.tar.gz must succeed without host post-check: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        !recorded.contains("/host-archive"),
        "/data path must not mount /host-archive; got {recorded}"
    );
    assert!(
        recorded.contains("--to\n/data/snap.tar.gz"),
        "/data path must stay untouched; got {recorded}"
    );

    // 4. Reader subcommands mount external parent read-only (:ro).
    let (out, recorded) = run_case(
        &["restore", "--from", &snap.to_string_lossy(), "--force"],
        "unshared",
    );
    assert!(out.status.success());
    assert!(
        recorded.contains(&format!("-v\n{}:/host-archive:ro\n", canon_ext.display())),
        "restore must mount external archive parent :ro; got {recorded}"
    );
    assert!(recorded.contains("--from\n/host-archive/snap.tar.gz"));

    let (out, recorded) = run_case(
        &["restore-agents", "-i", &inline_short.to_string_lossy()],
        "unshared",
    );
    assert!(out.status.success());
    assert!(recorded.contains(&format!("-v\n{}:/host-archive:ro\n", canon_ext.display())));
    assert!(recorded.contains("-i\n/host-archive/inline.tar.gz"));

    // 5. Invalid targets fail fast before invoking docker run.
    for bad in [
        ext_tmp
            .path()
            .join("missing-parent/snap.tar.gz")
            .display()
            .to_string(),
        format!("{}/", ext_tmp.path().display()),
        ext_tmp.path().display().to_string(),
        "/root-level-snap.tar.gz".to_owned(),
    ] {
        let (out, recorded) = run_case(&["backup", "--to", &bad], "write");
        assert!(
            !out.status.success(),
            "bad archive target {bad} must fail fast"
        );
        assert!(
            !recorded.starts_with("run\n"),
            "bad archive target {bad} must not invoke docker run; got {recorded}"
        );
    }
}

/// `$HOME` can carry an 8.3 short name (`C:\Users\RUNNER~1`) while the working
/// directory, archive and agent home paths use another spelling; all of them
/// are under home.
#[cfg(windows)]
#[test]
fn powershell_wrapper_recognizes_paths_under_an_8_3_short_home() {
    use std::os::windows::process::CommandExt as _;

    let root = tempfile::tempdir().unwrap();
    let long_root = root.path().join("root with a long name");
    let long_home = long_root.join("home with a long name");
    let project = long_home.join("project");
    std::fs::create_dir_all(&project).unwrap();
    let short_path = |path: &Path| {
        let short = Command::new("cmd")
            .raw_arg(format!(
                r#"/d /s /c "for %I in ("{}") do @echo %~sI""#,
                path.display()
            ))
            .output()
            .unwrap();
        String::from_utf8(short.stdout).unwrap().trim().to_owned()
    };
    let short_home = short_path(&long_home);
    if !short_home.rsplit('\\').next().unwrap().contains('~') {
        return; // The volume does not create short names.
    }

    let args_file = root.path().join("docker-args.txt");
    let docker = root.path().join("docker.cmd");
    std::fs::write(
        &docker,
        "@echo off\r\n>\"%AI_MEMORY_TEST_DOCKER_ARGS%\" echo %*\r\n",
    )
    .unwrap();
    std::fs::write(project.join("snapshot.tar.gz"), b"backup fixture").unwrap();

    // A path can also mix spellings: a short `TEMP` with long names below it.
    let mixed_home = Path::new(&short_path(&long_root)).join("home with a long name");
    // The working directory can arrive in either spelling too.
    let short_project = PathBuf::from(short_path(&project));
    let cases = [long_home.as_path(), Path::new(&short_home), &mixed_home]
        .into_iter()
        .map(|home| (home, project.as_path()))
        .chain([(long_home.as_path(), short_project.as_path())]);
    for (home, cwd) in cases {
        let archive = home.join("project").join("snapshot.tar.gz");
        let out = Command::new(ai_memory_test_support::powershell_exe())
            .args(["-NoLogo", "-NoProfile", "-NonInteractive"])
            .args(["-ExecutionPolicy", "Bypass", "-File"])
            .arg(repo_root().join("bin/ai-memory.ps1"))
            .args(["backup", "--to"])
            .arg(&archive)
            .current_dir(cwd)
            .env("HOME", &short_home)
            .env("USERPROFILE", &short_home)
            .env("HOMEDRIVE", &short_home[..2])
            .env("HOMEPATH", &short_home[2..])
            .env("AI_MEMORY_DOCKER", &docker)
            .env("AI_MEMORY_TEST_DOCKER_ARGS", &args_file)
            .env("AI_MEMORY_DATA_VOLUME", "test-ai-memory-data")
            .env("CODEX_HOME", home.join(".codex"))
            .env("CLAUDE_CONFIG_DIR", home.join("pending").join("claude"))
            .env_remove("AI_MEMORY_DATA_DIR")
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let recorded = std::fs::read_to_string(&args_file).unwrap();
        assert!(
            recorded.contains("CODEX_HOME=/host-home/.codex"),
            "{recorded}"
        );
        assert!(
            recorded.contains("CLAUDE_CONFIG_DIR=/host-home/pending/claude"),
            "{recorded}"
        );
        assert!(!long_home.join(".codex").exists());
        assert!(!long_home.join("pending").exists());
        assert!(
            recorded.contains("/host-home/project/snapshot.tar.gz"),
            "{}: {recorded}",
            archive.display()
        );
        assert!(!recorded.contains("/host-archive"), "{recorded}");
        assert!(
            recorded.contains("AI_MEMORY_SCOPE_CWD=/host-home/project"),
            "{}: {recorded}",
            cwd.display()
        );
    }
}

#[test]
fn powershell_wrapper_mounts_external_archive_dirs_and_verifies_host_output() {
    #[cfg(windows)]
    let ps = ai_memory_test_support::powershell_exe();
    #[cfg(not(windows))]
    let ps = {
        let available = Command::new("pwsh")
            .args([
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "exit 0",
            ])
            .output()
            .is_ok_and(|out| out.status.success());
        if !available {
            return;
        }
        "pwsh"
    };

    let ext_tmp = tempfile::tempdir().unwrap();
    let work_dir = tempfile::tempdir().unwrap();
    let bin_dir = tempfile::tempdir().unwrap();
    // The temp dir sits under the real home on Windows, so `ext_tmp` is only
    // outside home when the wrapper gets a home of its own.
    let home_dir = tempfile::tempdir().unwrap();
    let use_test_home = |cmd: &mut Command, path: &Path| {
        cmd.env("HOME", path).env("USERPROFILE", path);
        #[cfg(windows)]
        {
            let home = path.to_str().unwrap();
            cmd.env("HOMEDRIVE", &home[..2]).env("HOMEPATH", &home[2..]);
        }
    };
    // Windows PowerShell can expand an 8.3 temp path (RUNNER~1) when the
    // wrapper calls GetFullPath on the archive. Apply the same conversion
    // to the test home so both sides of the prefix check use one spelling.
    let mut home = Command::new(ps);
    use_test_home(&mut home, home_dir.path());
    let home = home
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)\n[Console]::Write([IO.Path]::GetFullPath($HOME))",
        ])
        .output()
        .unwrap();
    assert!(home.status.success(), "{home:?}");
    let home = PathBuf::from(String::from_utf8(home.stdout).unwrap());

    let docker_args_file = bin_dir.path().join("docker-args.txt");
    #[cfg(windows)]
    let docker = {
        let script = bin_dir.path().join("docker.cmd");
        std::fs::write(
            &script,
            "@echo off\r\n\
             >\"%AI_MEMORY_TEST_DOCKER_ARGS%\" echo %*\r\n\
             if \"%AI_MEMORY_TEST_BACKUP_RESULT%\"==\"engine-error\" exit /b 125\r\n\
             if \"%AI_MEMORY_TEST_BACKUP_RESULT%\"==\"exit-42\" exit /b 42\r\n\
             if \"%AI_MEMORY_TEST_BACKUP_RESULT%\"==\"empty\" (\r\n\
               findstr /C:\"AI_MEMORY_WRAPPER_EMPTY_BACKUP_STATUS=1\" \"%AI_MEMORY_TEST_DOCKER_ARGS%\" >nul\r\n\
               if not errorlevel 1 exit /b 42\r\n\
             )\r\n\
             exit /b 0\r\n",
        )
        .unwrap();
        script
    };
    #[cfg(not(windows))]
    let docker = {
        use std::os::unix::fs::PermissionsExt as _;
        let script = bin_dir.path().join("docker");
        std::fs::write(
            &script,
            "#!/usr/bin/env bash\n\
             printf '%s\\n' \"$@\" >\"$AI_MEMORY_TEST_DOCKER_ARGS\"\n\
             if [ \"$AI_MEMORY_TEST_BACKUP_RESULT\" = engine-error ]; then exit 125; fi\n\
             if [ \"$AI_MEMORY_TEST_BACKUP_RESULT\" = exit-42 ]; then exit 42; fi\n\
             if [ \"$AI_MEMORY_TEST_BACKUP_RESULT\" = empty ]; then\n\
               for a in \"$@\"; do\n\
                 if [ \"$a\" = AI_MEMORY_WRAPPER_EMPTY_BACKUP_STATUS=1 ]; then exit 42; fi\n\
               done\n\
             fi\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        script
    };

    let run_ps1 = |args: &[&str], backup_result: &str| -> (std::process::Output, String) {
        let _ = std::fs::remove_file(&docker_args_file);
        let mut cmd = Command::new(ps);
        #[cfg(windows)]
        cmd.args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
        ]);
        #[cfg(not(windows))]
        cmd.args(["-NoLogo", "-NoProfile", "-NonInteractive", "-File"]);
        use_test_home(&mut cmd, &home);
        let out = cmd
            .current_dir(work_dir.path())
            .arg(repo_root().join("bin/ai-memory.ps1"))
            .args(args)
            .env("AI_MEMORY_DOCKER", &docker)
            .env("AI_MEMORY_TEST_DOCKER_ARGS", &docker_args_file)
            .env("AI_MEMORY_TEST_BACKUP_RESULT", backup_result)
            .env("AI_MEMORY_DATA_VOLUME", "test-ai-memory-data")
            .env_remove("AI_MEMORY_DATA_DIR")
            .output()
            .unwrap();
        let recorded = std::fs::read_to_string(&docker_args_file).unwrap_or_default();
        (out, recorded)
    };

    // Unshared/remote daemon exiting 0 without creating the host archive fails.
    let unshared = ext_tmp.path().join("unshared.tar.gz");
    let (out, recorded) = run_ps1(&["backup", "--to", &unshared.to_string_lossy()], "unshared");
    assert!(
        !out.status.success(),
        "PowerShell wrapper must fail when host archive is absent after exit 0"
    );
    assert!(
        recorded.contains(":/host-archive") && recorded.contains("/host-archive/unshared.tar.gz"),
        "PowerShell wrapper must mount /host-archive and rewrite --to; got {recorded}"
    );

    let empty = ext_tmp.path().join("empty.tar.gz");
    let empty_args = ["backup-agents", "--to", &empty.to_string_lossy()];
    let (out, _) = run_ps1(&empty_args, "empty");
    assert!(out.status.success(), "{out:?}");
    assert!(!empty.exists());
    let (out, _) = run_ps1(&empty_args, "unshared");
    assert_eq!(
        out.status.code(),
        Some(1),
        "old image did not write an archive"
    );
    let (out, _) = run_ps1(&empty_args, "engine-error");
    assert_eq!(out.status.code(), Some(125));

    let (out, recorded) = run_ps1(&["backup-agents", "--to", "./empty-local.tar.gz"], "empty");
    assert!(out.status.success(), "{out:?}");
    assert!(!recorded.contains("/host-archive"));
    assert!(recorded.contains("AI_MEMORY_WRAPPER_EMPTY_BACKUP_STATUS=1"));
    assert!(!work_dir.path().join("empty-local.tar.gz").exists());

    let home_archive_dir = tempfile::tempdir_in(&home).unwrap();
    let archive = home_archive_dir.path().join("snapshot.tar.gz");
    std::fs::write(&archive, b"backup fixture").unwrap();
    let container_archive = format!(
        "/host-home/{}/snapshot.tar.gz",
        home_archive_dir
            .path()
            .file_name()
            .unwrap()
            .to_string_lossy()
    );
    let (out, recorded) = run_ps1(
        &["backup", &format!("--to={}", archive.display())],
        "unshared",
    );
    assert!(out.status.success(), "{out:?}");
    assert!(
        recorded.contains(&format!("--to={container_archive}")),
        "{recorded}"
    );
    assert!(!recorded.contains("/host-archive"), "{recorded}");

    let (out, recorded) = run_ps1(
        &["restore", "--from", &archive.to_string_lossy()],
        "unshared",
    );
    assert!(out.status.success(), "{out:?}");
    assert!(recorded.contains(&container_archive), "{recorded}");
    assert!(!recorded.contains("/host-archive"), "{recorded}");

    let (out, recorded) = run_ps1(&["backup", "--to", &empty.to_string_lossy()], "exit-42");
    assert_eq!(out.status.code(), Some(42));
    assert!(!recorded.contains("AI_MEMORY_WRAPPER_EMPTY_BACKUP_STATUS"));

    let (out, recorded) = run_ps1(
        &[
            "backup-agents",
            "--dry-run",
            "--to",
            &empty.to_string_lossy(),
        ],
        "empty",
    );
    assert!(out.status.success(), "{out:?}");
    assert!(!recorded.contains("AI_MEMORY_WRAPPER_EMPTY_BACKUP_STATUS"));

    // /data/snap.tar.gz stays untouched and succeeds.
    let (out, recorded) = run_ps1(&["backup", "--to", "/data/snap.tar.gz"], "unshared");
    assert!(
        out.status.success(),
        "PowerShell /data/snap.tar.gz failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!recorded.contains("/host-archive"));
    assert!(recorded.contains("/data/snap.tar.gz"));

    // restore --from mounts :ro and rewrites to /host-archive/snap.tar.gz.
    let snap = ext_tmp.path().join("snap.tar.gz");
    std::fs::write(&snap, b"gzip-bytes").unwrap();
    let (out, recorded) = run_ps1(&["restore", "--from", &snap.to_string_lossy()], "unshared");
    assert!(
        out.status.success(),
        "PowerShell restore failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        recorded.contains(":/host-archive:ro") && recorded.contains("/host-archive/snap.tar.gz"),
        "PowerShell restore must mount /host-archive:ro; got {recorded}"
    );

    let preview_parent = ext_tmp.path().join("new");
    let preview = preview_parent.join("snapshot.tar.gz");
    let preview_path = preview.to_string_lossy();
    let (out, recorded) = run_ps1(
        &["backup-agents", "--dry-run", "--to", &preview_path],
        "empty",
    );
    assert!(
        out.status.success(),
        "PowerShell backup-agents preview rejected a missing output parent: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(recorded.contains(preview_path.as_ref()));
    assert!(!recorded.contains(":/host-archive"));
    assert!(!preview_parent.exists());

    let (out, recorded) = run_ps1(&["backup-agents", "--to", &preview_path], "empty");
    assert!(!out.status.success());
    assert!(recorded.is_empty());
}

#[test]
fn wrapper_updates_and_install_docs_use_verified_release_assets() {
    let wrapper = read_repo("bin/ai-memory");
    assert!(wrapper.contains("releases/latest/download/ai-memory-wrapper"));
    assert!(wrapper.contains("WRAPPER_SHA256_URL"));
    assert!(wrapper.contains("wrapper checksum mismatch; refusing update"));
    assert!(!wrapper.contains("raw.githubusercontent.com/akitaonrails/ai-memory/main"));

    let release = read_repo(".github/workflows/release.yml");
    for asset in [
        "ai-memory-wrapper",
        "ai-memory-wrapper.ps1",
        "ai-memory-wrapper.cmd",
        "ai-memory-install-hooks",
        "ai-memory-hooks.tar.gz",
        "install.sh",
        "install.ps1",
    ] {
        assert!(release.contains(asset), "release must publish {asset}");
        assert!(
            release.contains(&format!("{asset}.sha256")),
            "release must publish a checksum for {asset}"
        );
    }
    assert!(release.contains("permissions:\n  contents: read"));
    assert!(release.contains("github-release:"));
    assert!(release.contains("contents: write"));

    for path in ["README.md", "docs/install.md", "docs/windows.md"] {
        let docs = read_repo(path);
        assert!(
            !docs.contains("raw.githubusercontent.com/akitaonrails/ai-memory/main/bin/ai-memory"),
            "{path} must not install an executable from mutable main"
        );
    }
    let install_docs = read_repo("docs/install.md");
    assert!(
        !install_docs.contains("raw.githubusercontent.com/akitaonrails/ai-memory/main/scripts"),
        "hook installation docs must not execute mutable main"
    );
    let hook_installer = read_repo("scripts/install-hooks.sh");
    assert!(hook_installer.contains("ARCHIVE=\"ai-memory-hooks.tar.gz\""));
    assert!(hook_installer.contains("$BASE_URL/$ARCHIVE.sha256"));
    assert!(hook_installer.contains("hook bundle checksum mismatch; refusing installation"));
    assert!(hook_installer.contains("tar -xOf"));
    assert!(!hook_installer.contains("tar -xzf"));
    assert!(!hook_installer.contains("raw.githubusercontent.com"));
}

/// The mawk in Debian 12 and Ubuntu 22.04 (1.3.4 20200120) reads `{N}` in an
/// awk regex as literal text, so `[a-f0-9]{64}` never matched a real digest and
/// the checksum gates refused every valid release (#3141). CI's mawk is newer
/// and cannot see the break, so keep interval expressions out of these scripts
/// entirely: their checksum checks use `length()` instead.
#[test]
fn checksum_scripts_avoid_awk_interval_expressions() {
    for path in ["bin/ai-memory", "scripts/install-hooks.sh"] {
        let source = read_repo(path);
        for (index, line) in source.lines().enumerate() {
            assert!(
                interval_expression(line).is_none(),
                "{path}:{} uses an interval expression, which Debian 12 mawk reads literally: {line}",
                index + 1
            );
        }
    }
}

/// Finds a `{N}`, `{N,}` or `{N,M}` quantifier that is not a shell `${N}`.
fn interval_expression(line: &str) -> Option<usize> {
    let bytes = line.as_bytes();
    (0..bytes.len()).find(|&start| {
        if bytes[start] != b'{' || (start > 0 && bytes[start - 1] == b'$') {
            return false;
        }
        let rest = &line[start + 1..];
        let Some(end) = rest.find('}') else {
            return false;
        };
        let body = &rest[..end];
        let (low, high) = body.split_once(',').unwrap_or((body, ""));
        !low.is_empty()
            && low.bytes().all(|b| b.is_ascii_digit())
            && high.bytes().all(|b| b.is_ascii_digit())
    })
}

#[test]
fn interval_expression_scanner_flags_quantifiers_only() {
    assert!(interval_expression("awk '/sha256:[a-f0-9]{64}/'").is_some());
    assert!(interval_expression("grep -E '^[0-9]{1,3}$'").is_some());
    assert!(interval_expression("x{2,}").is_some());
    assert!(interval_expression("echo \"${10}\" { print $1 }").is_none());
    assert!(interval_expression("length($1) == 64 && $1 ~ /^[0-9A-Fa-f]+$/").is_none());
}

/// Every Windows architecture the release builds reaches each consumer that
/// picks a Windows zip by name: the release matrix, the reusable build
/// workflow's runner choice, the Scoop pin, `install.ps1` and `upgrade` (#3139).
/// Dropping an arch from one of them leaves its users on a 404 or on the
/// emulated x86_64 build without any test noticing.
#[test]
fn windows_release_arches_reach_every_consumer() {
    let release = read_repo(".github/workflows/release.yml");
    let windows = read_repo(".github/workflows/windows-release.yml");
    let installer = read_repo("install.ps1");
    let upgrade = read_repo("crates/ai-memory-cli/src/commands/upgrade.rs");
    let scoop = read_repo("packaging/scoop/ai-memory.json");

    assert!(release.contains("arch: [x86_64, aarch64]"));
    assert!(release.contains("arch: ${{ matrix.arch }}"));
    assert!(windows.contains("RELEASE_ARTIFACT: ai-memory-windows-${{ inputs.arch }}"));
    assert!(windows.contains("inputs.arch == 'aarch64' && 'windows-11-arm' || 'windows-latest'"));
    // Both calls share release.yml's run, where artifact names must be unique.
    assert!(windows.contains("name: unsigned-windows-exe-${{ inputs.arch }}"));
    assert!(windows.contains("name: signed-windows-exe-${{ inputs.arch }}"));
    assert!(
        windows.contains("0xAA64"),
        "the package job checks the exe's machine type"
    );
    for zip in [
        "ai-memory-windows-x86_64.zip",
        "ai-memory-windows-aarch64.zip",
    ] {
        assert!(
            release.contains(&format!("=\"{zip}\"")),
            "scoop job pins {zip}"
        );
        assert!(
            installer.contains(&format!("'{zip}'")),
            "install.ps1 installs {zip}"
        );
        assert!(
            upgrade.contains(&format!("Some(\"{zip}\")")),
            "upgrade selects {zip}"
        );
        assert!(scoop.contains(zip), "the Scoop template autoupdates {zip}");
    }
    // A pinned release from before the first ARM64 zip still installs.
    assert!(installer.contains("[version]'3.9.0'"));
}

/// `install.ps1` runs only on Windows CI; these source checks keep its safety
/// properties visible to every platform's gate: the checksum is compared
/// before anything is unpacked, archive entries escaping the install dir are
/// refused, it never `exit`s (which would close the shell under `iex`), and
/// it runs from one function called on the last line.
#[test]
fn install_ps1_keeps_its_safety_checks() {
    let script = read_repo("install.ps1");
    let hash = script.find("Get-FileHash").expect("checksum computed");
    let mismatch = script.find("checksum mismatch").expect("mismatch refused");
    let unsafe_entry = script.find("unsafe path").expect("unsafe entries refused");
    let expand = script.find("Expand-Archive").expect("archive unpacked");
    assert!(hash < expand && mismatch < expand && unsafe_entry < expand);
    assert!(script.contains("$parts -contains '..'"));
    assert!(script.contains("ai-memory-windows-x86_64.zip"));
    assert!(script.contains("AI_MEMORY_NO_MODIFY_PATH"));
    assert!(
        !script
            .lines()
            .any(|line| line.trim_start().starts_with("exit")),
        "install.ps1 must throw, not exit"
    );
    assert_eq!(script.trim_end().lines().last(), Some("Install-AiMemory"));
    assert!(!script.contains("raw.githubusercontent.com"));

    // A plain-http GitHub base must be refused, and the refusal must not be
    // nested inside a branch that already requires https. That nesting is what
    // made it unreachable: both arms of
    // `$base -eq $defaultBase -or StartsWith('https://github.com/')` imply
    // `https://`, so the inner `-not StartsWith('https://')` could never fire,
    // and an `http://github.com/...` base matched neither arm and skipped the
    // check entirely.
    assert!(script.contains("[Uri]::TryCreate($base"));
    assert!(script.contains("$baseUri.Scheme -eq 'http'"));
    assert!(script.contains("$baseUri.Host.TrimEnd('.') -eq 'github.com'"));
    assert!(
        !script.contains("StartsWith('https://github.com/'"),
        "the GitHub refusal must not be gated on an https-only branch again"
    );
    assert!(
        script.contains("refusing a non-https GitHub URL"),
        "the refusal keeps its operator-facing message"
    );
    // Scoped to GitHub on purpose: `tests/install_ps1.ps1` serves its fixture
    // releases over plain http from loopback, and the header documents a
    // non-GitHub base as the operator's own trust decision.
    assert!(
        !script.contains("-match '(?i)^http://'"),
        "refusing every plain-http base would break the loopback test harness"
    );
}

/// Every workflow GitHub would run, as `.github/workflows/<name>`. Local
/// composite actions and reusable workflows need no separate scan: the pin
/// test below refuses any `uses:` without an `@commit`.
fn workflow_paths() -> Vec<String> {
    let mut paths: Vec<String> = std::fs::read_dir(repo_root().join(".github/workflows"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            matches!(
                path.extension().and_then(|ext| ext.to_str()),
                Some("yml" | "yaml")
            )
        })
        .map(|path| {
            let name = path.file_name().unwrap().to_str().unwrap();
            format!(".github/workflows/{name}")
        })
        .collect();
    paths.sort();
    assert!(!paths.is_empty());
    paths
}

fn parse_workflow(path: &str, text: &str) -> serde_json::Value {
    serde_saphyr::from_str(text).unwrap_or_else(|e| panic!("{path} is not valid YAML: {e}"))
}

/// `(workflow, job, why)` for a job that has to push with the token
/// `actions/checkout` stores in `.git/config`. Empty on purpose: the publishing
/// jobs authenticate each push themselves (an SSH key for the AUR,
/// `GIT_ASKPASS` for the Scoop bucket, `gh` with `GH_TOKEN` for releases).
const JOBS_PUSHING_WITH_THE_CHECKOUT_TOKEN: &[(&str, &str, &str)] = &[];

/// `(workflow, line, why)` for a line that spells out a piped installer
/// without running it. The whole line has to match.
const PRINTED_INSTALL_COMMANDS: &[(&str, &str, &str)] = &[
    (
        ".github/workflows/release.yml",
        r#"echo "curl -fsSL https://github.com/akitaonrails/ai-memory/releases/download/${GITHUB_REF_NAME}/install.sh | AI_MEMORY_VERSION=${{ needs.validate-version.outputs.version }} sh" >> body.md"#,
        "release notes: the Linux/macOS install command, written to a file",
    ),
    (
        ".github/workflows/release.yml",
        r#"echo "\$env:AI_MEMORY_VERSION='${{ needs.validate-version.outputs.version }}'; irm https://github.com/akitaonrails/ai-memory/releases/download/${GITHUB_REF_NAME}/install.ps1 | iex" >> body.md"#,
        "release notes: the Windows install command, written to a file",
    ),
];

/// Checkouts that leave the job token in `.git/config`, where every later step
/// of the job can read it, plus allowlist entries that no longer apply.
fn stored_checkout_tokens(
    workflows: &[(String, String)],
    allowed: &[(&str, &str, &str)],
) -> Vec<String> {
    let mut problems = Vec::new();
    let mut used = vec![false; allowed.len()];
    for (path, text) in workflows {
        let workflow = parse_workflow(path, text);
        let Some(jobs) = workflow["jobs"].as_object() else {
            problems.push(format!("{path} has no jobs mapping"));
            continue;
        };
        for (job, body) in jobs {
            let steps = body["steps"].as_array().map_or(&[][..], Vec::as_slice);
            let stores_token = steps.iter().any(|step| {
                let checkout = step["uses"].as_str().is_some_and(|uses| {
                    uses.trim()
                        .to_ascii_lowercase()
                        .starts_with("actions/checkout@")
                });
                let setting = &step["with"]["persist-credentials"];
                checkout && *setting != false && *setting != "false"
            });
            if !stores_token {
                continue;
            }
            let entry = allowed
                .iter()
                .position(|(workflow, allowed_job, _)| workflow == path && allowed_job == job);
            let Some(entry) = entry else {
                problems.push(format!(
                    "{path} job {job}: actions/checkout needs `persist-credentials: false`"
                ));
                continue;
            };
            used[entry] = true;
            let pushes = steps
                .iter()
                .filter_map(|step| step["run"].as_str())
                .any(|run| run.contains("git push"));
            if !pushes {
                problems.push(format!(
                    "{path} job {job} is allowlisted to push but never runs `git push`"
                ));
            }
        }
    }
    for ((path, job, why), used) in allowed.iter().zip(used) {
        if why.trim().is_empty() {
            problems.push(format!("{path} job {job}: the allowlist entry needs a why"));
        }
        if !used {
            problems.push(format!("stale allowlist entry: {path} job {job}"));
        }
    }
    problems
}

/// Builds the check for whether one logical script line feeds a download to an
/// interpreter: a pipeline (`curl … | sudo sh`, `irm … | iex`) or a
/// substitution (`bash <(curl …)`, `sh -c "$(curl …)"`). It reads one line at a
/// time, so it does not follow a download that is saved first and run by a
/// later line.
fn piped_download_check() -> impl Fn(&str) -> bool {
    const INTERPRETER: &str = r"(?:[\w./-]*/)?(?:sh|bash|dash|zsh|ksh|ash|fish|python[\d.]*|perl|ruby|node|pwsh|powershell|iex|invoke-expression)(?:\.exe)?";
    const DOWNLOAD: &str =
        r"\b(?:curl|wget|irm|iwr|invoke-restmethod|invoke-webrequest|downloadstring)\b";
    let matcher = |pattern: String| {
        regex::RegexBuilder::new(&pattern)
            .case_insensitive(true)
            .build()
            .unwrap()
    };
    let download = matcher(DOWNLOAD.to_owned());
    let interpreter = matcher(format!("^{INTERPRETER}$"));
    let wrapper = matcher(r"^(?:[\w./-]*/)?(?:sudo|env|exec|command|nohup|nice|time|timeout|xargs|runuser|su|docker|podman)$".to_owned());
    let assignment = matcher(r"^\w+=".to_owned());
    // An interpreter, `eval` or `source`, then a substitution that downloads.
    let substitution = matcher(format!(
        r#"(?:^|[\s;&|("'=`])(?:{INTERPRETER}|eval|source|\.)\s.*?[(`].*?{DOWNLOAD}"#
    ));
    // `${{ … }}` holds spaces that would split one word into several.
    let expression = matcher(r"\$\{\{.*?\}\}".to_owned());

    move |line| {
        let line = expression.replace_all(line, "EXPR");
        if substitution.is_match(&line) {
            return true;
        }
        // `||` is a fallback, not a pipe; `tee >(sh)` is one.
        let line = line.replace("||", " ; ").replace(">(", "|");
        let mut downloaded = false;
        for stage in line.split('|') {
            if downloaded {
                let mut words = stage
                    .split(|c: char| c.is_whitespace() || "\"'`(){};&".contains(c))
                    .filter(|word| !word.is_empty() && !assignment.is_match(word));
                let first = words.next().unwrap_or("");
                // A wrapper takes its own options, so any later word may be the
                // interpreter.
                if interpreter.is_match(first)
                    || (wrapper.is_match(first) && words.any(|word| interpreter.is_match(word)))
                {
                    return true;
                }
            }
            downloaded |= download.is_match(stage);
        }
        false
    }
}

/// Script lines that pipe a download into an interpreter, plus allowlist
/// entries that no longer match a line. Every string in the workflow counts as
/// script, so a command handed to an action's input is read too.
fn piped_downloads(workflows: &[(String, String)], allowed: &[(&str, &str, &str)]) -> Vec<String> {
    fn strings<'a>(value: &'a serde_json::Value, out: &mut Vec<&'a str>) {
        match value {
            serde_json::Value::String(text) => out.push(text),
            serde_json::Value::Array(items) => items.iter().for_each(|item| strings(item, out)),
            serde_json::Value::Object(map) => map.values().for_each(|item| strings(item, out)),
            _ => {}
        }
    }

    let runs_a_piped_download = piped_download_check();
    // A trailing `\`, PowerShell backtick, `|` or `|&` continues on the next line.
    let continuation = regex::Regex::new(r"[\\`][ \t]*\n\s*").unwrap();
    let open_pipe = regex::Regex::new(r"(\|&?)[ \t]*\n\s*").unwrap();
    let mut problems = Vec::new();
    let mut used = vec![false; allowed.len()];
    for (path, text) in workflows {
        let workflow = parse_workflow(path, text);
        let mut scripts = Vec::new();
        strings(&workflow, &mut scripts);
        for script in scripts {
            let script: String = script
                .lines()
                .filter(|line| !line.trim_start().starts_with('#'))
                .map(|line| format!("{line}\n"))
                .collect();
            let script = continuation.replace_all(&script, " ");
            let script = open_pipe.replace_all(&script, "$1 ");
            for line in script.lines().map(str::trim) {
                if !runs_a_piped_download(line) {
                    continue;
                }
                let entry = allowed
                    .iter()
                    .position(|(workflow, printed, _)| workflow == path && *printed == line);
                match entry {
                    Some(entry) => used[entry] = true,
                    None => problems.push(format!(
                        "{path} pipes a download into an interpreter: {line}"
                    )),
                }
            }
        }
    }
    for ((path, line, why), used) in allowed.iter().zip(used) {
        if why.trim().is_empty() {
            problems.push(format!("{path}: the allowlist entry needs a why: {line}"));
        }
        if !used {
            problems.push(format!("stale allowlist entry in {path}: {line}"));
        }
    }
    problems
}

fn repo_workflows() -> Vec<(String, String)> {
    workflow_paths()
        .into_iter()
        .map(|path| {
            let text = read_repo(&path);
            (path, text)
        })
        .collect()
}

#[test]
fn workflow_checkouts_do_not_store_the_job_token() {
    let problems = stored_checkout_tokens(&repo_workflows(), JOBS_PUSHING_WITH_THE_CHECKOUT_TOKEN);
    assert!(
        problems.is_empty(),
        "set `persist-credentials: false`, or allowlist a job that pushes with the \
         checkout token and say why:\n{}",
        problems.join("\n")
    );
}

#[test]
fn workflows_do_not_pipe_downloads_into_a_shell() {
    let problems = piped_downloads(&repo_workflows(), PRINTED_INSTALL_COMMANDS);
    assert!(
        problems.is_empty(),
        "download to a file, verify its checksum, then run it:\n{}",
        problems.join("\n")
    );
}

#[test]
fn checkout_token_check_refuses_every_storing_form_and_honors_the_allowlist() {
    const PATH: &str = ".github/workflows/sample.yml";
    let workflow = |checkout: &str, run: &str| {
        vec![(
            PATH.to_owned(),
            format!("on: push\njobs:\n  sync:\n    steps:\n{checkout}      - run: {run}\n"),
        )]
    };
    let with = |setting: &str| {
        format!("      - uses: actions/checkout@abc\n        with:\n          {setting}\n")
    };

    for safe in [
        "persist-credentials: false",
        "persist-credentials: 'false'",
        "{ fetch-depth: 0, persist-credentials: false }",
    ] {
        let found = stored_checkout_tokens(&workflow(&with(safe), "make"), &[]);
        assert!(found.is_empty(), "{safe}: {found:?}");
    }
    let bare = "      - uses: actions/checkout@abc\n".to_owned();
    let mixed_case = "      - name: get\n        uses: Actions/Checkout@abc\n".to_owned();
    let second_checkout = with("persist-credentials: false") + &bare;
    for stored in [
        bare.clone(),
        mixed_case,
        second_checkout,
        with("fetch-depth: 0"),
        with("persist-credentials: true"),
        with("persist-credentials: ${{ false }}"),
        with("# persist-credentials: false\n          fetch-depth: 0"),
    ] {
        let found = stored_checkout_tokens(&workflow(&stored, "make"), &[]);
        assert_eq!(found.len(), 1, "{stored}: {found:?}");
        assert!(found[0].contains("job sync"), "{found:?}");
    }

    let allowed = [(PATH, "sync", "pushes the generated branch")];
    assert_eq!(
        stored_checkout_tokens(&workflow(&bare, "git push origin HEAD"), &allowed),
        Vec::<String>::new()
    );
    let found = stored_checkout_tokens(&workflow(&bare, "make"), &allowed);
    assert!(found[0].contains("never runs `git push`"), "{found:?}");
    let safe = workflow(&with("persist-credentials: false"), "git push");
    let found = stored_checkout_tokens(&safe, &allowed);
    assert!(found[0].contains("stale"), "{found:?}");
    let other_job = [(PATH, "other", "pushes the generated branch")];
    let found = stored_checkout_tokens(&workflow(&bare, "git push"), &other_job);
    assert_eq!(found.len(), 2, "{found:?}");
    let no_reason = [(PATH, "sync", " ")];
    let found = stored_checkout_tokens(&workflow(&bare, "git push"), &no_reason);
    assert!(found[0].contains("needs a why"), "{found:?}");
}

#[test]
fn piped_download_check_refuses_every_form_and_allows_plain_downloads() {
    const PATH: &str = ".github/workflows/sample.yml";
    let workflow = |script: &str| {
        let body = serde_json::json!({"jobs": {"build": {"steps": [{"run": script}]}}});
        vec![(PATH.to_owned(), body.to_string())]
    };

    for piped in [
        "curl -fsSL https://x.test/i.sh | sh",
        "curl -fsSL https://x.test/i.sh|bash -s -- --yes",
        "wget -qO- https://x.test/i.sh | sudo -E bash -",
        "curl https://x.test/i.sh | sudo -u builder /bin/sh",
        "curl https://x.test/i.sh | VERSION=${{ inputs.version }} sh",
        "curl https://x.test/i.sh | /usr/bin/env bash",
        "curl https://x.test/i.gz | gunzip | sh",
        "curl https://x.test/i.sh | tee log | bash",
        "curl https://x.test/i.sh | tee >(bash)",
        "curl https://x.test/i.py | python3 -",
        "curl -fsSL \\\n  https://x.test/i.sh \\\n  | sh",
        "curl -fsSL https://x.test/i.sh |\n  sh",
        "true && curl https://x.test/i.sh | sh",
        "bash <(curl -fsSL https://x.test/i.sh)",
        "sh -c \"$(curl -fsSL https://x.test/i.sh)\"",
        "eval \"$(wget -qO- https://x.test/i.sh)\"",
        "source <(curl https://x.test/i.sh)",
        ". <(curl https://x.test/i.sh)",
        "sh -c 'curl https://x.test/i.sh | sh'",
        "irm https://x.test/i.ps1 | iex",
        "Invoke-WebRequest https://x.test/i.ps1 | Invoke-Expression",
        "iex (irm https://x.test/i.ps1)",
        "iex ((New-Object Net.WebClient).DownloadString('https://x.test/i.ps1'))",
    ] {
        let found = piped_downloads(&workflow(piped), &[]);
        assert_eq!(found.len(), 1, "missed {piped:?}: {found:?}");
    }

    for plain in [
        "# curl https://x.test/i.sh | sh",
        "curl -fsSLO https://x.test/tool.tar.gz",
        "sum=\"$(curl -fsSL https://x.test/a.gz | sha256sum | awk '{print $1}')\"",
        "curl -fsSL https://x.test/a.json | jq -r .sh",
        "curl -fsSL https://x.test/a.tar.gz | tar -xz -C bin",
        "curl -fsSL https://x.test/a -o a || bash scripts/fallback.sh",
        "pacman -S --needed curl git openssh",
        "cat scripts/check.sh | bash",
    ] {
        let found = piped_downloads(&workflow(plain), &[]);
        assert!(found.is_empty(), "false positive on {plain:?}: {found:?}");
    }

    let printed = "echo \"curl https://x.test/i.sh | sh\" >> notes.md";
    let allowed = [(PATH, printed, "documentation")];
    assert_eq!(piped_downloads(&workflow(printed), &[]).len(), 1);
    assert!(piped_downloads(&workflow(printed), &allowed).is_empty());
    // The exemption is for that exact line, not for anything containing it.
    let run_too = format!("{printed}; curl https://x.test/i.sh | sh");
    let found = piped_downloads(&workflow(&run_too), &allowed);
    assert_eq!(found.len(), 2, "{found:?}");
    let found = piped_downloads(&workflow("make"), &allowed);
    assert!(found[0].contains("stale"), "{found:?}");
}

#[test]
fn github_actions_are_pinned_to_full_commits() {
    use std::collections::{BTreeMap, BTreeSet};

    let workflow_files = workflow_paths();
    let mut used_by_workflow: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for path in &workflow_files {
        let workflow = read_repo(path);
        let actions = used_by_workflow.entry(path.clone()).or_default();
        for line in workflow.lines() {
            let trimmed = line.trim_start();
            if trimmed.starts_with('#') {
                continue;
            }
            let Some(uses_rhs) = trimmed
                .strip_prefix("- uses:")
                .or_else(|| trimmed.strip_prefix("uses:"))
                .map(str::trim_start)
            else {
                continue;
            };
            let spec = uses_rhs.split_whitespace().next().unwrap_or("");
            // A reusable workflow from this repository runs at the caller's
            // own commit, so it has nothing to pin.
            if spec.starts_with("./.github/workflows/") {
                continue;
            }
            let Some((target, reference)) = spec.split_once('@') else {
                panic!("{path} action is missing @commit pin: {line}");
            };
            assert!(
                reference.len() == 40 && reference.chars().all(|c| c.is_ascii_hexdigit()),
                "{path} action is not pinned to a full commit: {line}"
            );
            let mut segments = target.split('/');
            let owner = segments.next().unwrap_or("");
            let repo = segments.next().unwrap_or("");
            assert!(
                !owner.is_empty() && !repo.is_empty(),
                "{path} action must name owner/repo: {line}"
            );
            actions.insert(format!(
                "{}/{}@{reference}",
                owner.to_ascii_lowercase(),
                repo.to_ascii_lowercase()
            ));
        }
    }

    let lock = read_repo(".github/workflows/actions.lock");
    let mut lock_workflows: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut lock_deps: BTreeSet<String> = BTreeSet::new();
    let mut section = "";
    let mut current_workflow: Option<String> = None;
    let mut current_dep: Option<String> = None;
    for line in lock.lines() {
        if line == "workflows:" {
            section = "workflows";
            current_workflow = None;
            continue;
        }
        if line == "dependencies:" {
            section = "dependencies";
            current_workflow = None;
            continue;
        }
        match section {
            "workflows" => {
                if let Some(wf) = line
                    .strip_prefix("    '")
                    .and_then(|rest| rest.strip_suffix("':"))
                {
                    current_workflow = Some(wf.to_string());
                    lock_workflows.entry(wf.to_string()).or_default();
                } else if let Some(dep) = line
                    .strip_prefix("        - '")
                    .and_then(|rest| rest.strip_suffix('\''))
                {
                    let wf = current_workflow
                        .as_ref()
                        .expect("workflow item must follow workflow header");
                    lock_workflows.get_mut(wf).unwrap().insert(dep.to_string());
                }
            }
            "dependencies" => {
                if let Some(dep) = line
                    .strip_prefix("    '")
                    .and_then(|rest| rest.strip_suffix("':"))
                {
                    current_dep = Some(dep.to_string());
                    assert!(
                        lock_deps.insert(dep.to_string()),
                        "duplicate dependency in actions.lock: {dep}"
                    );
                } else if let Some(sha) = line
                    .strip_prefix("        commit: 'sha1-")
                    .and_then(|rest| rest.strip_suffix('\''))
                {
                    let dep = current_dep
                        .as_ref()
                        .expect("commit must follow dependency header");
                    assert!(
                        dep.ends_with(&format!("@{sha}")),
                        "actions.lock commit mismatch for {dep}: {sha}"
                    );
                }
            }
            _ => {}
        }
    }

    assert_eq!(
        used_by_workflow, lock_workflows,
        ".github/workflows/*.yml uses: pins drifted from .github/workflows/actions.lock workflows"
    );
    let all_used: BTreeSet<String> = used_by_workflow.values().flatten().cloned().collect();
    assert_eq!(
        all_used, lock_deps,
        ".github/workflows/*.yml uses: pins drifted from .github/workflows/actions.lock dependencies"
    );
}

/// Why a workflow that publishes to PyPI by OIDC would not hold its own rules.
/// PyPI trusts the file name and the environment, so whoever can run a step in
/// the publishing job can publish.
fn hermes_publish_problems(text: &str) -> Vec<String> {
    use serde_json::json;

    let workflow = parse_workflow("hermes-publish.yml", text);
    let mut problems = Vec::new();
    let mut check = |holds: bool, problem: &str| {
        if !holds {
            problems.push(problem.to_owned());
        }
    };

    let triggers: Vec<&String> = workflow["on"]
        .as_object()
        .map(|on| on.keys().collect())
        .unwrap_or_default();
    check(
        triggers == ["workflow_dispatch"],
        "a person must start it: `workflow_dispatch` is the only trigger",
    );
    check(
        workflow["on"]["workflow_dispatch"]["inputs"]["version"]["required"] == json!(true),
        "the `version` input must be required",
    );
    check(
        workflow["permissions"] == json!({}),
        "the workflow-level token must have no permissions",
    );
    let jobs = &workflow["jobs"];
    let mut names: Vec<&String> = jobs
        .as_object()
        .map(|jobs| jobs.keys().collect())
        .unwrap_or_default();
    names.sort();
    check(names == ["build", "publish"], "only `build` and `publish`");

    let (build, publish) = (&jobs["build"], &jobs["publish"]);
    check(
        build["permissions"] == json!({ "contents": "read" }),
        "`build` runs repository code, so it gets `contents: read` and nothing else",
    );
    check(
        publish["permissions"] == json!({ "id-token": "write" }),
        "`publish` gets `id-token: write` and nothing else",
    );
    check(
        publish["environment"]["name"] == json!("pypi"),
        "`publish` must wait for the `pypi` environment's reviewer",
    );
    check(
        publish["needs"] == json!("build"),
        "`publish` needs `build`",
    );
    check(
        publish["if"] == json!("github.ref == 'refs/heads/main'"),
        "`publish` runs from main only",
    );
    let steps = |job: &serde_json::Value| job["steps"].as_array().cloned().unwrap_or_default();
    let uses: Vec<String> = steps(publish)
        .iter()
        .map(|step| {
            let action = step["uses"].as_str().unwrap_or("a `run` step");
            action.split('@').next().unwrap_or_default().to_owned()
        })
        .collect();
    check(
        uses == ["actions/download-artifact", "pypa/gh-action-pypi-publish"],
        "`publish` only downloads the artifact and uploads it: no checkout, no `run`",
    );
    let runs: Vec<String> = steps(build)
        .iter()
        .map(|step| step["run"].as_str().unwrap_or_default().to_owned())
        .collect();
    check(
        runs.first().is_some_and(|run| {
            run.contains("\"$GITHUB_REF\" != refs/heads/main") && run.contains("exit 1")
        }),
        "`build` refuses another ref before anything else",
    );
    let position = |needle: &str| runs.iter().position(|run| run.contains(needle));
    let order = [
        position("already on PyPI"),
        position("ruff check"),
        position("pytest"),
        position("uv build"),
        position("twine check --strict"),
        position("hermes_agent.memory_providers"),
    ];
    check(
        order.iter().all(Option::is_some) && order.is_sorted(),
        "`build` checks the version, lints, tests, builds, then checks and installs the wheel",
    );
    check(
        !runs.iter().any(|run| run.contains("${{")),
        "inputs reach a script through `env`, never by interpolation",
    );
    check(
        !text.contains("secrets.") && !text.contains("password:"),
        "trusted publishing needs no stored token",
    );
    problems
}

#[test]
fn hermes_plugin_publishes_only_by_reviewed_dispatch_from_main() {
    let text = read_repo(".github/workflows/hermes-publish.yml");
    assert_eq!(hermes_publish_problems(&text), Vec::<String>::new());

    // Each rule bites: one edit to the real file, one refusal.
    for (from, to, problem) in [
        ("on:\n", "on:\n  push:\n    tags: ['v*']\n", "only trigger"),
        ("required: true", "required: false", "must be required"),
        (
            "permissions: {}",
            "permissions: write-all",
            "no permissions",
        ),
        (
            "      contents: read\n",
            "      contents: read\n      id-token: write\n",
            "runs repository code",
        ),
        (
            "      id-token: write\n",
            "      id-token: write\n      contents: write\n",
            "`id-token: write` and nothing else",
        ),
        ("      name: pypi\n", "      name: other\n", "reviewer"),
        ("    needs: build\n", "", "needs `build`"),
        (
            "    if: github.ref == 'refs/heads/main'\n",
            "",
            "from main only",
        ),
        (
            "      - uses: actions/download-artifact@",
            "      - run: ./script.sh\n      - uses: actions/download-artifact@",
            "no checkout, no `run`",
        ),
        (
            "\"$GITHUB_REF\" != refs/heads/main",
            "-z \"$GITHUB_REF\"",
            "refuses another ref",
        ),
        (
            "      - run: uv run --no-sync pytest -m 'not integration'\n",
            "",
            "lints, tests, builds",
        ),
        (
            "\"$REQUESTED\" != ",
            "\"${{ inputs.version }}\" != ",
            "never by interpolation",
        ),
        (
            "        with:\n          name: ai-memory-hermes-dist\n          path: dist\n",
            "        with:\n          name: ${{ secrets.PYPI_TOKEN }}\n",
            "no stored token",
        ),
    ] {
        let edited = text.replacen(from, to, 1);
        assert_ne!(edited, text, "{from:?} is not in the workflow");
        let found = hermes_publish_problems(&edited);
        assert!(
            found.iter().any(|found| found.contains(problem)),
            "{from:?} -> {to:?} should break {problem:?}, found {found:?}"
        );
    }
}

/// What a PyPI release needs that no Python test sees: one version everywhere,
/// this repository's license, and a README whose links resolve off GitHub.
#[test]
fn hermes_plugin_package_metadata_is_consistent() {
    let plugin = |path: &str| read_repo(&format!("companions/ai-memory-hermes/{path}"));
    let quoted_version = |text: &str, prefix: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix(prefix))
            .map(|version| version.trim().trim_matches('"').to_owned())
            .expect("a version line")
    };
    let version = quoted_version(&plugin("pyproject.toml"), "version = ");
    assert_eq!(version, quoted_version(&plugin("plugin.yaml"), "version: "));
    assert!(
        plugin("uv.lock").replace("\r\n", "\n").contains(&format!(
            "name = \"ai-memory-hermes\"\nversion = \"{version}\"\n"
        )),
        "run `uv lock` in companions/ai-memory-hermes after changing its version"
    );
    assert_eq!(plugin("LICENSE"), read_repo("LICENSE"));
    for link in plugin("README.md").split("](").skip(1) {
        assert!(
            link.starts_with("https://"),
            "PyPI cannot resolve a relative link: ({}",
            link.lines().next().unwrap_or_default()
        );
    }
}

#[test]
fn workflows_take_the_rust_toolchain_from_the_toolchain_file() {
    // rust-toolchain.toml is the one place that names the toolchain. A step
    // that names its own can drift from it: when the toolchain action moved to
    // its generic `stable` commit, the fixed jobs kept asking for 1.95 only
    // because each one was given the version by hand (#339).
    for path in [".github/workflows/ci.yml", ".github/workflows/release.yml"] {
        let workflow = read_repo(path);
        let mut installs = 0;
        for line in workflow.lines().map(str::trim) {
            assert!(
                !line.contains("rust-toolchain@"),
                "{path} must not pick a toolchain through an action: {line}"
            );
            if line.contains("rustup toolchain install") {
                installs += 1;
                assert!(
                    line.ends_with("rustup toolchain install --no-self-update"),
                    "{path} must install what rust-toolchain.toml names: {line}"
                );
            }
        }

        assert!(installs > 0, "{path} no longer installs the toolchain");
    }
}

#[test]
fn dev_loop_is_wired_consistently() {
    // One gate, written down in four places; keep them from drifting apart.
    let ci = read_repo(".github/workflows/ci.yml");
    assert!(ci.contains("cargo nextest run --workspace --all-targets --profile ci"));
    // nextest does not run doctests.
    assert!(ci.contains("cargo test --workspace --doc"));
    // Windows stays on plain `cargo test`: nextest's per-test processes cost
    // more there than its parallelism saves.
    let windows = read_repo(".github/workflows/windows.yml");
    assert!(windows.contains("cargo test --workspace --all-targets"));
    // The `ci` profile is what makes CI a full gate: every tier, nothing
    // turned green by a retry.
    let nextest = read_repo(".config/nextest.toml");
    let ci_profile = nextest
        .split("[profile.ci]")
        .nth(1)
        .expect("nextest.toml defines [profile.ci]");
    let ci_profile = ci_profile.split("\n[").next().unwrap_or(ci_profile);
    assert!(ci_profile.contains("default-filter = \"all()\""));
    assert!(ci_profile.contains("retries = 0"));
    assert!(
        ci.contains("TAILWIND_BUILD=1"),
        "CI must regenerate the stylesheet somewhere"
    );
    assert!(ci.contains("git diff --exit-code -- crates/ai-memory-web/static/tailwind.css"));

    let release = read_repo("bin/release");
    assert!(release.contains("git diff --check"));
    assert!(release.contains("cargo test --workspace --all-targets"));

    let pr_template = read_repo(".github/pull_request_template.md");
    assert!(pr_template.contains("git diff --check"));
    assert!(pr_template.contains("cargo tf"));

    let contributing = read_repo("CONTRIBUTING.md");
    assert!(contributing.contains("cargo tf"));
    assert!(contributing.contains("install-git-hooks.sh"));

    let installer = read_repo("scripts/install-git-hooks.sh");
    assert!(installer.contains("# >>> ai-memory pre-push >>>"));
    assert!(
        !installer.contains("cat > \"$hook\""),
        "the hook installer must not overwrite an existing user hook"
    );

    // `.cargo/config.toml` carries the tier aliases and nothing else. An env
    // table there applies to every cargo invocation on every platform.
    let cargo_config = read_repo(".cargo/config.toml");
    assert!(
        !cargo_config.contains("[env]"),
        "keep .cargo/config.toml to aliases"
    );
    for alias in ["t = ", "tf = "] {
        assert!(
            cargo_config.contains(alias),
            "missing cargo alias {alias:?}"
        );
    }

    // The build is self-contained: nothing should still ask for the old skip flag.
    for path in [
        ".github/workflows/ci.yml",
        ".github/workflows/release.yml",
        ".github/workflows/windows.yml",
        "docker/Dockerfile",
        "bin/release",
        "AGENTS.md",
        "CONTRIBUTING.md",
        ".github/pull_request_template.md",
    ] {
        assert!(
            !read_repo(path).contains("TAILWIND_SKIP"),
            "{path} still sets TAILWIND_SKIP"
        );
    }
}

#[cfg(unix)]
#[test]
fn hook_installer_normalizes_the_open_code_alias() {
    let tmp = tempfile::tempdir().unwrap();
    let output = shell_script_command(&repo_root().join("scripts/install-hooks.sh"))
        .args(["--agent", "open-code", "--to"])
        .arg(tmp.path().join("hooks"))
        .env("HOME", tmp.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "installer failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("install-hooks --agent opencode --apply"),
        "{stdout}"
    );
    assert!(!stdout.contains("unsupported agent"), "{stdout}");
}

#[cfg(unix)]
fn installed_hook_names(agent_arg: &str, canonical_agent: &str, hooks: &[&str]) -> Vec<String> {
    let tmp = tempfile::tempdir().unwrap();
    let bundle = tmp.path().join("bundle/hooks").join(canonical_agent);
    std::fs::create_dir_all(&bundle).unwrap();
    for hook in hooks {
        std::fs::write(
            bundle.join(format!("{hook}.sh")),
            format!("#!/usr/bin/env bash\nprintf '{hook}\\n'\n"),
        )
        .unwrap();
    }
    std::fs::write(
        tmp.path().join("bundle/hooks/_lib.sh"),
        "# shared helper sourced by every event script\n",
    )
    .unwrap();
    let archive = tmp.path().join("ai-memory-hooks.tar.gz");
    let status = Command::new("tar")
        .arg("-czf")
        .arg(&archive)
        .arg("-C")
        .arg(tmp.path().join("bundle"))
        .arg("hooks")
        .status()
        .unwrap();
    assert!(status.success());

    let bin_dir = tmp.path().join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let curl = bin_dir.join("curl");
    std::fs::write(
        &curl,
        "#!/usr/bin/env bash\n\
         set -euo pipefail\n\
         url=''\n\
         out=''\n\
         while [ \"$#\" -gt 0 ]; do\n\
           case \"$1\" in\n\
             -o) out=\"$2\"; shift 2 ;;\n\
             -*) shift ;;\n\
             *) url=\"$1\"; shift ;;\n\
           esac\n\
         done\n\
         case \"$url\" in\n\
           *.sha256) printf '%s  ai-memory-hooks.tar.gz\\n' \"$FAKE_HOOK_CHECKSUM\" > \"$out\" ;;\n\
           *) cp \"$FAKE_HOOK_ARCHIVE\" \"$out\" ;;\n\
         esac\n",
    )
    .unwrap();
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&curl, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path = format!(
        "{}:{}",
        shell_path(&bin_dir),
        std::env::var("PATH").unwrap_or_default()
    );
    let destination = tmp.path().join("installed-hooks");
    let output = shell_script_command(&repo_root().join("scripts/install-hooks.sh"))
        .args(["--agent", agent_arg, "--to"])
        .arg(&destination)
        .env("PATH", path)
        .env("HOME", tmp.path())
        .env("FAKE_HOOK_ARCHIVE", &archive)
        .env("FAKE_HOOK_CHECKSUM", sha256_file(&archive))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "installer failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        destination.join("_lib.sh").is_file(),
        "the shared helper must land beside the agent directories"
    );
    let installed = destination.join(canonical_agent);
    let mut names = std::fs::read_dir(&installed)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    names.sort();
    use std::os::unix::fs::PermissionsExt as _;
    for name in &names {
        assert_ne!(
            std::fs::metadata(installed.join(name))
                .unwrap()
                .permissions()
                .mode()
                & 0o111,
            0
        );
    }
    names
}

// Unlike run_wrapper_on_fake_macos's docker fake (which only ever sees one
// meaningful call — the final `docker run`), the rootless-Docker UID check
// calls `docker info` *before* `docker run`, so this fake must dispatch on
// $1: real stdout for `info` (read by the wrapper's `grep -q rootless`) vs.
// logging argv to a file for `run` (read back by the test).
// How the fake `docker` binary answers `docker info --format …`. The two
// engines expose the same two facts under incompatible keys, and the wrapper
// has to read both, so the fake has to be able to impersonate either one.
#[cfg(unix)]
enum FakeInfo<'a> {
    // Docker: `{{.SecurityOptions}}` prints the security-options list.
    Docker(&'a str),
    // Podman, including the podman-docker `docker` shim: `.SecurityOptions`
    // is not a field of its info report, so the template fails and the
    // command exits non-zero with nothing on stdout. The equivalent facts
    // live under `.Host.Security.*`.
    Podman { rootless: bool, selinux: bool },
}

#[cfg(unix)]
fn run_wrapper_with_fake_docker(args: &[&str], docker_info_stdout: &str) -> String {
    run_wrapper_with_fake_docker_and_uname(args, docker_info_stdout, None)
}

#[cfg(unix)]
fn run_wrapper_with_fake_docker_and_claude_config(
    args: &[&str],
    docker_info_stdout: &str,
    claude_config_dir: &str,
) -> String {
    run_wrapper_with_fake_docker_env(
        args,
        FakeInfo::Docker(docker_info_stdout),
        None,
        Some(claude_config_dir),
        None,
        &[],
    )
}

#[cfg(unix)]
fn run_wrapper_with_fake_docker_and_forwarded_env(
    args: &[&str],
    docker_info_stdout: &str,
    forwarded_env: &[(&str, &str)],
) -> String {
    run_wrapper_with_fake_docker_env(
        args,
        FakeInfo::Docker(docker_info_stdout),
        None,
        None,
        None,
        forwarded_env,
    )
}

// The wrapper also shells out to `id -u` / `id -g` when choosing its default
// Docker uid mapping. Arch container tests often run as root, which would make
// the default mapping `-u 0:0` and produce a false positive in the assertions
// below. Shadow `id` too so these tests exercise the rootless/rootful branch
// logic, not the uid of the test runner. This shadow is unconditional
// (unlike `uname`, which only matters for the macOS-simulation callers)
// because every caller of this helper is exposed to the flakiness.
#[cfg(unix)]
fn run_wrapper_with_fake_docker_and_uname(
    args: &[&str],
    docker_info_stdout: &str,
    uname_stdout: Option<&str>,
) -> String {
    run_wrapper_with_fake_docker_env(
        args,
        FakeInfo::Docker(docker_info_stdout),
        uname_stdout,
        None,
        None,
        &[],
    )
}

#[cfg(unix)]
fn run_wrapper_with_fake_selinux(
    args: &[&str],
    docker_info_stdout: &str,
    selinux_mode: &str,
) -> String {
    run_wrapper_with_fake_docker_env(
        args,
        FakeInfo::Docker(docker_info_stdout),
        Some("Linux"),
        None,
        Some(selinux_mode),
        &[],
    )
}

// Rootless podman on an SELinux-enforcing host — the combination Fedora and
// openSUSE ship by default, and the one where the Docker-only probe answers
// nothing at all.
#[cfg(unix)]
fn run_wrapper_with_fake_podman(
    args: &[&str],
    rootless: bool,
    selinux: bool,
    selinux_mode: &str,
) -> String {
    run_wrapper_with_fake_docker_env(
        args,
        FakeInfo::Podman { rootless, selinux },
        Some("Linux"),
        None,
        Some(selinux_mode),
        &[],
    )
}

#[cfg(unix)]
fn run_wrapper_with_fake_docker_env(
    args: &[&str],
    fake_info: FakeInfo<'_>,
    uname_stdout: Option<&str>,
    claude_config_dir: Option<&str>,
    selinux_mode: Option<&str>,
    forwarded_env: &[(&str, &str)],
) -> String {
    let tmp = tempfile::tempdir().unwrap();
    let docker_args = tmp.path().join("docker-args.txt");
    let docker = tmp.path().join("docker");
    let uname = tmp.path().join("uname");
    let id = tmp.path().join("id");
    let getenforce = tmp.path().join("getenforce");
    let info_branch = match fake_info {
        FakeInfo::Docker(stdout) => format!("  printf '%s\\n' '{stdout}'\n  exit 0\n"),
        FakeInfo::Podman { rootless, selinux } => format!(
            "  case \"$*\" in\n\
            \x20   *Host.Security.Rootless*) printf '{rootless}\\n' ; exit 0 ;;\n\
            \x20   *Host.Security.SELinuxEnabled*) printf '{selinux}\\n' ; exit 0 ;;\n\
            \x20 esac\n\
            \x20 printf '%s\\n' \"Error: template: info:1:2: executing \\\"info\\\" at \
             <.SecurityOptions>: can't evaluate field SecurityOptions in \
             type system.infoReport\" >&2\n\
            \x20 exit 125\n"
        ),
    };
    std::fs::write(
        &docker,
        format!(
            "#!/usr/bin/env bash\n\
             if [ \"$1\" = info ]; then\n{}fi\n\
             if [ \"$1\" = run ]; then\n  shift\n  printf '%s\\n' \"$@\" > {}\n  exit 0\nfi\n\
             exit 0\n",
            info_branch,
            shell_path(&docker_args)
        ),
    )
    .unwrap();
    if let Some(uname_stdout) = uname_stdout {
        std::fs::write(
            &uname,
            format!("#!/usr/bin/env bash\nprintf '{}\\n'\n", uname_stdout),
        )
        .unwrap();
    }
    std::fs::write(
        &id,
        "#!/usr/bin/env bash\n\
         case \"$1\" in\n\
           -u) printf '1000\\n' ;;\n\
           -g) printf '1000\\n' ;;\n\
           *) printf 'uid=1000 gid=1000 groups=1000\\n' ;;\n\
         esac\n",
    )
    .unwrap();
    std::fs::write(
        &getenforce,
        format!(
            "#!/usr/bin/env bash\nprintf '{}\\n'\n",
            selinux_mode.unwrap_or("Disabled")
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&docker, std::fs::Permissions::from_mode(0o755)).unwrap();
        if uname_stdout.is_some() {
            std::fs::set_permissions(&uname, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        std::fs::set_permissions(&id, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(&getenforce, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    // Always prepend the fake-binary dir to PATH: `id` is shadowed
    // unconditionally (see comment above), so PATH must always change, even
    // when `uname_stdout` is None and only `docker`/`id` are shadowed.
    let path = format!(
        "{}:{}",
        shell_path(tmp.path()),
        std::env::var("PATH").unwrap_or_default()
    );
    let mut command = shell_script_command(&repo_root().join("bin/ai-memory"));
    command
        .args(args)
        .env("PATH", path)
        .env("AI_MEMORY_DOCKER", shell_path(&docker))
        // Callers test Docker/Podman UID, SELinux, and env forwarding. Keep
        // `install-hooks` on that explicit compatibility path; native hook
        // routing has separate regression coverage below.
        .env("AI_MEMORY_HOOK_PLATFORM", "posix")
        .env("AI_MEMORY_NO_VERSION_CHECK", "1")
        .env("AI_MEMORY_DATA_VOLUME", "test-ai-memory-data")
        .env("HOME", shell_path(tmp.path()))
        .env_remove("AI_MEMORY_SERVER_URL")
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("CODEX_HOME")
        .env_remove("COPILOT_HOME")
        .env_remove("GEMINI_CLI_HOME")
        .env_remove("GROK_HOME")
        .env_remove("JUNIE_HOME")
        .env_remove("KIMI_CODE_HOME")
        .env_remove("KIRO_HOME")
        .env_remove("HERMES_HOME")
        .env_remove("HERMES_DATA_DIR_SUFFIX")
        .env_remove("PRIME_AGENT_CODING_AGENT_DIR")
        .env_remove("CLINE_MCP_SETTINGS_PATH")
        .env_remove("MINIMAX_DATA_DIR")
        .env_remove("ATOMCODE_HOME")
        .env_remove("QWEN_HOME")
        .env_remove("QWEN_RUNTIME_DIR")
        .env_remove("OMP_PROFILE")
        .env_remove("PI_PROFILE")
        .env_remove("PI_CODING_AGENT_DIR")
        .env_remove("PI_CONFIG_DIR")
        .env_remove("AI_MEMORY_LLM_COMPAT_STREAM")
        .env_remove("AI_MEMORY_MESSAGING__ENVIRONMENT")
        // Guarantees the "unset" case in
        // `posix_wrapper_forwards_embedding_prefixes_by_presence_not_non_emptiness`
        // is actually unset rather than silently inheriting whatever the
        // test-runner's own ambient environment happens to hold; every
        // other case re-adds one of these via `forwarded_env` below, so
        // removing them unconditionally here is a no-op for every other
        // caller of this helper.
        .env_remove("AI_MEMORY_EMBEDDING_QUERY_PREFIX")
        .env_remove("AI_MEMORY_EMBEDDING_DOCUMENT_PREFIX");
    if let Some(claude_config_dir) = claude_config_dir {
        command.env("CLAUDE_CONFIG_DIR", claude_config_dir);
    }
    for (name, value) in forwarded_env {
        command.env(name, value);
    }
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "wrapper failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    std::fs::read_to_string(docker_args).unwrap()
}

#[cfg(unix)]
fn run_wrapper_with_fake_rootless_docker_on_fake_macos(args: &[&str]) -> String {
    run_wrapper_with_fake_docker_and_uname(
        args,
        "[name=apparmor name=seccomp,profile=default name=rootless]",
        Some("Darwin"),
    )
}

#[test]
fn powershell_wrapper_lists_subscription_oauth_tokens_in_its_env_allowlist() {
    let wrapper = read_repo("bin/ai-memory.ps1");
    let allowlist = wrapper
        .split_once("foreach ($Name in @(")
        .and_then(|(_, rest)| rest.split_once(")) {"))
        .map(|(allowlist, _)| allowlist)
        .expect("PowerShell wrapper env allowlist");

    for name in ["ANTHROPIC_OAUTH_TOKEN", "CLAUDE_CODE_OAUTH_TOKEN"] {
        assert!(
            allowlist
                .lines()
                .any(|line| line.trim() == format!("\"{name}\",")),
            "PowerShell wrapper must list {name} in the helper env allowlist"
        );
    }
}

#[test]
fn powershell_wrapper_forwards_compat_stream_setting() {
    let wrapper = read_repo("bin/ai-memory.ps1");
    let allowlist = wrapper
        .split_once("foreach ($Name in @(")
        .and_then(|(_, rest)| rest.split_once(")) {"))
        .map(|(allowlist, _)| allowlist)
        .expect("PowerShell wrapper env allowlist");
    assert!(
        allowlist
            .lines()
            .any(|line| line.trim() == "\"AI_MEMORY_LLM_COMPAT_STREAM\","),
        "PowerShell wrapper must forward AI_MEMORY_LLM_COMPAT_STREAM"
    );
}

#[cfg(unix)]
#[test]
fn posix_wrapper_forwards_compat_stream_setting() {
    const STREAM: &str = "AI_MEMORY_LLM_COMPAT_STREAM";
    for stream in [None, Some("false")] {
        let forwarded: Vec<(&str, &str)> =
            stream.map(|value| (STREAM, value)).into_iter().collect();
        let args = run_wrapper_with_fake_docker_and_forwarded_env(
            &["llm-test"],
            "[name=seccomp]",
            &forwarded,
        );
        let args: Vec<&str> = args.lines().collect();
        assert_eq!(
            args.windows(2).any(|pair| pair == ["-e", STREAM]),
            stream.is_some(),
            "wrapper must forward the configured stream setting by name"
        );
    }
}

#[test]
fn powershell_wrapper_trims_paths_with_single_character_separators() {
    let wrapper = read_repo("bin/ai-memory.ps1");

    assert_eq!(
        wrapper.matches(r"TrimEnd([char[]]@('/', '\'))").count(),
        4,
        "PowerShell TrimEnd arguments must contain individual characters"
    );
    assert!(
        !wrapper.contains(r"TrimEnd([char[]]@('/', '\\'))"),
        "a multi-character backslash string cannot be converted to System.Char"
    );
}

// The helper container has no host harnesses, so both Docker wrappers
// intercept the managed launch/discovery commands and run them through a
// native client on the host (#1545). The two lists must stay identical, and
// every surface that refuses or explains a missing client must point at the
// same documented Windows installer.
#[test]
fn docker_wrappers_intercept_the_same_native_host_commands() {
    let expected = [
        "run",
        "show",
        "continue",
        "resume",
        "workstreams",
        "rename-workstream",
    ];

    let posix = read_repo("bin/ai-memory");
    let case_line = posix
        .lines()
        .find(|line| {
            line.starts_with("  run | show | continue | resume | workstreams | rename-workstream)")
        })
        .expect("POSIX wrapper native host command case arm");
    let posix_list: Vec<&str> = case_line
        .trim()
        .trim_end_matches(')')
        .split('|')
        .map(str::trim)
        .collect();
    assert_eq!(posix_list, expected, "POSIX wrapper intercept list drifted");

    let powershell = read_repo("bin/ai-memory.ps1");
    let (array_body, _) = powershell
        .split_once("$NativeHostCommands = @(")
        .expect("PowerShell wrapper native host command array")
        .1
        .split_once(')')
        .expect("PowerShell wrapper native host command array terminator");
    let ps1_list: Vec<&str> = array_body
        .lines()
        .filter_map(|line| {
            let item = line.trim().trim_end_matches(',').trim();
            item.strip_prefix('"')?.strip_suffix('"')
        })
        .collect();
    assert_eq!(
        ps1_list, expected,
        "PowerShell wrapper must intercept exactly the commands bin/ai-memory does"
    );

    let installer =
        "https://github.com/akitaonrails/ai-memory/releases/latest/download/install.ps1";
    assert!(
        powershell.contains(installer),
        "the PowerShell wrapper's missing-client refusal must name the documented installer"
    );
    assert!(
        posix.contains(installer),
        "the POSIX wrapper's native-Windows refusal must name the documented installer"
    );
    let run_cmd = read_repo("crates/ai-memory-cli/src/commands/run.rs");
    assert!(
        run_cmd.contains(installer),
        "the Windows missing-harness advice must name the documented installer"
    );
    assert!(
        run_cmd.contains("Docker users should run `ai-memory upgrade` to refresh the host wrapper"),
        "the non-Windows missing-harness advice must stay on `ai-memory upgrade`"
    );
}

// The PowerShell counterpart of run_wrapper_on_fake_macos: a fake `docker.cmd`
// records the argv the wrapper built. No `uname` shadowing is needed because
// the Windows arm under test is selected by running on Windows at all.
#[cfg(windows)]
fn run_powershell_wrapper(args: &[&str]) -> String {
    run_powershell_wrapper_with_server_url(args, None)
}

#[cfg(windows)]
fn run_powershell_wrapper_with_server_url(args: &[&str], server_url: Option<&str>) -> String {
    let tmp = tempfile::tempdir().unwrap();
    let docker_args = tmp.path().join("docker-args.txt");
    let docker = tmp.path().join("docker.cmd");
    std::fs::write(
        &docker,
        "@echo off\r\n>\"%AI_MEMORY_TEST_DOCKER_ARGS%\" echo %*\r\nexit /b 0\r\n",
    )
    .unwrap();

    let mut command = Command::new(ai_memory_test_support::powershell_exe());
    // See the execution-policy note on the OAuth-token test below.
    command
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
        ])
        .arg(repo_root().join("bin/ai-memory.ps1"))
        .args(args)
        .env("AI_MEMORY_DOCKER", &docker)
        .env("AI_MEMORY_TEST_DOCKER_ARGS", &docker_args)
        // This helper asserts container argv. `install-hooks` defaults to the
        // native host client now; opt into the documented script fallback so
        // that subcommand still exercises the container-routing contract.
        .env("AI_MEMORY_HOOK_PLATFORM", "windows")
        .env("AI_MEMORY_DATA_VOLUME", "test-ai-memory-data")
        .env_remove("AI_MEMORY_DATA_DIR");
    match server_url {
        Some(url) => command.env("AI_MEMORY_SERVER_URL", url),
        None => command.env_remove("AI_MEMORY_SERVER_URL"),
    };
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "PowerShell wrapper failed for {args:?}: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    std::fs::read_to_string(docker_args).unwrap()
}

/// Runs `bin/ai-memory.ps1` with a fake native client (`AI_MEMORY_NATIVE_BIN`)
/// and a fake container engine, returning the wrapper's exit code plus what
/// each side saw. Native-host commands must reach only the native client, so
/// an empty engine log is itself an assertion input; the fake client exits
/// with a marker code so the wrapper's exit-code pass-through is visible.
#[cfg(windows)]
fn run_powershell_wrapper_with_fake_native(
    args: &[&str],
    extra_env: &[(&str, &str)],
) -> (Option<i32>, String, String) {
    let tmp = tempfile::tempdir().unwrap();
    let native_args = tmp.path().join("native-args.txt");
    let docker_args = tmp.path().join("docker-args.txt");
    let native = tmp.path().join("native.cmd");
    std::fs::write(
        &native,
        concat!(
            "@echo off\r\n",
            ">>\"%AI_MEMORY_TEST_NATIVE_ARGS%\" echo argv: %*\r\n",
            "if defined AI_MEMORY_SERVER_URL ",
            ">>\"%AI_MEMORY_TEST_NATIVE_ARGS%\" echo server-url: %AI_MEMORY_SERVER_URL%\r\n",
            "if not defined AI_MEMORY_SERVER_URL ",
            ">>\"%AI_MEMORY_TEST_NATIVE_ARGS%\" echo server-url: unset\r\n",
            "if defined AI_MEMORY_RUN_AUTOWIRE ",
            ">>\"%AI_MEMORY_TEST_NATIVE_ARGS%\" echo autowire: %AI_MEMORY_RUN_AUTOWIRE%\r\n",
            "if not defined AI_MEMORY_RUN_AUTOWIRE ",
            ">>\"%AI_MEMORY_TEST_NATIVE_ARGS%\" echo autowire: unset\r\n",
            "if defined AI_MEMORY_AUTH__BEARER_TOKEN_FILE ",
            ">>\"%AI_MEMORY_TEST_NATIVE_ARGS%\" echo bearer-file: %AI_MEMORY_AUTH__BEARER_TOKEN_FILE%\r\n",
            "exit /b %AI_MEMORY_TEST_NATIVE_EXIT%\r\n",
        ),
    )
    .unwrap();
    let docker = tmp.path().join("docker.cmd");
    std::fs::write(
        &docker,
        // The wrapper reads the volume token from a created, never-started
        // helper (#3124): `create` prints the container id, `cp` copies a
        // volume file to the host path in %3, and `rm` removes the helper.
        concat!(
            "@echo off\r\n",
            ">>\"%AI_MEMORY_TEST_DOCKER_ARGS%\" echo %*\r\n",
            "if \"%~1\"==\"create\" (\r\n",
            "  echo fake-helper-container\r\n",
            "  exit /b 0\r\n",
            ")\r\n",
            "if not \"%~1\"==\"cp\" exit /b 0\r\n",
            "echo %~2| findstr /c:\"/data/config.toml\" >nul\r\n",
            "if not errorlevel 1 (\r\n",
            "  >\"%~3\" echo bearer_token_file = \"auth-tokens/default\"\r\n",
            "  exit /b 0\r\n",
            ")\r\n",
            "echo %~2| findstr /c:\"/data/auth-tokens/default\" >nul\r\n",
            "if not errorlevel 1 (\r\n",
            "  >\"%~3\" echo test-volume-token\r\n",
            "  exit /b 0\r\n",
            ")\r\n",
            "exit /b 1\r\n",
        ),
    )
    .unwrap();

    let mut command = Command::new(ai_memory_test_support::powershell_exe());
    command
        // Same execution-policy note as run_powershell_wrapper above.
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
        ])
        .arg(repo_root().join("bin/ai-memory.ps1"))
        .args(args)
        .env("AI_MEMORY_DOCKER", &docker)
        .env("AI_MEMORY_NATIVE_BIN", &native)
        .env("AI_MEMORY_TEST_NATIVE_ARGS", &native_args)
        .env("AI_MEMORY_TEST_NATIVE_EXIT", "7")
        .env("AI_MEMORY_TEST_DOCKER_ARGS", &docker_args)
        .env("AI_MEMORY_DATA_VOLUME", "test-ai-memory-data")
        .env("LOCALAPPDATA", tmp.path())
        .env_remove("AI_MEMORY_DATA_DIR")
        .env_remove("AI_MEMORY_SERVER_URL")
        .env_remove("AI_MEMORY_RUN_AUTOWIRE");
    for (name, value) in extra_env {
        command.env(name, value);
    }
    let output = command.output().unwrap();
    (
        output.status.code(),
        std::fs::read_to_string(&native_args).unwrap_or_default(),
        std::fs::read_to_string(&docker_args).unwrap_or_default(),
    )
}

#[test]
fn macos_docs_use_valid_install_commands_and_release_body_points_to_them() {
    let docs = read_repo("docs/macos.md");
    assert!(docs.contains("install-hooks --agent claude-code --apply"));
    assert!(docs.contains("install-mcp --client claude-code --apply"));
    assert!(
        !docs.contains("setup-agent --agent claude-code --source ./hooks"),
        "setup-agent has no --apply path; use install-hooks for native macOS docs"
    );
    assert!(
        !docs.contains("init` configures the bearer token"),
        "init writes token_pepper, not a bearer token"
    );
    assert!(docs.contains("Host-side agent config should use"));
    assert!(docs.contains("Tagged releases publish a multi-arch manifest"));

    let release = read_repo(".github/workflows/release.yml");
    assert!(release.contains("follow the bundled docs/macos.md"));
}

// ---------------------------------------------------------------------------
// The generated pre-push hook and the Git environment it hands to Cargo.
//
// Git exports the repository-local environment to every hook it runs. The test
// suite builds throwaway Git repositories as fixtures, and a fixture that
// inherits GIT_DIR / GIT_WORK_TREE / GIT_INDEX_FILE runs against the checkout
// being pushed instead of its own temp directory. These tests pin the scrub.
//
// `cargo` here is a fake -- an exported Bash function that records its argv and
// the environment it was given and returns a chosen code. It is an observation
// boundary only: nothing below runs the real test suite. Git's own repository
// and config resolution is never mocked: both fixture repositories are real and
// every probe is a read-only `git` command.
//
// Unix and Windows both run these; on Windows via Git for Windows' bash.exe.
// Every give-up path goes through `skip_pre_push_tests`.
// ---------------------------------------------------------------------------

/// Every external command the installer, the generated hook, and the probes
/// below actually run. Shell builtins (`printf`, `echo`, `command`) are not
/// here; neither is `cargo`, which is an exported function.
#[cfg(any(unix, windows))]
const FIXTURE_TOOLS: &[&str] = &[
    "awk", "bash", "cat", "chmod", "env", "git", "grep", "mkdir", "mktemp", "mv", "sort", "uname",
];

/// The runner's last line, which hands over to the installed hook.
#[cfg(any(unix, windows))]
const RUNNER_EXEC: &str = "exec bash \"$AI_MEMORY_FIXTURE_HOOK\"\n";

/// Give up on the pre-push tests, or refuse to.
///
/// A contributor whose machine lacks Git Bash or a fixture tool gets a skip,
/// matching the convention in `install_hooks`' shell-contract test. On CI that
/// same skip would turn a missing prerequisite into a green Windows job that
/// proved nothing, so there it is a failure with the concrete reason.
#[cfg(any(unix, windows))]
fn skip_pre_push_tests<T>(reason: &str) -> Option<T> {
    let on_ci = ["GITHUB_ACTIONS", "CI"].iter().any(|key| {
        std::env::var_os(key).is_some_and(|value| !value.is_empty() && value != "false")
    });
    assert!(
        !on_ci,
        "the pre-push hook regressions must run on CI, but {reason}"
    );
    eprintln!("skipping pre-push hook tests: {reason}");
    None
}

/// Resolve `tool` against a `PATH`-shaped value, trying the bare name and the
/// `.exe` Windows carries.
#[cfg(any(unix, windows))]
fn resolve_in_path(path: &std::ffi::OsStr, tool: &str) -> Option<PathBuf> {
    std::env::split_paths(path).find_map(|dir| {
        let bare = dir.join(tool);
        if is_executable_candidate(&bare) {
            return Some(bare);
        }
        let exe = dir.join(format!("{tool}.exe"));
        is_executable_candidate(&exe).then_some(exe)
    })
}

#[cfg(any(unix, windows))]
fn is_executable_candidate(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::metadata(path)
            .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
    }
    #[cfg(windows)]
    {
        path.is_file()
    }
}

#[test]
#[cfg(unix)]
fn pre_push_fixture_path_skips_non_executable_shadows() {
    use std::os::unix::fs::PermissionsExt as _;

    let temp = tempfile::TempDir::new().unwrap();
    let shadow_dir = temp.path().join("shadow");
    let executable_dir = temp.path().join("executable");
    std::fs::create_dir(&shadow_dir).unwrap();
    std::fs::create_dir(&executable_dir).unwrap();
    let shadow = shadow_dir.join("env");
    std::fs::write(&shadow, "not executable").unwrap();
    std::fs::set_permissions(&shadow, std::fs::Permissions::from_mode(0o644)).unwrap();
    let executable = executable_dir.join("env");
    std::fs::write(&executable, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = std::env::join_paths([shadow_dir.as_os_str(), executable_dir.as_os_str()]).unwrap();

    assert_eq!(resolve_in_path(&path, "env"), Some(executable));
}

/// macOS hands back `/var/folders/...` while Git reports `/private/var/...`.
/// Windows canonicalization yields a `\\?\` verbatim path that Git Bash cannot
/// use, so leave it alone there.
#[cfg(unix)]
fn sandbox_root(path: PathBuf) -> PathBuf {
    std::fs::canonicalize(path).unwrap()
}

#[cfg(windows)]
fn sandbox_root(path: PathBuf) -> PathBuf {
    path
}

/// The Git for Windows installation root, derived from wherever `bash.exe`
/// lives. Mirrors the discovery in `install_hooks`' shell-contract test, plus
/// the root implied by a `git.exe` already on `PATH`.
#[cfg(windows)]
fn git_for_windows_root() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(root) = std::env::var_os("EXEPATH") {
        candidates.push(PathBuf::from(root));
    }
    for env_key in ["ProgramFiles", "ProgramW6432", "ProgramFiles(x86)"] {
        if let Some(root) = std::env::var_os(env_key) {
            candidates.push(PathBuf::from(root).join("Git"));
        }
    }
    // `<root>/cmd/git.exe` and `<root>/mingw64/bin/git.exe` both sit under the
    // installation root; walk up to it.
    for dir in std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()) {
        if !dir.join("git.exe").is_file() {
            continue;
        }
        let mut up = dir.clone();
        for _ in 0..2 {
            if !up.pop() {
                break;
            }
            candidates.push(up.clone());
        }
    }
    candidates.sort();
    candidates.dedup();
    candidates
        .into_iter()
        .find(|root| {
            root.join("usr").join("bin").join("bash.exe").is_file()
                || root.join("bin").join("bash.exe").is_file()
        })
        .or_else(|| skip_pre_push_tests("Git for Windows bash.exe was not found"))
}

/// The `PATH` the fixture hands the installer and the hook.
///
/// It must hold every tool those scripts run and must not hold `cargo-nextest`,
/// which the hook branches on. `cargo` is an exported Bash function, so it
/// never needs to be on `PATH` at all.
///
/// Unix: symlink each tool into the fixture's own `bin`. Dropping inherited
/// `PATH` directories instead would cost a contributor with `cargo-nextest`
/// next to `git` or `bash` those unrelated commands.
#[cfg(unix)]
fn fixture_path(bin: &Path) -> Option<std::ffi::OsString> {
    let dirs: Vec<PathBuf> =
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).collect();
    for tool in FIXTURE_TOOLS {
        let Some(real) = dirs
            .iter()
            .map(|dir| dir.join(tool))
            .find(|candidate| is_executable_candidate(candidate))
        else {
            return skip_pre_push_tests(&format!("{tool} was not found on PATH"));
        };
        std::os::unix::fs::symlink(real, bin.join(tool)).unwrap();
    }
    Some(bin.as_os_str().to_owned())
}

/// Windows: NTFS has no mode bits and MSYS will not treat a plain fixture file
/// as executable, so a curated `bin` of shims is not available. Use the Git for
/// Windows tool directories instead -- they hold every tool in
/// [`FIXTURE_TOOLS`], and `cargo-nextest` (installed under `~/.cargo/bin`) is
/// excluded by construction rather than by filtering the inherited `PATH`.
#[cfg(windows)]
fn fixture_path(_bin: &Path) -> Option<std::ffi::OsString> {
    let root = git_for_windows_root()?;
    let dirs: Vec<PathBuf> = [
        Path::new("usr").join("bin"),
        Path::new("mingw64").join("bin"),
        Path::new("mingw32").join("bin"),
        PathBuf::from("bin"),
        PathBuf::from("cmd"),
    ]
    .iter()
    .map(|relative| root.join(relative))
    .filter(|dir| dir.is_dir())
    .collect();
    Some(std::env::join_paths(dirs).expect("Git for Windows paths must not contain ';'"))
}

#[cfg(any(unix, windows))]
fn log_field<'a>(log: &'a str, key: &str) -> &'a str {
    let prefix = format!("{key}:");
    log.lines()
        .find_map(|line| line.strip_prefix(prefix.as_str()))
        .unwrap_or_else(|| panic!("no `{key}:` line in:\n{log}"))
}

/// Windows temp paths can use an 8.3 alias while Git reports the long name.
/// Resolve both paths before comparing them; invalid paths still fail.
#[cfg(any(unix, windows))]
fn assert_same_directory(reported: &str, expected: &str, context: &str) {
    let resolve = |label: &str, value: &str| {
        std::fs::canonicalize(value).unwrap_or_else(|err| {
            panic!("{context}\nthe {label} path `{value}` is not a directory: {err}")
        })
    };
    assert_eq!(
        resolve("reported", reported),
        resolve("expected", expected),
        "{context}"
    );
}

#[cfg(any(unix, windows))]
fn log_section<'a>(log: &'a str, name: &str) -> &'a str {
    let begin = format!("{name}-begin\n");
    let end = format!("{name}-end\n");
    let start = log
        .find(begin.as_str())
        .unwrap_or_else(|| panic!("no `{name}-begin` in:\n{log}"))
        + begin.len();
    let rest = &log[start..];
    let stop = rest
        .find(end.as_str())
        .unwrap_or_else(|| panic!("no `{name}-end` in:\n{log}"));
    &rest[..stop]
}

/// A retained sandbox for the generated pre-push hook.
///
/// `hook_repo` stands in for the checkout being pushed; `fixture_repo` for the
/// throwaway repository a test would build. Both are real Git repositories in
/// the same temp root, so even the pre-fix hook cannot reach this checkout.
#[cfg(any(unix, windows))]
struct PrePushFixture {
    hook_repo: PathBuf,
    fixture_repo: PathBuf,
    home: PathBuf,
    hook: PathBuf,
    runner: PathBuf,
    cargo_log: PathBuf,
    caller_log: PathBuf,
    global_config: PathBuf,
    system_config: PathBuf,
    path: std::ffi::OsString,
    bash: PathBuf,
    git: PathBuf,
    /// `Some` under Git Bash, where scripts need MSYS paths. `None` on Unix.
    cygpath: Option<PathBuf>,
    hook_toplevel: String,
    fixture_toplevel: String,
    _guard: tempfile::TempDir,
}

#[cfg(any(unix, windows))]
impl PrePushFixture {
    fn new() -> Option<Self> {
        let guard = tempfile::tempdir().unwrap();
        let root = sandbox_root(guard.path().to_path_buf());
        assert!(
            !root.starts_with(repo_root()),
            "the sandbox must live outside this checkout, got {}",
            root.display()
        );

        // Every fixture path carries an apostrophe and a space, so a path
        // interpolated into a shell literal anywhere below would break.
        let work = root.join("it's a sandbox");
        let home = work.join("home");
        let bin = work.join("bin");
        let hook_repo = work.join("hook repo");
        let fixture_repo = work.join("fixture repo");
        for dir in [&home, &bin, &hook_repo, &fixture_repo] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::create_dir_all(home.join(".config")).unwrap();

        // Synthetic machine config. The caller must keep seeing these; Cargo
        // must not.
        let global_config = work.join("global.gitconfig");
        let system_config = work.join("system.gitconfig");
        std::fs::write(&global_config, "[fixture]\n\tglobal = from-global-config\n").unwrap();
        std::fs::write(&system_config, "[fixture]\n\tsystem = from-system-config\n").unwrap();

        let path = fixture_path(&bin)?;
        for tool in FIXTURE_TOOLS {
            if resolve_in_path(&path, tool).is_none() {
                return skip_pre_push_tests(&format!(
                    "{tool} is missing from the fixture PATH ({})",
                    path.to_string_lossy()
                ));
            }
        }
        if let Some(found) = resolve_in_path(&path, "cargo-nextest") {
            return skip_pre_push_tests(&format!(
                "cargo-nextest is reachable at {}, so the fallback branch is not deterministic",
                found.display()
            ));
        }
        let cygpath = resolve_in_path(&path, "cygpath");
        if cfg!(windows) && cygpath.is_none() {
            return skip_pre_push_tests("cygpath is missing from the Git for Windows PATH");
        }

        let mut fixture = Self {
            bash: resolve_in_path(&path, "bash").expect("checked above"),
            git: resolve_in_path(&path, "git").expect("checked above"),
            hook: hook_repo.join(".git").join("hooks").join("pre-push"),
            runner: work.join("runner.sh"),
            cargo_log: work.join("cargo.log"),
            caller_log: work.join("caller.log"),
            cygpath,
            path,
            hook_repo,
            fixture_repo,
            home,
            global_config,
            system_config,
            hook_toplevel: String::new(),
            fixture_toplevel: String::new(),
            _guard: guard,
        };
        // Do not depend on installed Git templates: relocatable Git binaries
        // can lose their template path through the fixture's tool symlink.
        // Tests that seed a user hook need its directory before installation.
        // https://git-scm.com/docs/git-init#_template_directory
        fixture.git(&fixture.hook_repo, &["init", "-q", "--template="]);
        fixture.git(&fixture.fixture_repo, &["init", "-q", "--template="]);
        std::fs::create_dir_all(fixture.hook.parent().unwrap()).unwrap();
        // Compare Git's own answers rather than Rust path strings: Git Bash
        // reports `C:/...` where Rust reports `C:\...`.
        fixture.hook_toplevel = fixture.git(&fixture.hook_repo, &["rev-parse", "--show-toplevel"]);
        fixture.fixture_toplevel =
            fixture.git(&fixture.fixture_repo, &["rev-parse", "--show-toplevel"]);
        Some(fixture)
    }

    /// Drop the ambient Git environment and point HOME and the global/system
    /// config at the sandbox.
    fn isolate(&self, command: &mut Command) {
        for (key, _) in std::env::vars_os() {
            if key.to_string_lossy().starts_with("GIT_") {
                command.env_remove(&key);
            }
        }
        command
            .env("PATH", &self.path)
            .env("HOME", &self.home)
            .env("USERPROFILE", &self.home)
            .env("XDG_CONFIG_HOME", self.home.join(".config"))
            .env("GIT_CONFIG_GLOBAL", &self.global_config)
            .env("GIT_CONFIG_SYSTEM", &self.system_config);
    }

    /// The paths the generated scripts read. They go through the environment so
    /// no path is ever interpolated into a shell literal.
    fn shell_env(&self, command: &mut Command) {
        command
            .env("AI_MEMORY_FIXTURE_REPO", self.git_arg(&self.fixture_repo))
            .env(
                "AI_MEMORY_FIXTURE_CARGO_LOG",
                self.shell_arg(&self.cargo_log),
            )
            .env(
                "AI_MEMORY_FIXTURE_CALLER_LOG",
                self.shell_arg(&self.caller_log),
            )
            .env("AI_MEMORY_FIXTURE_HOOK", self.shell_arg(&self.hook));
    }

    /// Bash needs MSYS paths for scripts and redirections on Windows.
    fn shell_arg(&self, path: &Path) -> String {
        self.cygpath_arg("-u", path)
    }

    /// Native Git cannot resolve an MSYS `/tmp` mount. Use `C:/...` paths for
    /// its arguments so correctness does not depend on MSYS argument conversion.
    fn git_arg(&self, path: &Path) -> String {
        self.cygpath_arg("-m", path)
    }

    fn cygpath_arg(&self, mode: &str, path: &Path) -> String {
        let Some(cygpath) = &self.cygpath else {
            return path.display().to_string();
        };
        let output = Command::new(cygpath).arg(mode).arg(path).output().unwrap();
        assert!(
            output.status.success(),
            "cygpath {mode} {} failed: {}",
            path.display(),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    }

    fn git(&self, dir: &Path, args: &[&str]) -> String {
        let mut command = Command::new(&self.git);
        self.isolate(&mut command);
        let output = command.args(args).current_dir(dir).output().unwrap();
        assert!(
            output.status.success(),
            "git {args:?} in {} failed: {}",
            dir.display(),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    }

    /// A read-only probe block, reused by the fake Cargo and by the user hook.
    fn probe(&self, name: &str) -> String {
        let log = if name == "cargo" {
            "AI_MEMORY_FIXTURE_CARGO_LOG"
        } else {
            "AI_MEMORY_FIXTURE_CALLER_LOG"
        };
        format!(
            r#"{{
  printf '{name}-begin\n'
  env | grep '^GIT_' | LC_ALL=C sort
  printf '{name}-end\n'
  printf '{name}-ifs:[%s]\n' "${{IFS-<unset>}}"
  printf '{name}-opts:[%s]\n' "$-"
  printf '{name}-pipefail:[%s]\n' "$([[ -o pipefail ]] && echo on || echo off)"
  printf '{name}-ssl:[%s]\n' "${{SSL_CERT_FILE-<unset>}}"
  printf '{name}-toplevel:%s\n' "$(git -C "$AI_MEMORY_FIXTURE_REPO" rev-parse --show-toplevel 2>&1)"
  printf '{name}-injected:%s\n' "$(git -C "$AI_MEMORY_FIXTURE_REPO" config --get fixture.injected 2>&1)"
  printf '{name}-counted:%s\n' "$(git -C "$AI_MEMORY_FIXTURE_REPO" config --get fixture.counted 2>&1)"
  printf '{name}-global:%s\n' "$(git -C "$AI_MEMORY_FIXTURE_REPO" config --get fixture.global 2>&1)"
  printf '{name}-system:%s\n' "$(git -C "$AI_MEMORY_FIXTURE_REPO" config --get fixture.system 2>&1)"
}} >> "${log}" 2>&1
"#
        )
    }

    /// The runner that stands in for Cargo and then execs the installed hook.
    ///
    /// Both fakes are exported Bash functions: a function needs no execute bit,
    /// which NTFS cannot give a fixture file under Git Bash, and it lets the
    /// hook's `command -v cargo-nextest` probe answer what the test asked for.
    fn write_runner(&self, exit_code: i32, with_nextest: bool) {
        let mut runner = format!(
            "#!/usr/bin/env bash\n\
             cargo() {{\n\
             \x20 printf 'cargo-argv:%s\\n' \"$*\" >> \"$AI_MEMORY_FIXTURE_CARGO_LOG\"\n\
             {probe}\
             \x20 return {exit_code}\n\
             }}\n\
             export -f cargo\n",
            probe = self.probe("cargo"),
        );
        if with_nextest {
            runner.push_str("cargo-nextest() { return 0; }\nexport -f cargo-nextest\n");
        }
        runner.push_str(RUNNER_EXEC);
        std::fs::write(&self.runner, runner).unwrap();
    }

    /// Make the hook's `git rev-parse --local-env-vars` fail with `code`. The
    /// exported function shadows `git` for that one call and defers to the real
    /// binary for everything else, including the probes.
    fn fail_local_env_vars(&self, code: i32) {
        let runner = std::fs::read_to_string(&self.runner).unwrap();
        let prelude = runner
            .strip_suffix(RUNNER_EXEC)
            .expect("write_runner must run first");
        let git = format!(
            "git() {{\n\
             \x20 if [ \"$1\" = rev-parse ] && [ \"$2\" = --local-env-vars ]; then return {code}; fi\n\
             \x20 command git \"$@\"\n\
             }}\n\
             export -f git\n"
        );
        std::fs::write(&self.runner, format!("{prelude}{git}{RUNNER_EXEC}")).unwrap();
    }

    /// Seed a user hook whose own content precedes the managed block.
    fn write_user_hook(&self, prelude: &str) {
        std::fs::write(
            &self.hook,
            format!(
                "#!/usr/bin/env bash\n# A user hook that predates the managed block.\n{prelude}{}",
                self.probe("before"),
            ),
        )
        .unwrap();
    }

    /// Append the user's trailing content after the managed block's end marker.
    fn append_after_managed_block(&self) {
        let installed = std::fs::read_to_string(&self.hook).unwrap();
        assert!(
            installed
                .trim_end()
                .ends_with("# <<< ai-memory pre-push <<<"),
            "the managed block should close the installed hook:\n{installed}"
        );
        std::fs::write(&self.hook, format!("{installed}{}", self.probe("after"))).unwrap();
    }

    fn install_hook(&self) {
        self.install_hook_from(&self.hook_repo);
    }

    fn install_hook_from(&self, cwd: &Path) {
        let mut command = Command::new(&self.bash);
        command.arg(self.shell_arg(&repo_root().join("scripts/install-git-hooks.sh")));
        self.isolate(&mut command);
        let output = command.current_dir(cwd).output().unwrap();
        assert!(
            output.status.success(),
            "installer failed: stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// Run the installed hook with exactly the repository-local environment Git
    /// exports to a pre-push hook. Every injected path is inside the sandbox.
    fn run_hook(&self) -> std::process::Output {
        let mut command = Command::new(&self.bash);
        command.arg(self.shell_arg(&self.runner));
        self.isolate(&mut command);
        self.shell_env(&mut command);
        command
            .current_dir(&self.hook_repo)
            .env("GIT_DIR", self.hook_repo.join(".git"))
            .env("GIT_COMMON_DIR", self.hook_repo.join(".git"))
            .env("GIT_WORK_TREE", &self.hook_repo)
            .env("GIT_INDEX_FILE", self.hook_repo.join(".git").join("index"))
            .env("GIT_PREFIX", "")
            .env(
                "GIT_CONFIG_PARAMETERS",
                "'fixture.injected=from-parameters'",
            )
            .env("GIT_CONFIG_COUNT", "1")
            .env("GIT_CONFIG_KEY_0", "fixture.counted")
            .env("GIT_CONFIG_VALUE_0", "from-count");
        command.output().unwrap()
    }

    fn cargo_log(&self) -> String {
        std::fs::read_to_string(&self.cargo_log).unwrap_or_default()
    }

    fn caller_log(&self) -> String {
        std::fs::read_to_string(&self.caller_log).unwrap_or_default()
    }
}

#[test]
#[cfg(any(unix, windows))]
fn pre_push_hook_scrubs_the_repository_git_environment_before_cargo() {
    let Some(fixture) = PrePushFixture::new() else {
        return;
    };
    fixture.write_runner(0, false);
    fixture.install_hook();

    let output = fixture.run_hook();
    assert!(
        output.status.success(),
        "hook failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let log = fixture.cargo_log();
    let git_env = log_section(&log, "cargo");
    for leaked in [
        "GIT_DIR=",
        "GIT_COMMON_DIR=",
        "GIT_WORK_TREE=",
        "GIT_INDEX_FILE=",
        "GIT_CONFIG_PARAMETERS=",
        "GIT_CONFIG_COUNT=",
        "GIT_PREFIX=",
    ] {
        assert!(
            !git_env.contains(leaked),
            "{leaked} reached cargo; a fixture repo would act on the pushed checkout:\n{git_env}"
        );
    }
    for expected in [
        "GIT_CONFIG_NOSYSTEM=1",
        "GIT_CONFIG_GLOBAL=/dev/null",
        "GIT_CONFIG_SYSTEM=/dev/null",
    ] {
        assert!(
            git_env.contains(expected),
            "cargo should run with {expected}:\n{git_env}"
        );
    }

    // The decisive check: a child `git` aimed at the fixture repository must
    // land there, not in the repository whose hook is running.
    assert_same_directory(
        log_field(&log, "cargo-toplevel"),
        &fixture.fixture_toplevel,
        &format!("child git resolved the wrong repository:\n{log}"),
    );
    for (key, source) in [
        ("cargo-injected", "GIT_CONFIG_PARAMETERS"),
        ("cargo-counted", "GIT_CONFIG_COUNT"),
        ("cargo-global", "the global config"),
        ("cargo-system", "the system config"),
    ] {
        assert_eq!(
            log_field(&log, key),
            "",
            "{source} still reached the fixture repository:\n{log}"
        );
    }
}

#[test]
#[cfg(any(unix, windows))]
fn pre_push_hook_leaves_the_user_hook_environment_intact_around_the_block() {
    let Some(fixture) = PrePushFixture::new() else {
        return;
    };
    fixture.write_runner(0, false);
    fixture.write_user_hook("");
    fixture.install_hook();
    fixture.append_after_managed_block();

    let output = fixture.run_hook();
    assert!(
        output.status.success(),
        "hook failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let log = fixture.caller_log();
    for stage in ["before", "after"] {
        let git_env = log_section(&log, stage);
        for kept in ["GIT_DIR=", "GIT_INDEX_FILE=", "GIT_CONFIG_COUNT=1"] {
            assert!(
                git_env.contains(kept),
                "the scrub escaped the managed block and took {kept} from the {stage} content:\n{git_env}"
            );
        }
        // The scrub's own settings must not leak outward either: the caller
        // keeps its synthetic global/system config and never sees NOSYSTEM.
        assert!(
            !git_env.contains("GIT_CONFIG_GLOBAL=/dev/null")
                && !git_env.contains("GIT_CONFIG_SYSTEM=/dev/null"),
            "the {stage} content must keep the caller's own config paths:\n{git_env}"
        );
        assert!(
            !git_env.contains("GIT_CONFIG_NOSYSTEM"),
            "the {stage} content must not inherit the scrub's GIT_CONFIG_NOSYSTEM:\n{git_env}"
        );
        // The caller's Git still resolves through the inherited GIT_DIR, which
        // points at the hook's repository rather than the fixture repository
        // the command names.
        assert_same_directory(
            log_field(&log, &format!("{stage}-toplevel")),
            &fixture.hook_toplevel,
            &format!("the {stage} content lost the repository Git gave it:\n{log}"),
        );
        for (key, expected, source) in [
            ("global", "from-global-config", "the global config"),
            ("system", "from-system-config", "the system config"),
            ("injected", "from-parameters", "GIT_CONFIG_PARAMETERS"),
            ("counted", "from-count", "GIT_CONFIG_COUNT"),
        ] {
            assert_eq!(
                log_field(&log, &format!("{stage}-{key}")),
                expected,
                "the {stage} content lost {source}:\n{log}"
            );
        }
    }
    // The block's own shell options and exports stay inside it too: the block
    // is replaced in place, so user commands after it run with whatever it
    // leaves behind.
    for key in ["opts", "pipefail", "ssl"] {
        assert_eq!(
            log_field(&log, &format!("after-{key}")),
            log_field(&log, &format!("before-{key}")),
            "the managed block's {key} leaked into the trailing user content:\n{log}"
        );
    }
}

#[test]
#[cfg(any(unix, windows))]
fn pre_push_hook_reinstall_keeps_user_content_and_one_managed_block() {
    let Some(fixture) = PrePushFixture::new() else {
        return;
    };
    fixture.write_runner(0, false);
    fixture.write_user_hook("printf 'order-before\\n'\n");
    fixture.install_hook();
    fixture.append_after_managed_block();
    let original = std::fs::read_to_string(&fixture.hook).unwrap();
    let original = format!("{original}printf 'order-after\\n'\n");
    std::fs::write(&fixture.hook, &original).unwrap();
    fixture.install_hook();

    let installed = std::fs::read_to_string(&fixture.hook).unwrap();
    assert_eq!(
        installed, original,
        "reinstalling changed the hook's layout"
    );
    assert_eq!(
        installed.matches("# >>> ai-memory pre-push >>>").count(),
        1,
        "reinstalling duplicated the managed block:\n{installed}"
    );
    assert_eq!(
        installed.matches("printf 'before-begin\\n'").count(),
        1,
        "reinstalling lost or duplicated the user's leading content:\n{installed}"
    );
    assert_eq!(
        installed.matches("printf 'after-begin\\n'").count(),
        1,
        "reinstalling lost or duplicated the user's trailing content:\n{installed}"
    );

    let output = fixture.run_hook();
    assert!(
        output.status.success(),
        "reinstalled hook failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let log = fixture.cargo_log();
    assert_same_directory(
        log_field(&log, "cargo-toplevel"),
        &fixture.fixture_toplevel,
        "the scrub did not survive a reinstall",
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.find("order-before").unwrap() < stdout.find("pre-push: cargo").unwrap());
    assert!(stdout.find("pre-push: cargo").unwrap() < stdout.find("order-after").unwrap());
    fixture.write_runner(29, false);
    let failed = fixture.run_hook();
    assert_eq!(failed.status.code(), Some(29));
    assert!(!String::from_utf8_lossy(&failed.stdout).contains("order-after"));
}

#[test]
#[cfg(unix)]
fn pre_push_hook_extends_an_existing_dash_hook() {
    use std::os::unix::fs::PermissionsExt as _;

    let ambient_path = std::env::var_os("PATH").unwrap_or_default();
    let Some(dash) = resolve_in_path(&ambient_path, "dash").or_else(|| {
        ["/bin/dash", "/usr/bin/dash"]
            .into_iter()
            .map(PathBuf::from)
            .find(|candidate| is_executable_candidate(candidate))
    }) else {
        if cfg!(target_os = "linux") {
            let on_github_actions = std::env::var_os("GITHUB_ACTIONS")
                .is_some_and(|v| !v.is_empty() && v != "0" && v != "false");
            assert!(
                !on_github_actions,
                "the pre-push dash hook regression must run on Linux GitHub Actions, \
                 but dash was not found on PATH or at /bin/dash or /usr/bin/dash"
            );
        }
        eprintln!("skipping pre-push dash hook test: dash is not installed");
        return;
    };
    let Some(fixture) = PrePushFixture::new() else {
        return;
    };
    let cargo = Path::new(&fixture.path).join("cargo");
    std::fs::write(
        &cargo,
        "#!/bin/sh\nprintf 'cargo-test-args:%s\\n' \"$*\"\nexit \"$AI_MEMORY_FIXTURE_CARGO_EXIT\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&cargo, std::fs::Permissions::from_mode(0o755)).unwrap();

    let before = format!("#!{}\nprintf 'order-before\\n'\n", dash.display());
    std::fs::write(&fixture.hook, &before).unwrap();
    fixture.install_hook();
    let installed = std::fs::read_to_string(&fixture.hook).unwrap();
    assert!(installed.starts_with(&before));
    std::fs::write(
        &fixture.hook,
        format!("{installed}printf 'order-after\\n'\n"),
    )
    .unwrap();

    let run = |status: &str| {
        let mut command = Command::new(&fixture.git);
        fixture.isolate(&mut command);
        command
            .current_dir(&fixture.hook_repo)
            .env("AI_MEMORY_FIXTURE_CARGO_EXIT", status)
            .args(["hook", "run", "pre-push"])
            .output()
            .unwrap()
    };

    let success = run("0");
    assert!(success.status.success(), "{success:?}");
    // Git routes the hook's output to stderr for `git hook run`.
    let output = String::from_utf8_lossy(&success.stderr);
    let before = output.find("order-before").unwrap();
    let cargo = output
        .find("cargo-test-args:test --workspace --all-targets")
        .unwrap();
    assert!(before < cargo && cargo < output.find("order-after").unwrap());

    let failed = run("29");
    assert_eq!(failed.status.code(), Some(29), "{failed:?}");
    assert!(!String::from_utf8_lossy(&failed.stderr).contains("order-after"));
}

#[test]
#[cfg(any(unix, windows))]
fn pre_push_hook_stops_before_cargo_and_user_content_when_the_scrub_fails() {
    let Some(fixture) = PrePushFixture::new() else {
        return;
    };
    fixture.write_runner(0, false);
    fixture.fail_local_env_vars(23);
    // No `set -e` in the user hook: the block alone has to stop the push.
    fixture.write_user_hook("");
    fixture.install_hook();
    fixture.append_after_managed_block();

    let output = fixture.run_hook();
    assert_eq!(
        output.status.code(),
        Some(23),
        "a failed scrub must fail the hook: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        !fixture.cargo_log().contains("cargo-argv:"),
        "Cargo ran without the scrub:\n{}",
        fixture.cargo_log()
    );
    let caller = fixture.caller_log();
    assert!(
        caller.contains("before-begin") && !caller.contains("after-begin"),
        "the user's trailing content ran after the block failed:\n{caller}"
    );
}

#[test]
#[cfg(any(unix, windows))]
fn pre_push_hook_installs_from_a_linked_worktree_subdirectory() {
    let Some(fixture) = PrePushFixture::new() else {
        return;
    };
    fixture.git(
        &fixture.hook_repo,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "--allow-empty",
            "--no-gpg-sign",
            "-qm",
            "fixture",
        ],
    );
    let linked = fixture.hook_repo.parent().unwrap().join("linked checkout");
    fixture.git(
        &fixture.hook_repo,
        &["worktree", "add", "--detach", &fixture.git_arg(&linked)],
    );
    let nested = linked.join("nested");
    std::fs::create_dir(&nested).unwrap();
    assert!(linked.join(".git").is_file());
    fixture.install_hook_from(&nested);
    assert!(
        fixture.hook.is_file(),
        "linked worktrees must use the shared hook"
    );
    fixture.install_hook_from(&fixture.hook_repo);

    fixture.write_runner(0, false);
    let runner = std::fs::read_to_string(&fixture.runner).unwrap();
    std::fs::write(
        &fixture.runner,
        runner.replace(
            "exec bash \"$AI_MEMORY_FIXTURE_HOOK\"",
            "exec git hook run pre-push",
        ),
    )
    .unwrap();
    let mut command = Command::new(&fixture.bash);
    command.arg(fixture.shell_arg(&fixture.runner));
    fixture.isolate(&mut command);
    fixture.shell_env(&mut command);
    let output = command.current_dir(&nested).output().unwrap();
    assert!(
        output.status.success(),
        "Git failed to run the shared hook: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        log_field(&fixture.cargo_log(), "cargo-argv"),
        "test --workspace --all-targets"
    );
    assert_same_directory(
        log_field(&fixture.cargo_log(), "cargo-toplevel"),
        &fixture.fixture_toplevel,
        "the shared hook must isolate Cargo's Git environment",
    );
}

#[test]
#[cfg(any(unix, windows))]
fn pre_push_hook_refuses_configured_hooks_paths_without_writing() {
    for (scope, value) in [
        ("--local", ""),
        ("--local", ".git/hooks"),
        ("--local", "/dev/null"),
        ("--local", "custom hooks"),
        ("--global", "absolute"),
    ] {
        let Some(fixture) = PrePushFixture::new() else {
            return;
        };
        let shared = fixture.home.join("shared hooks");
        std::fs::create_dir(&shared).unwrap();
        let shared_hook = shared.join("pre-push");
        std::fs::write(&shared_hook, "#!/bin/sh\necho user-owned\n").unwrap();
        let path = if value == "absolute" {
            fixture.git_arg(&shared)
        } else {
            value.to_owned()
        };
        fixture.git(
            &fixture.hook_repo,
            &["config", scope, "core.hooksPath", &path],
        );
        let mut command = Command::new(&fixture.bash);
        command.arg(fixture.shell_arg(&repo_root().join("scripts/install-git-hooks.sh")));
        fixture.isolate(&mut command);
        let output = command.current_dir(&fixture.hook_repo).output().unwrap();
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("core.hooksPath is set"));
        assert!(!fixture.hook.exists());
        assert!(!fixture.hook_repo.join("custom hooks").exists());
        assert_eq!(
            std::fs::read_to_string(shared_hook).unwrap(),
            "#!/bin/sh\necho user-owned\n"
        );
        assert_eq!(
            fixture.git(&fixture.hook_repo, &["config", "--get", "core.hooksPath"]),
            path
        );
    }
}

#[test]
#[cfg(any(unix, windows))]
fn pre_push_hook_refuses_ambiguous_markers_without_replacing_the_user_hook() {
    let begin = "# >>> ai-memory pre-push >>>";
    let end = "# <<< ai-memory pre-push <<<";
    for body in [
        format!("{begin}\necho user-owned\n"),
        format!("echo user-owned\n{end}\n"),
        format!("{begin}\n{end}\n{begin}\n{end}\n"),
    ] {
        let Some(fixture) = PrePushFixture::new() else {
            return;
        };
        std::fs::write(&fixture.hook, &body).unwrap();
        let mut command = Command::new(&fixture.bash);
        command.arg(fixture.shell_arg(&repo_root().join("scripts/install-git-hooks.sh")));
        fixture.isolate(&mut command);
        let output = command.current_dir(&fixture.hook_repo).output().unwrap();
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("invalid managed markers"));
        assert_eq!(std::fs::read_to_string(&fixture.hook).unwrap(), body);
    }
}

#[test]
#[cfg(any(unix, windows))]
fn pre_push_hook_replaces_crlf_markers_and_stale_block_in_place() {
    let Some(fixture) = PrePushFixture::new() else {
        return;
    };
    let before = "#!/usr/bin/env bash\r\nprintf 'before\\n'\r\n";
    let after = "printf 'after\\n'\r\n";
    std::fs::write(&fixture.hook, format!("{before}# >>> ai-memory pre-push >>>\r\necho stale-block\r\n# <<< ai-memory pre-push <<<\r\n{after}")).unwrap();
    fixture.install_hook();
    let installed = std::fs::read_to_string(&fixture.hook).unwrap();
    assert!(
        installed.starts_with(before),
        "changed prefix: {installed:?}"
    );
    assert!(installed.ends_with(after), "changed suffix: {installed:?}");
    assert!(!installed.contains("stale-block"));
    assert!(installed.contains("git rev-parse --local-env-vars"));
    fixture.install_hook();
    assert_eq!(std::fs::read_to_string(&fixture.hook).unwrap(), installed);
}

#[test]
#[cfg(unix)]
fn pre_push_hook_preserves_an_unreadable_existing_hook() {
    use std::os::unix::fs::PermissionsExt;
    let Some(fixture) = PrePushFixture::new() else {
        return;
    };
    let original = "#!/usr/bin/env bash\necho user-owned\n";
    std::fs::write(&fixture.hook, original).unwrap();
    std::fs::set_permissions(&fixture.hook, std::fs::Permissions::from_mode(0o200)).unwrap();
    if std::fs::File::open(&fixture.hook).is_ok() {
        skip_pre_push_tests::<()>("the process can read a write-only file");
        return;
    }
    let mut command = Command::new(&fixture.bash);
    command.arg(fixture.shell_arg(&repo_root().join("scripts/install-git-hooks.sh")));
    fixture.isolate(&mut command);
    let output = command.current_dir(&fixture.hook_repo).output().unwrap();
    std::fs::set_permissions(&fixture.hook, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert!(
        !output.status.success(),
        "a read error must abort installation"
    );
    assert_eq!(std::fs::read_to_string(&fixture.hook).unwrap(), original);
}

/// A user hook that narrowed `IFS` before the managed block used to break the
/// split of `git rev-parse --local-env-vars`, leaving the whole newline-joined
/// list as one word.
#[test]
#[cfg(any(unix, windows))]
fn pre_push_hook_splits_the_local_env_var_list_under_a_narrowed_ifs() {
    let Some(fixture) = PrePushFixture::new() else {
        return;
    };
    fixture.write_runner(0, false);
    fixture.write_user_hook("IFS=:\n");
    fixture.install_hook();
    fixture.append_after_managed_block();

    let output = fixture.run_hook();
    assert!(
        output.status.success(),
        "the hook did not survive a narrowed IFS: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let log = fixture.cargo_log();
    assert_same_directory(
        log_field(&log, "cargo-toplevel"),
        &fixture.fixture_toplevel,
        "the scrub did not survive a narrowed IFS",
    );

    let caller = fixture.caller_log();
    for stage in ["before", "after"] {
        assert_eq!(
            log_field(&caller, &format!("{stage}-ifs")),
            "[:]",
            "the managed block changed the user hook's IFS:\n{caller}"
        );
    }
}

#[test]
#[cfg(any(unix, windows))]
fn pre_push_hook_keeps_the_full_tier_and_propagates_a_cargo_failure() {
    for (with_nextest, expected_argv, expected_notice) in [
        (
            true,
            "nextest run --workspace -P full",
            "pre-push: cargo nextest run --workspace -P full",
        ),
        (
            false,
            "test --workspace --all-targets",
            "pre-push: cargo test --workspace --all-targets (nextest not installed)",
        ),
    ] {
        let Some(fixture) = PrePushFixture::new() else {
            return;
        };
        fixture.write_runner(0, with_nextest);
        fixture.install_hook();

        let output = fixture.run_hook();
        assert!(
            output.status.success(),
            "hook failed with {expected_argv:?}: stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            log_field(&fixture.cargo_log(), "cargo-argv"),
            expected_argv,
            "wrong cargo invocation for nextest={with_nextest}"
        );
        assert!(
            String::from_utf8_lossy(&output.stdout).contains(expected_notice),
            "the hook stopped announcing what it runs: {}",
            String::from_utf8_lossy(&output.stdout)
        );
    }

    // A failing test run must still stop the push.
    let Some(fixture) = PrePushFixture::new() else {
        return;
    };
    fixture.write_runner(3, true);
    fixture.install_hook();
    let output = fixture.run_hook();
    assert_eq!(
        output.status.code(),
        Some(3),
        "the subshell swallowed cargo's exit status: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// The slow tier. These drive the real wrapper scripts, a fake `uname`, and
/// fake container engines, 10-20s each, and cannot break from an ordinary Rust
/// edit. `.config/nextest.toml` skips every `slow::` module in the everyday
/// profile; `-P full`, the pre-push hook, and CI run them.
mod slow {
    #![allow(unused_imports)]
    use super::*;

    #[cfg(unix)]
    #[test]
    fn macos_wrapper_routes_urls_by_real_subcommand() {
        for subcommand in ["install-mcp", "install-hooks", "setup-agent"] {
            let args = run_wrapper_on_fake_macos(&[subcommand]);
            assert!(
                !args.contains("AI_MEMORY_SERVER_URL=http://host.docker.internal:49374"),
                "{subcommand} renders host-side config and must keep loopback defaults; got {args}"
            );
        }

        let args = run_wrapper_on_fake_macos(&["status"]);
        assert!(
            args.contains("AI_MEMORY_SERVER_URL=http://host.docker.internal:49374"),
            "thin-client commands must reach the host server through Docker Desktop; got {args}"
        );

        let args = run_wrapper_on_fake_macos(&["search", "install-hooks"]);
        assert!(
            args.contains("AI_MEMORY_SERVER_URL=http://host.docker.internal:49374"),
            "only the actual subcommand should control URL routing; got {args}"
        );

        let args = run_wrapper_on_fake_macos(&["--config", "/tmp/config.toml", "install-hooks"]);
        assert!(
            !args.contains("AI_MEMORY_SERVER_URL=http://host.docker.internal:49374"),
            "global options before install-hooks must not hide the real subcommand; got {args}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn wrapper_keeps_stdin_attached_when_it_is_a_pipe() {
        let args = run_wrapper_with_piped_stdin(
            &["write-page", "--path", "notes/x.md", "--body", "-"],
            "# body that must survive the container boundary\n",
        );
        let flags: Vec<&str> = args.lines().collect();

        // Without `-i` docker gives the container a closed stdin, so `--body -`
        // reads an empty string and the page is persisted with frontmatter only —
        // silently, because the CLI still reports a successful write.
        assert!(
            flags.contains(&"-i"),
            "piped stdin must stay attached for `--body -`; got {args}"
        );
        // A pipe is not a terminal: asking for a TTY here makes docker fail with
        // "the input device is not a TTY".
        assert!(
            !flags.contains(&"-t") && !flags.contains(&"-it"),
            "no TTY may be requested when stdin is a pipe; got {args}"
        );
        assert!(
            flags
                .iter()
                .any(|arg| arg.starts_with("AI_MEMORY_SCOPE_CWD=/scope")),
            "an outside-home checkout must expose its bounded marker path; got {args}"
        );
        assert!(
            flags.iter().any(|arg| arg.ends_with(":/scope:ro")),
            "the marker scope mount must be read-only; got {args}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn wrapper_self_upgrade_rejects_a_checksum_mismatch() {
        let tmp = tempfile::tempdir().unwrap();
        let bin_dir = tmp.path().join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let wrapper = bin_dir.join("ai-memory");
        let original = read_repo("bin/ai-memory");
        std::fs::write(&wrapper, &original).unwrap();

        let payload = tmp.path().join("hostile-wrapper");
        std::fs::write(
            &payload,
            "#!/usr/bin/env bash\nprintf 'hostile payload executed\\n' >&2\nexit 91\n",
        )
        .unwrap();
        let curl = bin_dir.join("curl");
        std::fs::write(
            &curl,
            "#!/usr/bin/env bash\n\
         set -euo pipefail\n\
         url=''\n\
         out=''\n\
         while [ \"$#\" -gt 0 ]; do\n\
           case \"$1\" in\n\
             -o) out=\"$2\"; shift 2 ;;\n\
             -*) shift ;;\n\
             *) url=\"$1\"; shift ;;\n\
           esac\n\
         done\n\
         case \"$url\" in\n\
           *.sha256) printf '%064d  ai-memory-wrapper\\n' 0 > \"$out\" ;;\n\
           *) cp \"$FAKE_WRAPPER_PAYLOAD\" \"$out\" ;;\n\
         esac\n",
        )
        .unwrap();
        let docker = bin_dir.join("docker");
        std::fs::write(&docker, "#!/usr/bin/env bash\nexit 0\n").unwrap();
        {
            use std::os::unix::fs::PermissionsExt as _;
            for path in [&wrapper, &payload, &curl, &docker] {
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        }

        let path = format!(
            "{}:{}",
            shell_path(&bin_dir),
            std::env::var("PATH").unwrap_or_default()
        );
        let output = freshly_written_shell_script_command(&wrapper)
            .arg("upgrade")
            .env("PATH", path)
            .env("HOME", tmp.path())
            .env("XDG_DATA_HOME", tmp.path().join("data"))
            .env("AI_MEMORY_DOCKER", &docker)
            .env(
                "AI_MEMORY_WRAPPER_URL",
                "https://example.invalid/ai-memory-wrapper",
            )
            .env("FAKE_WRAPPER_PAYLOAD", &payload)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        // The wrapper self-update refuses the mismatched download, keeps the
        // original script, and never runs the hostile payload.
        assert!(
            stdout.contains("wrapper checksum mismatch; refusing update"),
            "stdout={stdout} stderr={stderr}"
        );
        assert!(
            !stderr.contains("hostile payload executed"),
            "stderr={stderr}"
        );
        assert_eq!(std::fs::read_to_string(&wrapper).unwrap(), original);
        // The native host-launch client, whose checksum the same fake curl also
        // fails, then fails closed instead of installing an unverified binary,
        // so the upgrade stops with a non-zero status (GHSA-f43g).
        assert!(
            !output.status.success(),
            "upgrade must fail closed on the native-client mismatch: stdout={stdout} stderr={stderr}"
        );
        assert!(
            stderr.contains("native host-launch client checksum mismatch"),
            "stderr={stderr}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn wrapper_self_upgrade_installs_and_runs_a_verified_payload() {
        let tmp = tempfile::tempdir().unwrap();
        let bin_dir = tmp.path().join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let wrapper = bin_dir.join("ai-memory");
        std::fs::write(&wrapper, read_repo("bin/ai-memory")).unwrap();

        let payload = tmp.path().join("verified-wrapper");
        let payload_body = "#!/usr/bin/env bash\nprintf 'verified wrapper executed\\n'\n";
        std::fs::write(&payload, payload_body).unwrap();
        let curl = bin_dir.join("curl");
        std::fs::write(
            &curl,
            "#!/usr/bin/env bash\n\
         set -euo pipefail\n\
         url=''\n\
         out=''\n\
         while [ \"$#\" -gt 0 ]; do\n\
           case \"$1\" in\n\
             -o) out=\"$2\"; shift 2 ;;\n\
             -*) shift ;;\n\
             *) url=\"$1\"; shift ;;\n\
           esac\n\
         done\n\
         case \"$url\" in\n\
           *.sha256) printf '%s  ai-memory-wrapper\\n' \"$FAKE_WRAPPER_CHECKSUM\" > \"$out\" ;;\n\
           *) cp \"$FAKE_WRAPPER_PAYLOAD\" \"$out\" ;;\n\
         esac\n",
        )
        .unwrap();
        {
            use std::os::unix::fs::PermissionsExt as _;
            for path in [&wrapper, &payload, &curl] {
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        }

        let path = format!(
            "{}:{}",
            shell_path(&bin_dir),
            std::env::var("PATH").unwrap_or_default()
        );
        let output = freshly_written_shell_script_command(&wrapper)
            .arg("upgrade")
            .env("PATH", path)
            .env("HOME", tmp.path())
            .env(
                "AI_MEMORY_WRAPPER_URL",
                "https://example.invalid/ai-memory-wrapper",
            )
            .env("FAKE_WRAPPER_PAYLOAD", &payload)
            .env("FAKE_WRAPPER_CHECKSUM", sha256_file(&payload))
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "upgrade failed: stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("verified wrapper executed"));
        assert_eq!(std::fs::read_to_string(&wrapper).unwrap(), payload_body);
    }

    #[cfg(unix)]
    #[test]
    fn hook_installer_rejects_a_checksum_mismatch_before_writing_scripts() {
        let tmp = tempfile::tempdir().unwrap();
        let bin_dir = tmp.path().join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let curl = bin_dir.join("curl");
        std::fs::write(
            &curl,
            "#!/usr/bin/env bash\n\
         set -euo pipefail\n\
         url=''\n\
         out=''\n\
         while [ \"$#\" -gt 0 ]; do\n\
           case \"$1\" in\n\
             -o) out=\"$2\"; shift 2 ;;\n\
             -*) shift ;;\n\
             *) url=\"$1\"; shift ;;\n\
           esac\n\
         done\n\
         case \"$url\" in\n\
           *.sha256) printf '%064d  ai-memory-hooks.tar.gz\\n' 0 > \"$out\" ;;\n\
           *) printf 'not the expected archive' > \"$out\" ;;\n\
         esac\n",
        )
        .unwrap();
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&curl, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let path = format!(
            "{}:{}",
            shell_path(&bin_dir),
            std::env::var("PATH").unwrap_or_default()
        );
        let destination = tmp.path().join("hooks");
        let output = shell_script_command(&repo_root().join("scripts/install-hooks.sh"))
            .args(["--agent", "claude-code", "--to"])
            .arg(&destination)
            .env("PATH", path)
            .env("HOME", tmp.path())
            .output()
            .unwrap();
        assert!(
            !output.status.success(),
            "checksum mismatch must fail closed"
        );
        assert!(
            String::from_utf8_lossy(&output.stderr)
                .contains("hook bundle checksum mismatch; refusing installation")
        );
        let agent_dir = destination.join("claude-code");
        assert!(
            !agent_dir.exists() || std::fs::read_dir(agent_dir).unwrap().next().is_none(),
            "no hook script may be written before archive verification"
        );
    }

    #[cfg(unix)]
    #[test]
    fn hook_installer_writes_only_expected_files_from_a_verified_archive() {
        const HOOKS: &[&str] = &[
            "post-tool-use",
            "pre-compact",
            "pre-tool-use",
            "session-end",
            "session-start",
            "stop",
            "subagent-start",
            "subagent-stop",
            "user-prompt-submit",
        ];

        let names = installed_hook_names("claude-code", "claude-code", HOOKS);
        let expected = HOOKS
            .iter()
            .map(|hook| format!("{hook}.sh"))
            .collect::<Vec<_>>();
        assert_eq!(names, expected);
    }

    #[cfg(unix)]
    #[test]
    fn hook_installer_writes_only_command_code_stable_events() {
        const HOOKS: &[&str] = &["post-tool-use", "pre-tool-use", "session-start", "stop"];

        let names = installed_hook_names("cmdc", "command-code", HOOKS);
        let expected = HOOKS
            .iter()
            .map(|hook| format!("{hook}.sh"))
            .collect::<Vec<_>>();
        assert_eq!(names, expected);
    }

    // The installer lists each agent's scripts by hand, so a bundle that gains
    // or loses a script leaves the list stale: a script the list still asks for
    // aborts the install, and one it never asks for is silently not installed.
    // Feeding it the file names the repository bundles really ship catches both.
    #[cfg(unix)]
    #[test]
    fn hook_installer_installs_every_script_each_shipped_bundle_has() {
        for agent in [
            "claude-code",
            "codex",
            "cursor",
            "gemini-cli",
            "antigravity-cli",
            "grok",
            "kimi-code",
            "kiro-cli",
            "command-code",
        ] {
            let mut shipped = std::fs::read_dir(repo_root().join("hooks").join(agent))
                .unwrap()
                .filter_map(|entry| {
                    let name = entry.unwrap().file_name().into_string().unwrap();
                    name.strip_suffix(".sh").map(str::to_owned)
                })
                .collect::<Vec<_>>();
            shipped.sort();
            let hooks = shipped.iter().map(String::as_str).collect::<Vec<_>>();
            let expected = shipped
                .iter()
                .map(|hook| format!("{hook}.sh"))
                .collect::<Vec<_>>();

            let installed = installed_hook_names(agent, agent, &hooks);
            assert_eq!(installed, expected, "{agent}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn managed_host_commands_use_native_path_and_remote_server_without_docker() {
        let tmp = tempfile::tempdir().unwrap();
        let native = tmp.path().join("native-ai-memory");
        let docker = tmp.path().join("docker");
        let record = tmp.path().join("native-record.txt");
        let docker_record = tmp.path().join("docker-record.txt");
        std::fs::write(
        &native,
        format!(
            "#!/usr/bin/env bash\n\
             printf 'server=%s\\nauth=%s\\npath=%s\\n' \"$AI_MEMORY_SERVER_URL\" \"$AI_MEMORY_AUTH_TOKEN\" \"$PATH\" > {}\n\
             printf 'arg=%s\\n' \"$@\" >> {}\n",
            shell_path(&record),
            shell_path(&record)
        ),
    )
    .unwrap();
        std::fs::write(
            &docker,
            format!(
                "#!/usr/bin/env bash\nprintf '%s\\n' \"$@\" > {}\nexit 99\n",
                shell_path(&docker_record)
            ),
        )
        .unwrap();
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&native, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::set_permissions(&docker, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let host_path = format!(
            "{}:{}",
            shell_path(tmp.path()),
            std::env::var("PATH").unwrap_or_default()
        );
        let commands: &[&[&str]] = &[
            &["run", "codex", "--yolo", "resume"],
            &["show", "--json", "--no-scan"],
            &["continue", "--workspace", "work", "--yolo"],
            &["resume", "--workspace", "work", "--limit", "5"],
            &["workstreams", "--limit", "5", "--json"],
            &["rename-workstream", "--from", "old", "--to", "new"],
        ];
        for args in commands {
            let output = shell_script_command(&repo_root().join("bin/ai-memory"))
                .args(args.iter().copied())
                .env("AI_MEMORY_NATIVE_BIN", &native)
                .env("AI_MEMORY_DOCKER", &docker)
                .env("AI_MEMORY_SERVER_URL", "http://192.168.0.90:49374")
                .env("AI_MEMORY_AUTH_TOKEN", "remote-test-token")
                .env("PATH", &host_path)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "wrapper failed for {args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            let mut expected = format!(
                "server=http://192.168.0.90:49374\n\
             auth=remote-test-token\n\
             path={host_path}\n"
            );
            for arg in *args {
                expected.push_str(&format!("arg={arg}\n"));
            }
            assert_eq!(std::fs::read_to_string(&record).unwrap(), expected);
        }
        assert!(
            !docker_record.exists(),
            "managed host command entered Docker"
        );
    }

    /// `run` auto-wires hooks whose command is the native client's own path,
    /// so the client must not live where a cache flush deletes it, and its
    /// release `hooks/` bundle must sit beside it for script-based harnesses.
    #[cfg(unix)]
    #[test]
    fn wrapper_installs_native_client_and_hook_bundle_outside_the_cache() {
        use std::os::unix::fs::PermissionsExt as _;

        let tmp = tempfile::tempdir().unwrap();
        let release = tmp.path().join("release");
        std::fs::create_dir_all(release.join("hooks/claude-code")).unwrap();
        let record = tmp.path().join("native-record.txt");
        std::fs::write(
            release.join("ai-memory"),
            format!(
                "#!/usr/bin/env bash\nprintf '%s\\n' \"$@\" > {}\n",
                shell_path(&record)
            ),
        )
        .unwrap();
        std::fs::set_permissions(
            release.join("ai-memory"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        std::fs::write(
            release.join("hooks/claude-code/session-start.sh"),
            "#!/bin/sh\n",
        )
        .unwrap();
        let tarball = tmp.path().join("release.tar.gz");
        let tar = Command::new("tar")
            .arg("-czf")
            .arg(&tarball)
            .arg("-C")
            .arg(&release)
            .arg(".")
            .status()
            .unwrap();
        assert!(tar.success(), "building the fake release tarball failed");
        let sum = sha256_file(&tarball);

        // Serve the tarball and its checksum the way the GitHub release does;
        // the checksum names the asset the wrapper asked for.
        let bin = tmp.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let curl = bin.join("curl");
        std::fs::write(
            &curl,
            format!(
                "#!/usr/bin/env bash\n\
                 url=''; out=''\n\
                 while [ \"$#\" -gt 0 ]; do\n\
                   case \"$1\" in\n\
                     -o) out=\"$2\"; shift 2 ;;\n\
                     -*) shift ;;\n\
                     *) url=\"$1\"; shift ;;\n\
                   esac\n\
                 done\n\
                 case \"$url\" in\n\
                   *.tar.gz.sha256) body=\"{sum}  $(basename \"${{url%.sha256}}\")\" ;;\n\
                   *.tar.gz) cp {tarball} \"$out\"; exit 0 ;;\n\
                   *) exit 22 ;;\n\
                 esac\n\
                 if [ -n \"$out\" ]; then printf '%s\\n' \"$body\" > \"$out\"; else printf '%s\\n' \"$body\"; fi\n",
                tarball = shell_path(&tarball),
            ),
        )
        .unwrap();
        let docker = bin.join("docker");
        let docker_record = tmp.path().join("docker-record.txt");
        std::fs::write(
            &docker,
            format!(
                "#!/usr/bin/env bash\nprintf '%s\\n' \"$@\" > {}\nexit 99\n",
                shell_path(&docker_record)
            ),
        )
        .unwrap();
        for script in [&curl, &docker] {
            std::fs::set_permissions(script, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let path = format!(
            "{}:{}",
            shell_path(&bin),
            std::env::var("PATH").unwrap_or_default()
        );

        // Default data home, then an explicit XDG_DATA_HOME.
        for (case, xdg_data_home) in [("default", false), ("xdg", true)] {
            let home = tmp.path().join(format!("home-{case}"));
            let cache = tmp.path().join(format!("cache-{case}"));
            let data_home = if xdg_data_home {
                tmp.path().join(format!("data-{case}"))
            } else {
                home.join(".local/share")
            };
            std::fs::create_dir_all(&home).unwrap();
            let _ = std::fs::remove_file(&record);

            let mut command = shell_script_command(&repo_root().join("bin/ai-memory"));
            command
                .args(["workstreams", "--limit", "5"])
                .env("HOME", &home)
                .env("XDG_CACHE_HOME", &cache)
                .env("AI_MEMORY_DOCKER", &docker)
                .env("PATH", &path)
                .env_remove("AI_MEMORY_NATIVE_BIN");
            if xdg_data_home {
                command.env("XDG_DATA_HOME", &data_home);
            } else {
                command.env_remove("XDG_DATA_HOME");
            }
            let output = command.output().unwrap();
            assert!(
                output.status.success(),
                "{case}: wrapper failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );

            let runner = data_home.join("ai-memory/native-runner");
            assert!(
                runner.join("ai-memory").is_file(),
                "{case}: native client missing from {}",
                runner.display()
            );
            assert!(
                runner.join("hooks/claude-code/session-start.sh").is_file(),
                "{case}: release hooks bundle not kept beside the client"
            );
            assert!(
                !cache.join("ai-memory/native-runner").exists(),
                "{case}: native client was installed under the cache"
            );
            assert_eq!(
                std::fs::read_to_string(&record).unwrap(),
                "workstreams\n--limit\n5\n",
                "{case}: wrapper did not exec the installed client"
            );
        }
        assert!(
            !docker_record.exists(),
            "managed host command entered Docker"
        );
    }

    #[cfg(unix)]
    #[test]
    fn wrapper_upgrade_does_not_claim_an_updated_remote_server_is_stale() {
        let tmp = tempfile::tempdir().unwrap();
        let docker = tmp.path().join("docker");
        std::fs::write(
            &docker,
            "#!/usr/bin/env bash\n\
         case \"$1\" in\n\
           pull | ps) exit 0 ;;\n\
           *) exit 1 ;;\n\
         esac\n",
        )
        .unwrap();
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&docker, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        let output = shell_script_command(&repo_root().join("bin/ai-memory"))
            .arg("upgrade")
            .env("AI_MEMORY_DOCKER", &docker)
            .env("AI_MEMORY_SKIP_SELF_UPGRADE", "1")
            .env("AI_MEMORY_SERVER_URL", "http://192.168.0.90:49374")
            .env("HOME", tmp.path())
            .env("XDG_DATA_HOME", tmp.path().join("data"))
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "wrapper failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains("does not\n  inspect or redeploy the remote server"));
        assert!(stdout.contains("If that host is not already current"));
        assert!(!stdout.contains("remote server still\n  runs the previous version"));
    }

    #[cfg(unix)]
    #[test]
    fn docker_wrapper_completions_tolerate_an_early_reader_close() {
        let tmp = tempfile::tempdir().unwrap();
        let docker = tmp.path().join("docker");
        std::fs::write(
            &docker,
            "#!/usr/bin/env bash\n\
         if [ \"$1\" = info ]; then\n\
           printf '[name=seccomp,profile=default]\\n'\n\
           exit 0\n\
         fi\n\
         if [ \"$1\" = run ]; then\n\
           i=0\n\
           while [ \"$i\" -lt 20000 ]; do\n\
             printf 'complete -c ai-memory -n condition-%s\\n' \"$i\"\n\
             i=$((i + 1))\n\
           done\n\
           exit 0\n\
         fi\n\
         exit 1\n",
        )
        .unwrap();
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&docker, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        let mut child = shell_script_command(&repo_root().join("bin/ai-memory"))
            .args(["completions", "fish"])
            .env("AI_MEMORY_DOCKER", &docker)
            .env("AI_MEMORY_NO_TTY", "1")
            .env("AI_MEMORY_NO_VERSION_CHECK", "1")
            .env("AI_MEMORY_DATA_VOLUME", "test-ai-memory-data")
            .env("HOME", tmp.path())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdout = std::io::BufReader::new(child.stdout.take().unwrap());
        let mut first_line = String::new();
        stdout.read_line(&mut first_line).unwrap();
        drop(stdout);

        let output = child.wait_with_output().unwrap();
        assert_eq!(first_line, "complete -c ai-memory -n condition-0\n");
        assert!(
            output.status.success(),
            "early close should stay quiet and successful: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            !String::from_utf8_lossy(&output.stderr).contains("broken pipe"),
            "wrapper leaked Docker's broken-pipe diagnostic: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[cfg(unix)]
    #[test]
    fn docker_wrapper_completions_preserve_helper_failure_without_partial_output() {
        let tmp = tempfile::tempdir().unwrap();
        let docker = tmp.path().join("docker");
        std::fs::write(
            &docker,
            "#!/usr/bin/env bash\n\
         if [ \"$1\" = info ]; then\n\
           printf '[name=seccomp,profile=default]\\n'\n\
           exit 0\n\
         fi\n\
         if [ \"$1\" = run ]; then\n\
           printf 'partial completion output\\n'\n\
           printf 'helper failed\\n' >&2\n\
           exit 42\n\
         fi\n\
         exit 1\n",
        )
        .unwrap();
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&docker, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        let output = shell_script_command(&repo_root().join("bin/ai-memory"))
            .args(["completions", "fish"])
            .env("AI_MEMORY_DOCKER", &docker)
            .env("AI_MEMORY_NO_TTY", "1")
            .env("AI_MEMORY_NO_VERSION_CHECK", "1")
            .env("AI_MEMORY_DATA_VOLUME", "test-ai-memory-data")
            .env("HOME", tmp.path())
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(42));
        assert!(
            output.stdout.is_empty(),
            "failed helper leaked partial completions: {}",
            String::from_utf8_lossy(&output.stdout)
        );
        assert_eq!(String::from_utf8_lossy(&output.stderr), "helper failed\n");
    }

    #[cfg(unix)]
    #[test]
    fn wrapper_forwards_claude_config_dir_to_helper_container() {
        let args = run_wrapper_with_fake_docker_and_claude_config(
            &["install-hooks", "--agent", "claude-code", "--apply"],
            "[name=seccomp,profile=default]",
            "/home/alice/.config/claude",
        );
        assert!(
            args.contains("-e\nCLAUDE_CONFIG_DIR"),
            "wrapper must forward Claude's config root; got {args}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn wrapper_forwards_agent_config_homes_to_helper_container() {
        let agent_homes = [
            ("CODEX_HOME", "/home/alice/.config/codex"),
            ("COPILOT_HOME", "/home/alice/.config/copilot"),
            ("GEMINI_CLI_HOME", "/home/alice/.config/gemini"),
            ("GROK_HOME", "/home/alice/.config/grok"),
            ("JUNIE_HOME", "/home/alice/.config/junie"),
            ("KIMI_CODE_HOME", "/home/alice/.config/kimi"),
            ("KIRO_HOME", "/home/alice/.config/kiro"),
            ("HERMES_HOME", "/home/alice/.config/hermes"),
            ("QWEN_HOME", "/home/alice/.config/qwen"),
            ("QWEN_RUNTIME_DIR", "/home/alice/.qwen-runtime"),
        ];

        for subcommand in ["backup-agents", "restore-agents"] {
            let args_with_env = run_wrapper_with_fake_docker_env(
                &[subcommand],
                FakeInfo::Docker("[name=seccomp,profile=default]"),
                None,
                None,
                None,
                &agent_homes,
            );
            for (var, _) in agent_homes {
                assert!(
                    args_with_env.contains(&format!("-e\n{var}")),
                    "wrapper must forward {var} for {subcommand}; got {args_with_env}"
                );
            }

            let args_unset = run_wrapper_with_fake_docker_env(
                &[subcommand],
                FakeInfo::Docker("[name=seccomp,profile=default]"),
                None,
                None,
                None,
                &[],
            );
            for (var, _) in agent_homes {
                assert!(
                    !args_unset.contains(&format!("-e\n{var}")),
                    "wrapper must omit unset {var} for {subcommand}; got {args_unset}"
                );
            }
        }
    }

    /// `install-mcp`, `setup-agent`, `install-skills`, `doctor` and
    /// `uninstall` resolve Prime Agent's, Cline's, Hermes's and OMP's config
    /// paths from these variables inside the helper.
    #[cfg(unix)]
    #[test]
    fn wrapper_forwards_mcp_relocation_vars_to_helper_container() {
        let relocations = [
            ("HERMES_DATA_DIR_SUFFIX", "-work"),
            ("PRIME_AGENT_CODING_AGENT_DIR", "/home/alice/.prime"),
            ("CLINE_MCP_SETTINGS_PATH", "/home/alice/cline.json"),
            ("MINIMAX_DATA_DIR", "/home/alice/.minimax-work"),
            ("ATOMCODE_HOME", "/home/alice/.atomcode-work"),
            ("OMP_PROFILE", "work"),
            ("PI_PROFILE", "work"),
            ("PI_CODING_AGENT_DIR", "/home/alice/.pi-agent"),
            ("PI_CONFIG_DIR", ".omp-alt"),
        ];

        for subcommand in [
            "install-mcp",
            "setup-agent",
            "install-skills",
            "doctor",
            "uninstall",
        ] {
            let args_with_env = run_wrapper_with_fake_docker_env(
                &[subcommand],
                FakeInfo::Docker("[name=seccomp,profile=default]"),
                None,
                None,
                None,
                &relocations,
            );
            for (var, _) in relocations {
                assert!(
                    args_with_env.contains(&format!("-e\n{var}")),
                    "wrapper must forward {var} for {subcommand}; got {args_with_env}"
                );
            }

            let args_unset = run_wrapper_with_fake_docker_env(
                &[subcommand],
                FakeInfo::Docker("[name=seccomp,profile=default]"),
                None,
                None,
                None,
                &[],
            );
            for (var, _) in relocations {
                assert!(
                    !args_unset.contains(&format!("-e\n{var}")),
                    "wrapper must omit unset {var} for {subcommand}; got {args_unset}"
                );
            }
        }
    }

    /// `message pop` and `message list --claimable-only` declare this
    /// machine's environment label (#3008) from inside the helper, so a label
    /// set only in the environment has to reach it (#3114).
    #[cfg(unix)]
    #[test]
    fn wrapper_forwards_messaging_environment_to_helper_container() {
        const LABEL: &str = "AI_MEMORY_MESSAGING__ENVIRONMENT";

        let args = run_wrapper_with_fake_docker_and_forwarded_env(
            &["message", "pop"],
            "[name=seccomp,profile=default]",
            &[(LABEL, "laptop")],
        );
        assert!(
            args.contains(&format!("-e\n{LABEL}\n")),
            "wrapper must forward {LABEL}; got {args}"
        );

        let args = run_wrapper_with_fake_docker_and_forwarded_env(
            &["message", "pop"],
            "[name=seccomp,profile=default]",
            &[],
        );
        assert!(
            !args.contains(LABEL),
            "wrapper must omit unset {LABEL}; got {args}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn rootless_docker_uses_root_uid_only_for_host_config_commands() {
        let rootless_info = "[name=apparmor name=seccomp,profile=default name=rootless]";

        for subcommand in [
            "install-mcp",
            "install-hooks",
            "setup-agent",
            "install-instructions",
            "install-skills",
            // uninstall edits the same host agent-config files; backup writes
            // its tarball to a host path, and restore reads one — same bind
            // mounts, same UID rule.
            "uninstall",
            "backup",
            "restore",
            "backup-agents",
            "export-okf",
            "restore-agents",
        ] {
            let args = run_wrapper_with_fake_docker(&[subcommand], rootless_info);
            assert!(
                args.contains("-u\n0:0"),
                "{subcommand} writes host bind-mounted files and must run as root \
             under rootless Docker so the write lands as the real host user \
             (rootlesskit only maps container UID 0 back to it); got {args}"
            );
        }

        let args = run_wrapper_with_fake_docker(&["status"], rootless_info);
        assert!(
            !args.contains("-u\n0:0"),
            "thin-client commands only touch the /data named volume, which isn't \
         host-visible, so they must keep the host-UID mapping; got {args}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn fake_macos_rootless_docker_keeps_root_uid_for_host_config_commands() {
        let args = run_wrapper_with_fake_rootless_docker_on_fake_macos(&["install-mcp"]);
        assert!(
            args.contains("-u\n0:0"),
            "macOS rootless Docker still needs uid 0 for host config writes; got {args}"
        );

        let args = run_wrapper_with_fake_rootless_docker_on_fake_macos(&["status"]);
        assert!(
            !args.contains("-u\n0:0"),
            "macOS thin-client commands should keep Docker Desktop's default uid; got {args}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn fake_macos_rootful_docker_keeps_default_uid_for_host_config_commands() {
        let args = run_wrapper_with_fake_docker_and_uname(
            &["install-mcp"],
            "[name=seccomp,profile=default]",
            Some("Darwin"),
        );
        assert!(
            !args.contains("-u\n0:0") && !args.contains("-u\n"),
            "macOS rootful Docker should keep Docker Desktop's default uid; got {args}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn rootful_docker_keeps_host_uid_for_host_config_commands() {
        let rootful_info = "[name=seccomp,profile=default]";

        let args = run_wrapper_with_fake_docker(&["install-hooks"], rootful_info);
        assert!(
            !args.contains("-u\n0:0"),
            "rootful Docker must not switch to root UID — that would write \
         ~/.local/share/ai-memory/hooks owned by root instead of the invoking \
         user; got {args}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn selinux_enforcing_disables_labels_only_for_host_file_commands() {
        let selinux_info = "[name=seccomp,profile=default name=selinux name=cgroupns]";

        for subcommand in [
            "install-mcp",
            "install-hooks",
            "setup-agent",
            "install-instructions",
            "install-skills",
            "uninstall",
            "backup",
            "restore",
            "backup-agents",
            "export-okf",
            "restore-agents",
        ] {
            let args = run_wrapper_with_fake_selinux(&[subcommand], selinux_info, "Enforcing");
            assert!(
                args.contains("--security-opt\nlabel=disable"),
                "{subcommand} writes bind-mounted host files and needs the scoped \
             SELinux exception; got {args}"
            );
        }

        let args = run_wrapper_with_fake_selinux(&["status"], selinux_info, "Enforcing");
        assert!(
            !args.contains("label=disable"),
            "thin-client commands must retain SELinux label confinement; got {args}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn selinux_label_exception_requires_enforcement_and_daemon_support() {
        let selinux_info = "[name=seccomp,profile=default name=selinux name=cgroupns]";
        let args = run_wrapper_with_fake_selinux(&["install-mcp"], selinux_info, "Permissive");
        assert!(
            !args.contains("label=disable"),
            "permissive hosts do not need a label exception; got {args}"
        );

        let args = run_wrapper_with_fake_selinux(
            &["install-mcp"],
            "[name=seccomp,profile=default name=cgroupns]",
            "Enforcing",
        );
        assert!(
            !args.contains("label=disable"),
            "a daemon without SELinux support must not receive SELinux options; got {args}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn posix_wrapper_forwards_subscription_oauth_tokens_without_putting_values_in_argv() {
        let tokens = [
            ("ANTHROPIC_OAUTH_TOKEN", "oauth-canary-primary"),
            ("CLAUDE_CODE_OAUTH_TOKEN", "oauth-canary-fallback"),
        ];
        let args = run_wrapper_with_fake_docker_and_forwarded_env(
            &["llm-test", "--provider", "anthropic-oauth"],
            "[name=seccomp,profile=default]",
            &tokens,
        );
        let args: Vec<&str> = args.lines().collect();

        for (name, value) in tokens {
            assert!(
                args.windows(2).any(|pair| pair == ["-e", name]),
                "wrapper must forward {name} by name; got {args:?}"
            );
            assert!(
                !args.iter().any(|arg| arg.contains(value)),
                "wrapper must not put the value of {name} in Docker argv"
            );
        }
    }

    /// The two embedding-prefix env vars are forwarded on PRESENCE, not
    /// non-emptiness, unlike every other var in the loop: an operator sets
    /// one to the empty string to clear a `config.toml`-configured prefix
    /// without editing the file (see `Config::load`'s figment overlay in
    /// `ai-memory-cli/src/config.rs`), and that override only reaches the
    /// server if the wrapper forwards the (empty) variable rather than
    /// dropping it the way a plain `[ -n ]` check would.
    #[cfg(unix)]
    #[test]
    fn posix_wrapper_forwards_embedding_prefixes_by_presence_not_non_emptiness() {
        const QUERY: &str = "AI_MEMORY_EMBEDDING_QUERY_PREFIX";
        const DOC: &str = "AI_MEMORY_EMBEDDING_DOCUMENT_PREFIX";
        let has_e = |args: &[&str], name: &str| args.windows(2).any(|pair| pair == ["-e", name]);

        // Unset: neither var forwarded (the loop must not invent a value).
        let args =
            run_wrapper_with_fake_docker_and_forwarded_env(&["llm-test"], "[name=seccomp]", &[]);
        let lines: Vec<&str> = args.lines().collect();
        assert!(
            !has_e(&lines, QUERY),
            "unset must not be forwarded; got {lines:?}"
        );
        assert!(
            !has_e(&lines, DOC),
            "unset must not be forwarded; got {lines:?}"
        );

        // Empty: forwarded anyway — this is the override case.
        let args = run_wrapper_with_fake_docker_and_forwarded_env(
            &["llm-test"],
            "[name=seccomp]",
            &[(QUERY, ""), (DOC, "")],
        );
        let lines: Vec<&str> = args.lines().collect();
        assert!(
            has_e(&lines, QUERY),
            "an empty (but present) value must still be forwarded; got {lines:?}"
        );
        assert!(
            has_e(&lines, DOC),
            "an empty (but present) value must still be forwarded; got {lines:?}"
        );

        // Whitespace-only: also present, also forwarded — this loop must
        // not apply any trimming/emptiness judgement of its own.
        let args = run_wrapper_with_fake_docker_and_forwarded_env(
            &["llm-test"],
            "[name=seccomp]",
            &[(QUERY, "   "), (DOC, "   ")],
        );
        let lines: Vec<&str> = args.lines().collect();
        assert!(
            has_e(&lines, QUERY),
            "whitespace-only must still be forwarded; got {lines:?}"
        );
        assert!(
            has_e(&lines, DOC),
            "whitespace-only must still be forwarded; got {lines:?}"
        );

        // Non-empty: forwarded, same as every other var.
        let args = run_wrapper_with_fake_docker_and_forwarded_env(
            &["llm-test"],
            "[name=seccomp]",
            &[(QUERY, "query: "), (DOC, "passage: ")],
        );
        let lines: Vec<&str> = args.lines().collect();
        assert!(
            has_e(&lines, QUERY),
            "a non-empty value must be forwarded; got {lines:?}"
        );
        assert!(
            has_e(&lines, DOC),
            "a non-empty value must be forwarded; got {lines:?}"
        );
    }

    // The Windows mirror of macos_wrapper_routes_urls_by_real_subcommand: Docker
    // Desktop gives Linux containers no host networking on Windows either, so the
    // helper container cannot reach the host-published server over loopback.
    #[cfg(windows)]
    #[test]
    fn windows_wrapper_routes_urls_by_real_subcommand() {
        for subcommand in ["install-mcp", "install-hooks", "setup-agent"] {
            let args = run_powershell_wrapper(&[subcommand]);
            assert!(
                !args.contains("AI_MEMORY_SERVER_URL=http://host.docker.internal:49374"),
                "{subcommand} renders host-side config and must keep loopback defaults; got {args}"
            );
        }

        let args = run_powershell_wrapper(&["status"]);
        assert!(
            args.contains("AI_MEMORY_SERVER_URL=http://host.docker.internal:49374"),
            "thin-client commands must reach the host server through Docker Desktop; got {args}"
        );

        let args = run_powershell_wrapper(&["search", "install-hooks"]);
        assert!(
            args.contains("AI_MEMORY_SERVER_URL=http://host.docker.internal:49374"),
            "only the actual subcommand should control URL routing; got {args}"
        );

        let args = run_powershell_wrapper(&["--config", "C:\\tmp\\config.toml", "install-hooks"]);
        assert!(
            !args.contains("AI_MEMORY_SERVER_URL=http://host.docker.internal:49374"),
            "global options before install-hooks must not hide the real subcommand; got {args}"
        );

        // A homelab/remote server is configured through the environment, and the
        // helper container must not be redirected back at the local Docker host.
        let args =
            run_powershell_wrapper_with_server_url(&["status"], Some("http://192.168.1.50:49374"));
        assert!(
            !args.contains("AI_MEMORY_SERVER_URL=http://host.docker.internal:49374"),
            "an explicit AI_MEMORY_SERVER_URL must win over the Docker Desktop alias; got {args}"
        );
        assert!(
            args.contains("-e AI_MEMORY_SERVER_URL"),
            "an explicit AI_MEMORY_SERVER_URL must still be forwarded by name; got {args}"
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_wrapper_upgrades_after_valid_global_options_only() {
        for args in [
            &["upgrade"][..],
            &["--config", "C:\\tmp\\config with spaces.toml", "upgrade"],
            &["--config=C:\\tmp\\config.toml", "upgrade"],
            &["--data-dir", "C:\\tmp\\data", "upgrade"],
            &["--data-dir=C:\\tmp\\data", "upgrade"],
            &["--language", "pt-BR", "upgrade"],
            &["--language=es_AR.UTF-8", "upgrade"],
        ] {
            let docker = run_powershell_wrapper(args);
            assert!(
                docker.starts_with("pull "),
                "valid global options must not hide the wrapper-only upgrade; args={args:?}, docker={docker}"
            );
        }

        for args in [
            &["--unknown", "upgrade"][..],
            &["--help", "upgrade"],
            &["--config", "--help", "upgrade"],
            &["--data-dir=", "upgrade"],
            &["--language=", "upgrade"],
            &["--language", "unknown", "upgrade"],
            &["--language=en", "--language=es", "upgrade"],
            &["--CONFIG", "C:\\tmp\\config.toml", "upgrade"],
            &["--DATA-DIR=C:\\tmp\\data", "upgrade"],
            &["--config", "C:\\tmp\\config.toml", "UPGRADE"],
        ] {
            let docker = run_powershell_wrapper(args);
            assert!(
                docker.starts_with("run "),
                "invalid or help options must not trigger an image pull; args={args:?}, docker={docker}"
            );
        }

        // `powershell.exe -File` consumes a bare `-` before the script sees it,
        // so exercise this valid config value through a PowerShell command.
        let script = repo_root()
            .join("bin/ai-memory.ps1")
            .display()
            .to_string()
            .replace('\'', "''");
        let output = Command::new(ai_memory_test_support::powershell_exe())
            .args([
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-Command",
            ])
            .arg(format!("& '{script}' --config '-' upgrade"))
            .env("AI_MEMORY_DOCKER", "Write-Output")
            .output()
            .unwrap();
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).starts_with("pull"),
            "a single dash is a valid config value: status={:?}, stdout={}, stderr={}",
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    // #1545: the helper container has no host harnesses, so the managed
    // launch/discovery commands must run through the native Windows client —
    // never the container engine — with the child's exit code preserved.
    #[cfg(windows)]
    #[test]
    fn windows_wrapper_routes_native_host_commands_through_the_native_client() {
        let cases: &[&[&str]] = &[
            &["run", "claude"],
            &["run", "--new", "docs", "codex"],
            &["show", "--json"],
            &["continue", "--yolo"],
            &["resume"],
            &["workstreams", "--limit", "5"],
            &[
                "rename-workstream",
                "--from",
                "typo-nmae",
                "--to",
                "refactor-db",
            ],
            // Global options precede the subcommand in real invocations too.
            &["--config", "C:\\tmp\\config.toml", "run", "codex"],
            &["--language", "pt-BR", "show", "--json"],
            &["--language=es-MX", "run", "codex"],
        ];
        for args in cases {
            let (code, native_log, docker_log) = run_powershell_wrapper_with_fake_native(args, &[]);
            assert_eq!(
                code,
                Some(7),
                "wrapper must exit with the native client's code for {args:?}"
            );
            assert!(
                native_log.contains(&format!("argv: {}", args.join(" "))),
                "native client must receive the full argv for {args:?}; got {native_log}"
            );
            assert!(
                docker_log.is_empty(),
                "native host command {args:?} must not reach the container engine; got {docker_log}"
            );
        }

        // The child inherits AI_MEMORY_SERVER_URL untouched: unset means the
        // client's own host-loopback default applies (never the container's
        // host.docker.internal alias), and an explicit value wins.
        let (_, native_log, _) = run_powershell_wrapper_with_fake_native(&["run", "claude"], &[]);
        assert!(
            native_log.contains("server-url: unset"),
            "the wrapper must not inject a server URL into native host commands; got {native_log}"
        );
        assert!(
            native_log.contains("autowire: false"),
            "the wrapper must keep container-rendered wiring authoritative unless the \
             operator set AI_MEMORY_RUN_AUTOWIRE; got {native_log}"
        );

        let (_, native_log, _) = run_powershell_wrapper_with_fake_native(
            &["run", "claude"],
            &[("AI_MEMORY_SERVER_URL", "http://192.168.1.50:49374")],
        );
        assert!(
            native_log.contains("server-url: http://192.168.1.50:49374"),
            "an explicit AI_MEMORY_SERVER_URL must reach the native client; got {native_log}"
        );

        let (_, native_log, _) = run_powershell_wrapper_with_fake_native(
            &["run", "claude"],
            &[("AI_MEMORY_RUN_AUTOWIRE", "true")],
        );
        assert!(
            native_log.contains("autowire: true"),
            "an explicit AI_MEMORY_RUN_AUTOWIRE must win; got {native_log}"
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_install_hooks_refreshes_the_volume_bearer_for_managed_launches() {
        let (code, native_log, docker_log) = run_powershell_wrapper_with_fake_native(
            &["install-hooks", "--agent", "claude-code"],
            &[],
        );
        assert_eq!(code, Some(7));
        assert!(
            native_log.contains("argv: install-hooks --agent claude-code"),
            "native install must receive the original argv; got {native_log}"
        );
        assert!(
            native_log.contains("bearer-file:"),
            "native install must receive the refreshed bearer path; got {native_log}"
        );
        assert!(
            docker_log.contains("auth-tokens/default"),
            "setup must read the configured bearer from the named volume; got {docker_log}"
        );
        assert!(
            docker_log.contains("rm -f fake-helper-container"),
            "the helper container must be removed after the copy; got {docker_log}"
        );
    }

    // Without the native client the wrapper must refuse clearly (pointing at
    // the documented installer) instead of silently falling back to the
    // helper container, where the command used to die with a misleading
    // "executable not found in the host PATH" (#1545).
    #[cfg(windows)]
    #[test]
    fn windows_wrapper_refuses_native_host_commands_without_the_native_client() {
        let tmp = tempfile::tempdir().unwrap();
        let docker_args = tmp.path().join("docker-args.txt");
        let docker = tmp.path().join("docker.cmd");
        std::fs::write(
            &docker,
            "@echo off\r\n>>\"%AI_MEMORY_TEST_DOCKER_ARGS%\" echo %*\r\nexit /b 0\r\n",
        )
        .unwrap();

        let mut command = Command::new(ai_memory_test_support::powershell_exe());
        command
            .args([
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
            ])
            .arg(repo_root().join("bin/ai-memory.ps1"))
            .args(["run", "claude"])
            .env("AI_MEMORY_DOCKER", &docker)
            .env("AI_MEMORY_TEST_DOCKER_ARGS", &docker_args)
            // A temp LOCALAPPDATA holds no installed client, standing in for
            // "the installer never ran" regardless of the host machine.
            .env("LOCALAPPDATA", tmp.path())
            .env_remove("AI_MEMORY_NATIVE_BIN")
            .env_remove("AI_MEMORY_SERVER_URL");
        let output = command.output().unwrap();
        assert!(
            !output.status.success(),
            "a missing native client must fail instead of entering the container"
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("install.ps1"),
            "the refusal must name the documented installer; got {stderr}"
        );
        assert!(
            stderr.contains("AI_MEMORY_NATIVE_BIN"),
            "the refusal must name the override; got {stderr}"
        );
        let docker_log = std::fs::read_to_string(&docker_args).unwrap_or_default();
        assert!(
            docker_log.is_empty(),
            "a missing native client must not fall back to the container; got {docker_log}"
        );
    }

    #[cfg(windows)]
    #[test]
    fn powershell_wrapper_forwards_subscription_oauth_tokens_without_putting_values_in_argv() {
        let tmp = tempfile::tempdir().unwrap();
        let docker_args = tmp.path().join("docker-args.txt");
        let docker = tmp.path().join("docker.cmd");
        std::fs::write(
            &docker,
            "@echo off\r\n>\"%AI_MEMORY_TEST_DOCKER_ARGS%\" echo %*\r\nexit /b 0\r\n",
        )
        .unwrap();

        let tokens = [
            ("ANTHROPIC_OAUTH_TOKEN", "oauth-canary-primary"),
            ("CLAUDE_CODE_OAUTH_TOKEN", "oauth-canary-fallback"),
        ];
        let mut command = Command::new(ai_memory_test_support::powershell_exe());
        command
            // -ExecutionPolicy Bypass: `-File` loads a script from disk, and execution policy
            // governs script *files*, so on a machine left at the Windows client default of
            // `Restricted` the unsigned bin/ai-memory.ps1 is refused (`UnauthorizedAccess`) and
            // the wrapper never runs — failing this test for a reason unrelated to what it
            // checks. The other in-repo invocation (render_shared.rs) uses `-Command`, which is
            // not policy-gated and therefore needs no override; the generated hook commands pass
            // Bypass defensively. GitHub's runner is permissive enough that this passes there
            // today, so the fix is for running the suite on a stock Windows install.
            .args([
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
            ])
            .arg(repo_root().join("bin/ai-memory.ps1"))
            .args(["llm-test", "--provider", "anthropic-oauth"])
            .env("AI_MEMORY_DOCKER", &docker)
            .env("AI_MEMORY_TEST_DOCKER_ARGS", &docker_args);
        for (name, value) in tokens {
            command.env(name, value);
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "PowerShell wrapper failed: stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );

        let args = std::fs::read_to_string(docker_args).unwrap();
        for (name, value) in tokens {
            assert!(
                args.contains(&format!("-e {name}")),
                "PowerShell wrapper must forward {name} by name; got {args}"
            );
            assert!(
                !args.contains(value),
                "PowerShell wrapper must not put the value of {name} in Docker argv"
            );
        }
    }

    #[test]
    fn powershell_wrapper_maps_home_relocation_paths_to_container_home() {
        #[cfg(windows)]
        let ps = ai_memory_test_support::powershell_exe();
        #[cfg(not(windows))]
        let ps = {
            let available = Command::new("pwsh")
                .args([
                    "-NoLogo",
                    "-NoProfile",
                    "-NonInteractive",
                    "-Command",
                    "exit 0",
                ])
                .output()
                .is_ok_and(|out| out.status.success());
            if !available {
                return;
            }
            "pwsh"
        };

        let tmp = tempfile::tempdir().unwrap();
        let docker_args = tmp.path().join("docker-args.txt");
        #[cfg(windows)]
        let docker = {
            let script = tmp.path().join("docker.cmd");
            std::fs::write(
                &script,
                "@echo off\r\n>\"%AI_MEMORY_TEST_DOCKER_ARGS%\" echo %*\r\nexit /b 0\r\n",
            )
            .unwrap();
            script
        };
        #[cfg(not(windows))]
        let docker = {
            use std::os::unix::fs::PermissionsExt as _;
            let script = tmp.path().join("docker");
            std::fs::write(
                &script,
                "#!/usr/bin/env bash\nprintf '%s\\n' \"$@\" >\"$AI_MEMORY_TEST_DOCKER_ARGS\"\n",
            )
            .unwrap();
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
            script
        };

        let mut home_probe = Command::new(ps);
        home_probe.args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "(Resolve-Path -LiteralPath $HOME).Path",
        ]);
        #[cfg(not(windows))]
        {
            let fake_home = tmp.path().join("home");
            std::fs::create_dir_all(&fake_home).unwrap();
            home_probe.env("HOME", &fake_home);
        }
        let home_out = home_probe.output().unwrap();
        assert!(home_out.status.success());
        let resolved_home = String::from_utf8_lossy(&home_out.stdout).trim().to_owned();
        let resolved_home_path = std::path::Path::new(&resolved_home);

        let prime_dir = resolved_home_path.join(".prime-work").display().to_string();
        let minimax_dir = resolved_home_path
            .join(".minimax-work")
            .display()
            .to_string();
        let atomcode_dir = resolved_home_path
            .join(".atomcode-work")
            .display()
            .to_string();
        let qwen_dir = resolved_home_path.join(".qwen-work").display().to_string();
        let qwen_runtime = resolved_home_path
            .join(".qwen-runtime")
            .display()
            .to_string();
        let cline_file = format!(
            "{}/nested/../cline/settings.json",
            resolved_home.replace('\\', "/")
        );

        let run_ps1 = |extra_env: &[(&str, &str)]| -> String {
            let mut command = Command::new(ps);
            #[cfg(windows)]
            command.args([
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
            ]);
            #[cfg(not(windows))]
            command.args(["-NoLogo", "-NoProfile", "-NonInteractive", "-File"]);
            command
                .arg(repo_root().join("bin/ai-memory.ps1"))
                .args(["install-mcp", "--client", "prime-agent"])
                .env("AI_MEMORY_DOCKER", &docker)
                .env("AI_MEMORY_TEST_DOCKER_ARGS", &docker_args)
                .env("AI_MEMORY_DATA_VOLUME", "test-ai-memory-data")
                .env_remove("AI_MEMORY_DATA_DIR")
                .env_remove("CLAUDE_CONFIG_DIR")
                .env_remove("CODEX_HOME")
                .env_remove("COPILOT_HOME")
                .env_remove("GEMINI_CLI_HOME")
                .env_remove("GROK_HOME")
                .env_remove("KIMI_CODE_HOME")
                .env_remove("KIRO_HOME")
                .env_remove("HERMES_HOME")
                .env_remove("HERMES_DATA_DIR_SUFFIX")
                .env_remove("PRIME_AGENT_CODING_AGENT_DIR")
                .env_remove("CLINE_MCP_SETTINGS_PATH")
                .env_remove("MINIMAX_DATA_DIR")
                .env_remove("ATOMCODE_HOME")
                .env_remove("QWEN_HOME")
                .env_remove("QWEN_RUNTIME_DIR")
                .env_remove("OMP_PROFILE")
                .env_remove("PI_PROFILE")
                .env_remove("PI_CODING_AGENT_DIR")
                .env_remove("PI_CONFIG_DIR");
            #[cfg(not(windows))]
            command.env("HOME", &resolved_home);
            for (name, value) in extra_env {
                command.env(name, value);
            }
            let output = command.output().unwrap();
            assert!(
                output.status.success(),
                "PowerShell wrapper failed: stdout={} stderr={}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            std::fs::read_to_string(&docker_args).unwrap()
        };

        let mapped_args = run_ps1(&[
            ("PRIME_AGENT_CODING_AGENT_DIR", &prime_dir),
            ("CLINE_MCP_SETTINGS_PATH", &cline_file),
            ("MINIMAX_DATA_DIR", &minimax_dir),
            ("ATOMCODE_HOME", &atomcode_dir),
            ("QWEN_HOME", &qwen_dir),
            ("QWEN_RUNTIME_DIR", &qwen_runtime),
            ("PI_CODING_AGENT_DIR", &resolved_home),
            ("CODEX_HOME", "/host-home/.codex-already"),
            ("OMP_PROFILE", "work"),
            ("PI_CONFIG_DIR", ".omp-alt"),
            ("HERMES_DATA_DIR_SUFFIX", "-dev"),
        ]);
        assert!(
            mapped_args.contains("PRIME_AGENT_CODING_AGENT_DIR=/host-home/.prime-work"),
            "expected $HOME subpath mapped to /host-home/.prime-work; got {mapped_args}"
        );
        assert!(
            mapped_args.contains("MINIMAX_DATA_DIR=/host-home/.minimax-work"),
            "expected $HOME subpath mapped to /host-home/.minimax-work; got {mapped_args}"
        );
        assert!(
            mapped_args.contains("ATOMCODE_HOME=/host-home/.atomcode-work"),
            "expected $HOME subpath mapped to /host-home/.atomcode-work; got {mapped_args}"
        );
        assert!(
            mapped_args.contains("QWEN_HOME=/host-home/.qwen-work"),
            "expected $HOME subpath mapped to /host-home/.qwen-work; got {mapped_args}"
        );
        assert!(
            mapped_args.contains("QWEN_RUNTIME_DIR=/host-home/.qwen-runtime"),
            "expected $HOME subpath mapped to /host-home/.qwen-runtime; got {mapped_args}"
        );
        assert!(
            mapped_args.contains("CLINE_MCP_SETTINGS_PATH=/host-home/cline/settings.json"),
            "expected forward-slash/../ $HOME subpath normalized to /host-home/cline/settings.json; got {mapped_args}"
        );
        assert!(
            mapped_args.contains("PI_CODING_AGENT_DIR=/host-home"),
            "expected exact $HOME mapped to /host-home; got {mapped_args}"
        );
        assert!(
            !mapped_args.contains("CODEX_HOME="),
            "already-mapped /host-home/... path must be forwarded by name; got {mapped_args}"
        );
        for name_only in [
            "CODEX_HOME",
            "OMP_PROFILE",
            "PI_CONFIG_DIR",
            "HERMES_DATA_DIR_SUFFIX",
        ] {
            assert!(
                mapped_args.contains(&format!("-e {name_only}"))
                    || mapped_args.contains(&format!("-e\n{name_only}")),
                "expected {name_only} forwarded by name; got {mapped_args}"
            );
            assert!(
                !mapped_args.contains(&format!("{name_only}=")),
                "{name_only} must not be rewritten; got {mapped_args}"
            );
        }

        let unset_args = run_ps1(&[]);
        for name in [
            "PRIME_AGENT_CODING_AGENT_DIR",
            "CLINE_MCP_SETTINGS_PATH",
            "MINIMAX_DATA_DIR",
            "ATOMCODE_HOME",
            "QWEN_HOME",
            "QWEN_RUNTIME_DIR",
            "OMP_PROFILE",
            "HERMES_DATA_DIR_SUFFIX",
        ] {
            assert!(
                !unset_args.contains(name),
                "unset {name} must not be forwarded; got {unset_args}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn podman_rootless_and_selinux_are_detected_without_the_docker_only_field() {
        // Podman answers nothing for `{{.SecurityOptions}}`, so both gates used to
        // read as "rootful, no SELinux" and every host-file write died with
        // Permission denied. Both adjustments are required: neither alone makes
        // the write land.
        for subcommand in [
            "install-mcp",
            "install-hooks",
            "setup-agent",
            "install-instructions",
            "install-skills",
            "uninstall",
            "backup",
            "restore",
            "backup-agents",
            "export-okf",
            "restore-agents",
        ] {
            let args = run_wrapper_with_fake_podman(&[subcommand], true, true, "Enforcing");
            assert!(
                args.contains("-u\n0:0"),
                "{subcommand} needs the rootless UID remap under podman too; got {args}"
            );
            assert!(
                args.contains("--security-opt\nlabel=disable"),
                "{subcommand} needs the scoped SELinux exception under podman too; got {args}"
            );
        }

        let args = run_wrapper_with_fake_podman(&["status"], true, true, "Enforcing");
        assert!(
            !args.contains("-u\n0:0") && !args.contains("label=disable"),
            "thin-client commands touch only the named volume and must stay \
         confined under podman as well; got {args}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn podman_gates_still_respect_engine_and_host_state() {
        // The fallback reports what podman reports; it must not hard-code "yes".
        let args = run_wrapper_with_fake_podman(&["install-mcp"], false, true, "Enforcing");
        assert!(
            !args.contains("-u\n0:0"),
            "rootful podman maps the host UID directly and must keep it; got {args}"
        );

        let args = run_wrapper_with_fake_podman(&["install-mcp"], true, false, "Enforcing");
        assert!(
            !args.contains("label=disable"),
            "an engine without SELinux support must not receive SELinux options; got {args}"
        );

        let args = run_wrapper_with_fake_podman(&["install-mcp"], true, true, "Permissive");
        assert!(
            !args.contains("label=disable"),
            "permissive hosts do not need a label exception; got {args}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn bootstrap_gets_host_file_treatment_because_it_reads_the_repo() {
        // bootstrap only reads host files, but an unmapped UID blocks reads just
        // as hard: it degrades silently to "no .git found at /work" and then dies
        // with Permission denied. Same gates as the writers, on both engines.
        let args = run_wrapper_with_fake_podman(&["bootstrap"], true, true, "Enforcing");
        assert!(
            args.contains("-u\n0:0") && args.contains("--security-opt\nlabel=disable"),
            "bootstrap reads the repo bind-mounted at /work and needs both \
         adjustments; got {args}"
        );

        let args = run_wrapper_with_fake_selinux(
            &["bootstrap"],
            "[name=seccomp,profile=default name=selinux name=cgroupns]",
            "Enforcing",
        );
        assert!(
            args.contains("--security-opt\nlabel=disable"),
            "the same read applies under Docker on an SELinux host; got {args}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn doctor_gets_host_file_treatment() {
        for (info, rootless, selinux) in [
            (FakeInfo::Docker("[name=rootless]"), true, false),
            (FakeInfo::Docker("[name=seccomp]"), false, false),
            (
                FakeInfo::Podman {
                    rootless: true,
                    selinux: true,
                },
                true,
                true,
            ),
            (
                FakeInfo::Podman {
                    rootless: false,
                    selinux: true,
                },
                false,
                true,
            ),
        ] {
            let args = run_wrapper_with_fake_docker_env(
                &["doctor"],
                info,
                Some("Linux"),
                None,
                Some("Enforcing"),
                &[],
            );
            assert_eq!(
                args.contains("-u\n0:0"),
                rootless,
                "doctor must map the host user correctly when reading the home marker; got {args}"
            );
            assert_eq!(
                args.contains("--security-opt\nlabel=disable"),
                selinux,
                "doctor must get the host-file SELinux exception only when required; got {args}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn explicit_config_gets_host_file_treatment() {
        let args = run_wrapper_with_fake_podman(
            &["--config", "/tmp/config.toml", "status"],
            true,
            true,
            "Enforcing",
        );
        assert!(
            args.contains("-u\n0:0") && args.contains("--security-opt\nlabel=disable"),
            "an explicit config is read through a host bind and needs both adjustments; got {args}"
        );

        let args = run_wrapper_with_fake_podman(
            &["--config=/tmp/config.toml", "status"],
            true,
            true,
            "Enforcing",
        );
        assert!(
            args.contains("-u\n0:0") && args.contains("--security-opt\nlabel=disable"),
            "the equals form of --config must receive the same treatment; got {args}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn custom_data_dir_makes_thin_commands_touch_host_files() {
        let args = run_wrapper_with_fake_docker_env(
            &["status"],
            FakeInfo::Podman {
                rootless: true,
                selinux: true,
            },
            Some("Linux"),
            None,
            Some("Enforcing"),
            &[("AI_MEMORY_DATA_DIR", "/tmp")],
        );
        assert!(
            args.contains("-u\n0:0") && args.contains("--security-opt\nlabel=disable"),
            "a thin command backed by a host data directory needs both adjustments; got {args}"
        );
        assert!(
            args.contains("/tmp:/data"),
            "the custom data directory must remain the /data bind; got {args}"
        );
    }
}
