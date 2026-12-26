//! Repository layout rules that cargo does not enforce on its own.

use std::fs;
use std::path::{Path, PathBuf};

fn crates_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crate lives under crates/")
        .to_path_buf()
}

/// Every test binary is a link and, on macOS and Windows, a first-run malware
/// scan, so each crate gets at most one. Integration tests live in
/// `tests/suite/` and are compiled either into the lib's own harness (entry
/// `mod.rs`, included from `src/lib.rs`) or, only where they must drive the
/// built executable, into a single `suite` target (entry `main.rs`). Cargo
/// compiles a sibling file only if the entry declares it, so an undeclared
/// file's tests silently never run, and a top-level `tests/*.rs` quietly
/// becomes a binary of its own.
#[test]
fn integration_tests_cost_at_most_one_binary_per_crate() {
    let mut problems = Vec::new();
    let crate_dirs = fs::read_dir(crates_dir())
        .expect("read crates/")
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir());
    for crate_dir in crate_dirs {
        let tests_dir = crate_dir.join("tests");
        if !tests_dir.is_dir() {
            continue;
        }
        for entry in fs::read_dir(&tests_dir).expect("read tests dir").flatten() {
            let path = entry.path();
            if path.is_file() && path.extension().is_some_and(|ext| ext == "rs") {
                problems.push(format!(
                    "{} would build as its own test binary; move it into tests/suite/ and declare it there",
                    path.display()
                ));
            }
        }

        let suite_dir = tests_dir.join("suite");
        if !suite_dir.is_dir() {
            continue;
        }
        let main = suite_dir.join("main.rs");
        let module = suite_dir.join("mod.rs");
        let entry = match (main.is_file(), module.is_file()) {
            (true, false) => main,
            (false, true) => {
                let lib = fs::read_to_string(crate_dir.join("src/lib.rs")).unwrap_or_default();
                if !lib.contains("#[path = \"../tests/suite/mod.rs\"]") {
                    problems.push(format!(
                        "{} exists but src/lib.rs never includes it, so none of its tests run",
                        module.display()
                    ));
                }
                module
            }
            (true, true) => {
                problems.push(format!(
                    "{} has both main.rs and mod.rs; pick one entry",
                    suite_dir.display()
                ));
                continue;
            }
            (false, false) => {
                problems.push(format!(
                    "{} has no main.rs or mod.rs entry",
                    suite_dir.display()
                ));
                continue;
            }
        };
        let declared = fs::read_to_string(&entry).expect("read suite entry");
        for sibling in fs::read_dir(&suite_dir).expect("read suite dir").flatten() {
            let path = sibling.path();
            if path.extension().is_none_or(|ext| ext != "rs") {
                continue;
            }
            let stem = path.file_stem().unwrap_or_default().to_string_lossy();
            if stem == "main" || stem == "mod" {
                continue;
            }
            let is_declared = declared
                .lines()
                .any(|line| line == format!("mod {stem};") || line == format!("pub mod {stem};"));
            if !is_declared {
                problems.push(format!(
                    "{} is not declared in {} (add `mod {stem};`)",
                    path.display(),
                    entry.display()
                ));
            }
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// Every function a CodeQL model under `.github/codeql/extensions` names must
/// still exist where its path says. A renamed or moved function would leave
/// the model matching nothing, and the alerts it clears would silently return.
#[test]
fn codeql_model_targets_exist() {
    let repo_root = crates_dir()
        .parent()
        .expect("crates/ lives in the repository root")
        .to_path_buf();
    // Crate name in a model path -> that crate's source root.
    let crate_roots = [
        ("ai_memory_cli", crates_dir().join("ai-memory-cli/src")),
        (
            "ai_memory_importer",
            repo_root.join("companions/ai-memory-importer/src"),
        ),
        (
            "ai_memory_client",
            repo_root.join("companions/ai-memory-client/src"),
        ),
        ("ai_memory_wiki", crates_dir().join("ai-memory-wiki/src")),
    ];
    let models_dir = repo_root.join(".github/codeql/extensions/ai-memory-models/models");
    let mut targets = 0;
    let mut problems = Vec::new();
    for entry in fs::read_dir(&models_dir)
        .expect("read the CodeQL model dir")
        .flatten()
    {
        let text = fs::read_to_string(entry.path()).expect("read model file");
        for token in text.split('"') {
            let mut segments: Vec<&str> = token.split("::").collect();
            let Some((_, src)) = crate_roots
                .iter()
                .find(|(name, _)| segments.len() > 1 && segments[0] == *name)
            else {
                continue;
            };
            targets += 1;
            segments.remove(0);
            let function = segments.pop().expect("a path names a function");
            let module = segments.join("/");
            // A crate-root function lives in `lib.rs`; a module is either
            // `name.rs` or `name/mod.rs`.
            let candidates = if module.is_empty() {
                vec!["lib.rs".to_string()]
            } else {
                vec![format!("{module}.rs"), format!("{module}/mod.rs")]
            };
            let source = candidates
                .iter()
                .find_map(|file| fs::read_to_string(src.join(file)).ok())
                .unwrap_or_default();
            if !source.contains(&format!("fn {function}(")) {
                problems.push(format!(
                    "{token}: no `fn {function}(` in {}/{module}{{.rs,/mod.rs}}",
                    src.display()
                ));
            }
        }
    }
    assert!(targets > 0, "the model dir names no modeled function");
    assert!(
        problems.is_empty(),
        "stale CodeQL model targets:\n{}",
        problems.join("\n")
    );
}

/// CodeQL's Rust extractor does not currently materialize an `Ok(0)` field
/// barrier for source-defined `Result<PathBuf, _>` functions. A narrower model
/// silently matches no flow node and reopens every confinement false positive.
#[test]
fn codeql_path_barriers_model_the_realized_return_node() {
    let model = fs::read_to_string(
        crates_dir()
            .parent()
            .expect("crates/ lives in the repository root")
            .join(".github/codeql/extensions/ai-memory-models/models/path-barriers.model.yml"),
    )
    .expect("read path barrier model");

    assert!(model.contains("\"ReturnValue\", \"path-injection\""));
    assert!(
        !model.contains("ReturnValue.Field[core::result::Result::Ok(0)]"),
        "Rust Result field barriers are not realized for these source functions"
    );
}

/// The shipped backup example rsyncs the data dir into a pushed git mirror. The
/// data dir holds plaintext bearer tokens (`auth-tokens/`, `auth-token`,
/// `auth-header`, all mode 0600) and a pre-delivery hook spool; the generic
/// secret globs (`*.env`, `auth.json`, …) match none of them. Both the mirror
/// `.gitignore` and the snapshot script must exclude every one, or a user
/// following the guide leaks their root token to a remote (GHSA-w35v).
#[test]
fn backup_example_excludes_data_dir_secrets() {
    let example = crates_dir()
        .parent()
        .expect("crates/ lives in the repository root")
        .join("docs/examples/backup");
    let gitignore = fs::read_to_string(example.join(".gitignore")).expect("read mirror .gitignore");
    let script =
        fs::read_to_string(example.join("ai-memory-snapshot.sh")).expect("read snapshot script");

    // Entry under the data dir -> (gitignore line in the mirror, rsync exclude).
    let secrets = [
        (
            "auth-tokens/",
            "data/auth-tokens/",
            "--exclude=auth-tokens/",
        ),
        ("auth-token", "data/auth-token", "--exclude=auth-token"),
        ("auth-header", "data/auth-header", "--exclude=auth-header"),
        ("hook-spool/", "data/hook-spool/", "--exclude=hook-spool/"),
    ];
    let mut problems = Vec::new();
    for (entry, ignore_line, rsync_exclude) in secrets {
        if !gitignore.lines().any(|line| line.trim() == ignore_line) {
            problems.push(format!(
                "mirror .gitignore does not ignore `{ignore_line}` ({entry})"
            ));
        }
        if !script.contains(rsync_exclude) {
            problems.push(format!("snapshot script does not rsync-exclude `{entry}`"));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));

    // Control: durable memory must NOT be excluded, or the backup is useless.
    assert!(
        !gitignore.lines().any(|line| line.trim() == "data/wiki/"),
        "the mirror must keep the wiki — it is the source of truth"
    );
    assert!(
        !script.contains("--exclude=wiki/"),
        "the snapshot must sync the wiki — it is the source of truth"
    );
}

/// Reviews and tests cite `docs/security-boundaries.md` rows by id, so two
/// boundaries sharing an id make every such citation ambiguous. A later row
/// reused an existing id twice already (#2294, #2904).
#[test]
fn security_boundary_row_ids_are_unique() {
    let doc = fs::read_to_string(
        crates_dir()
            .parent()
            .expect("crates/ lives in the repository root")
            .join("docs/security-boundaries.md"),
    )
    .expect("read docs/security-boundaries.md");
    let mut seen = std::collections::BTreeMap::<&str, usize>::new();
    let mut duplicates = Vec::new();
    for (index, line) in doc.lines().enumerate() {
        let Some(id) = line
            .strip_prefix('|')
            .and_then(|rest| rest.split('|').next())
            .map(str::trim)
            .filter(|id| {
                id.starts_with(|c: char| c.is_ascii_digit())
                    && id.chars().all(|c| c.is_ascii_alphanumeric())
            })
        else {
            continue;
        };
        if let Some(first) = seen.insert(id, index + 1) {
            duplicates.push(format!("row {id} on lines {first} and {}", index + 1));
        }
    }
    assert!(
        seen.len() > 50,
        "parsed only {} row ids; the table format changed under this test",
        seen.len()
    );
    assert!(
        duplicates.is_empty(),
        "duplicate row ids: {}",
        duplicates.join(", ")
    );
}

/// Advanced CodeQL setup does not reliably auto-load repository-local model
/// packs. Keep the explicit Rust analysis path wired to the checked-in pack.
#[test]
fn codeql_workflow_loads_local_models() {
    let workflow = fs::read_to_string(
        crates_dir()
            .parent()
            .expect("crates/ lives in the repository root")
            .join(".github/workflows/codeql.yml"),
    )
    .expect("read CodeQL workflow");
    for required in [
        "skip-queries: ${{ matrix.language == 'rust' }}",
        "--additional-packs=.github/codeql/extensions",
        "--model-packs=akitaonrails/ai-memory-models",
        "--ram=\"$CODEQL_RAM\"",
        "--threads=\"$CODEQL_THREADS\"",
        "codeql/rust-queries:codeql-suites/rust-code-scanning.qls",
    ] {
        assert!(
            workflow.contains(required),
            "CodeQL workflow omitted {required}"
        );
    }
}

/// `.codex/config.toml` raises Codex's `project_doc_max_bytes` so Codex loads
/// the whole `AGENTS.md` (#2684). Codex truncates instructions past that budget
/// with only a warning, so every chain the walk below finds must fit.
#[test]
fn agents_md_chains_fit_the_codex_project_doc_budget() {
    let repo_root = crates_dir()
        .parent()
        .expect("crates/ lives in the repository root")
        .to_path_buf();
    let config =
        fs::read_to_string(repo_root.join(".codex/config.toml")).expect("read .codex/config.toml");
    let config: toml_edit::DocumentMut = config.parse().expect("parse .codex/config.toml");
    let budget = config
        .get("project_doc_max_bytes")
        .and_then(toml_edit::Item::as_integer)
        .and_then(|budget| u64::try_from(budget).ok())
        .expect(".codex/config.toml must set a non-negative integer project_doc_max_bytes");
    let fallbacks: Vec<String> = config
        .get("project_doc_fallback_filenames")
        .and_then(toml_edit::Item::as_array)
        .map(|names| {
            names
                .iter()
                .filter_map(|name| name.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();

    let over_budget = codex_chains_over_budget(&repo_root, budget, &fallbacks);
    assert!(
        over_budget.is_empty(),
        "Codex would truncate the instructions it loads in {}: over the {budget}-byte \
         project_doc_max_bytes in .codex/config.toml. Move maintainer-only sections into \
         docs/ and leave a one-line pointer, or raise project_doc_max_bytes.",
        over_budget.join(", ")
    );
}

/// `.codex/config.toml` only applies in a checkout Codex trusts; anywhere else
/// Codex keeps its default 32 KiB `project_doc_max_bytes`
/// (`DEFAULT_PROJECT_DOC_MAX_BYTES` in openai/codex `codex-rs/config/src/config_toml.rs`)
/// and loads only the head of a longer `AGENTS.md`, losing the rules at its end
/// (#3298).
#[test]
fn agents_md_fits_the_codex_default_budget() {
    const CODEX_DEFAULT_PROJECT_DOC_MAX_BYTES: u64 = 32 * 1024;
    let agents_md = crates_dir()
        .parent()
        .expect("crates/ lives in the repository root")
        .join("AGENTS.md");
    let size = fs::metadata(&agents_md).expect("stat AGENTS.md").len();
    assert!(
        size <= CODEX_DEFAULT_PROJECT_DOC_MAX_BYTES,
        "AGENTS.md is {size} bytes, over Codex's default \
         {CODEX_DEFAULT_PROJECT_DOC_MAX_BYTES}-byte project_doc_max_bytes. Move reference \
         detail into docs/ with a row in \"Read before you touch\"; keep every rule inline."
    );
}

#[test]
fn codex_chain_walk_follows_the_agents_md_rules() {
    let root = tempfile::tempdir().unwrap();
    let write = |path: &str, bytes: usize| {
        let path = root.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "x".repeat(bytes)).unwrap();
    };
    write("AGENTS.override.md", 10);
    write("AGENTS.md", 100);
    write("sub/AGENTS.md", 50);
    write("sub/deep/NOTES.md", 30);
    write("nested/.git", 0);
    write("nested/AGENTS.md", 100);

    assert_eq!(
        codex_chains_over_budget(root.path(), 70, &["NOTES.md".to_owned()]),
        ["sub/deep (90 bytes)"]
    );
}

/// Directories under `root` where the instructions Codex loads exceed `budget`.
/// Per <https://developers.openai.com/codex/guides/agents-md>, Codex takes one
/// file per directory from the project root down to the working directory
/// (`AGENTS.override.md`, else `AGENTS.md`, else the first fallback name),
/// skips empty files, and stops once their combined size reaches the budget. A
/// directory with its own `.git` is a project root of its own (a worktree or
/// submodule), so its chain starts over and the walk leaves it out.
fn codex_chains_over_budget(root: &Path, budget: u64, fallbacks: &[String]) -> Vec<String> {
    let names: Vec<&str> = ["AGENTS.override.md", "AGENTS.md"]
        .into_iter()
        .chain(fallbacks.iter().map(String::as_str))
        .collect();
    let mut over_budget = Vec::new();
    let mut pending = vec![(root.to_path_buf(), 0_u64)];
    while let Some((dir, inherited)) = pending.pop() {
        let loaded = names
            .iter()
            .map(|name| dir.join(name))
            .find(|path| path.is_file())
            .map_or(0, |path| {
                fs::metadata(&path).expect("stat instruction file").len()
            });
        let total = inherited + loaded;
        if total > budget {
            let relative = dir.strip_prefix(root).unwrap_or(&dir);
            let shown = if relative.as_os_str().is_empty() {
                Path::new(".")
            } else {
                relative
            };
            // Forward slashes on every OS, so the report and the fixture
            // assertion read the same on Windows.
            let shown = shown.to_string_lossy().replace('\\', "/");
            over_budget.push(format!("{shown} ({total} bytes)"));
            continue;
        }
        // A directory the test cannot list (an untracked, root-owned data dir
        // in a contributor's checkout) is one Codex cannot run from either.
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let skipped = matches!(
                entry.file_name().to_str(),
                Some(".git" | "target" | "node_modules")
            );
            let own_root = path.join(".git").exists();
            if !skipped && !own_root && entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                pending.push((path, total));
            }
        }
    }
    over_budget
}

fn parse_okf_family_match(
    source: &str,
    fn_marker: &str,
    match_marker: &str,
) -> (std::collections::BTreeMap<String, String>, String) {
    let fn_tail = source
        .split_once(fn_marker)
        .unwrap_or_else(|| panic!("missing `{fn_marker}`"))
        .1;
    let match_tail = fn_tail
        .split_once(match_marker)
        .unwrap_or_else(|| panic!("missing `{match_marker}` under `{fn_marker}`"))
        .1;
    let block = match_tail
        .split_once('}')
        .expect("unclosed family match block")
        .0;

    let mut arms = std::collections::BTreeMap::new();
    let mut default = None;
    for raw_line in block.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with("//") {
            continue;
        }
        let (lhs, rhs) = line
            .split_once("=>")
            .unwrap_or_else(|| panic!("unexpected match line `{line}` under `{fn_marker}`"));
        let okf_type = rhs
            .trim()
            .trim_end_matches(',')
            .trim()
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .unwrap_or_else(|| panic!("expected string literal RHS in `{line}`"))
            .to_string();
        for pat in lhs.split('|') {
            let pat = pat.trim();
            if pat == "_" {
                default = Some(okf_type.clone());
            } else {
                let family = pat
                    .strip_prefix('"')
                    .and_then(|s| s.strip_suffix('"'))
                    .unwrap_or_else(|| panic!("expected string literal family in `{line}`"));
                arms.insert(family.to_string(), okf_type.clone());
            }
        }
    }
    assert!(
        !arms.is_empty(),
        "parsed zero explicit path-family arms under `{fn_marker}`"
    );
    let default = default.unwrap_or_else(|| panic!("missing `_` default arm under `{fn_marker}`"));
    (arms, default)
}

/// `ai-memory-wikisync` refuses repository edits that would overwrite a custom
/// OKF `type` with the path family's default on `memory_write_page`. Because
/// `companions/ai-memory-wikisync` does not depend on `ai-memory-core`, verify
/// that every path family mapped in `okf::derive_type` and
/// `bidi::imported_okf_type` resolves to the exact same default OKF `type`.
#[test]
fn wikisync_imported_okf_types_match_core_derive_type() {
    let repo_root = crates_dir()
        .parent()
        .expect("crates/ lives in the repository root")
        .to_path_buf();
    let okf_src = fs::read_to_string(crates_dir().join("ai-memory-core/src/okf.rs"))
        .expect("read ai-memory-core/src/okf.rs");
    let bidi_src = fs::read_to_string(repo_root.join("companions/ai-memory-wikisync/src/bidi.rs"))
        .expect("read companions/ai-memory-wikisync/src/bidi.rs");

    let (core_arms, core_default) =
        parse_okf_family_match(&okf_src, "pub fn derive_type(", "match family {");
    let (bidi_arms, bidi_default) = parse_okf_family_match(
        &bidi_src,
        "fn imported_okf_type(",
        "match paths::family_of(path) {",
    );

    assert_eq!(
        bidi_default, core_default,
        "wildcard default OKF type drifted between wikisync and ai-memory-core"
    );
    assert_eq!(
        ai_memory_core::okf::derive_type("unmapped-family/page.md", &serde_json::json!({})),
        bidi_default,
        "runtime okf::derive_type wildcard drifted from wikisync"
    );

    let mut families: std::collections::BTreeSet<&str> = core_arms
        .keys()
        .chain(bidi_arms.keys())
        .map(String::as_str)
        .collect();
    families.extend(["notes", "misc"]);

    for family in families {
        let core_expected = core_arms
            .get(family)
            .map(String::as_str)
            .unwrap_or(core_default.as_str());
        let bidi_expected = bidi_arms
            .get(family)
            .map(String::as_str)
            .unwrap_or(bidi_default.as_str());
        let runtime_actual = ai_memory_core::okf::derive_type(
            &format!("{family}/example.md"),
            &serde_json::json!({}),
        );
        assert_eq!(
            bidi_expected, core_expected,
            "path family `{family}` drifted between okf::derive_type ({core_expected:?}) \
             and wikisync bidi::imported_okf_type ({bidi_expected:?})"
        );
        assert_eq!(
            runtime_actual, bidi_expected,
            "runtime okf::derive_type for `{family}/example.md` ({runtime_actual:?}) \
             drifted from wikisync ({bidi_expected:?})"
        );
    }
}
