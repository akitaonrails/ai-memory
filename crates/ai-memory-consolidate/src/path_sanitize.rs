//! Shared model-path sanitization for LLM-produced wiki paths.
//!
//! Bootstrap (#847), per-session consolidation (#848), and auto-improve
//! review all accept a page path straight from LLM structured output.
//! Bootstrap and consolidation hand it to `Wiki::apply_batch`, which is
//! atomic: a single path that fails `PagePath::ensure_portable` at write
//! time aborts every page in that batch, not just its own. Auto-improve
//! stages the path and only hits `ensure_portable` on approve, so a bad
//! path becomes an unapplyable proposal. `PagePath::new` is deliberately
//! tolerant (see its doc comment) and does not catch this, so callers must
//! sanitize the raw model path themselves before constructing a `PagePath`.

use ai_memory_core::Sanitizer;
/// Filename characters Windows refuses, mirroring
/// `ai_memory_core::ids`'s reserved-char set, plus `\` — `PagePath::new`
/// already rejects a literal backslash anywhere in the raw path (it reads as
/// a separator), so a component containing one must be cleaned before
/// `PagePath::new` ever sees it, not after.
use ai_memory_core::ids::is_dos_device_name;
use sha2::{Digest, Sha256};

pub(crate) const PATH_ILLEGAL_CHARS: &[char] = &['<', '>', ':', '"', '|', '?', '*', '\\'];

/// Clean a model-produced page path so it survives `PagePath::new` and
/// `ensure_portable`.
///
/// The LLM sometimes echoes free text — a conventional-commit subject like
/// `build(sandbox): orchestrate` — straight into a page path. That passes
/// `PagePath::new` (deliberately tolerant; see its doc comment) but fails
/// `ensure_portable`, which `Wiki::apply_batch` enforces atomically: one bad
/// path there aborts every page in the batch, not just its own (#847, #848).
/// Auto-improve review stages the path and hits the same check on approve.
/// Replace every Windows-illegal character and ASCII control byte in each
/// `/`-separated component with `-`, keeping the `dir/subdir/name.md` shape
/// intact so the model's intended layout survives.
///
/// The model also omits the `.md` extension on multi-page paths (`decisions/
/// smart-model-luna` instead of `.../smart-model-luna.md`, #885). The rule
/// branch in `build_update` always appends `.md` itself, but the non-rule
/// branch — and bootstrap and auto-improve — route straight through this
/// helper, so a bare path would be stored extensionless and read back as a
/// non-portable wiki page. Append `.md` to the final component when it lacks
/// it (case-insensitive), which is idempotent: a path already ending in `.md`
/// is left untouched.
pub(crate) fn slugify_page_path(raw: &str) -> String {
    let mut segments: Vec<String> = raw
        .split('/')
        .map(|segment| {
            segment
                .chars()
                .map(|c| {
                    if PATH_ILLEGAL_CHARS.contains(&c) || (c as u32) < 0x20 {
                        '-'
                    } else {
                        c
                    }
                })
                .collect::<String>()
        })
        .map(make_component_portable)
        .collect();
    // Append the `.md` extension when the model omitted it on the filename
    // component (#885). The check is case-insensitive so `NAME.MD` is not
    // double-extended, keeping the whole operation idempotent. Skip an empty
    // final component: an empty or trailing-slash path has no filename to
    // extend, and fabricating `.md` there would turn a missing/invalid path
    // into a plausible-looking one that slips past the callers' own
    // empty-path rejection (auto-improve reported `unsupported_path_prefix`
    // instead of `invalid_path`). An empty path stays empty and is rejected
    // upstream as before.
    if let Some(last) = segments.last_mut()
        && !last.is_empty()
        && !last.to_ascii_lowercase().ends_with(".md")
    {
        last.push_str(".md");
    }
    segments.join("/")
}

/// Fix the two component shapes `ensure_portable` refuses that character
/// replacement alone cannot: a trailing dot or space (Windows strips it on
/// create) is trimmed, and a DOS device stem (`CON`, `aux`, `nul.md`) gets a
/// `-` appended to the stem so it no longer names a device. Components that
/// are nothing but dots or spaces are left for `PagePath::new` to reject.
fn make_component_portable(segment: String) -> String {
    let trimmed = segment.trim_end_matches(['.', ' ']);
    let segment = if trimmed.is_empty() {
        segment
    } else {
        trimmed.to_string()
    };
    let stem_len = segment.split('.').next().map_or(0, str::len);
    if is_dos_device_name(&segment[..stem_len]) {
        let mut renamed = segment;
        renamed.insert(stem_len, '-');
        return renamed;
    }
    segment
}

/// Rename every segment of a model-produced page path that carries a
/// credential ([`Sanitizer::path_carries_credential`]), so the page is still
/// written under a name that carries none.
///
/// `Wiki::apply_batch` refuses a new page at such a path, and one refused
/// entry aborts the whole batch on every retry: the #847/#848 class
/// [`slugify_page_path`] exists for. Run it on the raw slug, before
/// `PagePath::new` or `ensure_portable`, whose errors repeat the path.
///
/// A carrying segment becomes `redacted-` and 8 hex digits of a SHA-256 over
/// the renamed path before it and the page's scrubbed title and body. Nothing
/// of the secret goes in, so the name cannot confirm a guessed password
/// offline, and the same page from a retried model output lands on the same
/// name. Two pages share a name only when their directory, title and body
/// all match, which is one page written twice. A page already stored at the original path is not updated
/// through it, which is the point: the name stops spreading. Returns `None`
/// when the path still carries a credential across segments, so the caller
/// skips that one page.
pub(crate) fn redact_credential_segments(
    path: &str,
    title: &str,
    body: &str,
    sanitizer: &Sanitizer,
) -> Option<String> {
    if !sanitizer.path_carries_credential(path) {
        return Some(path.to_owned());
    }
    let page = Sha256::new()
        .chain_update(sanitizer.scrub(title).as_bytes())
        .chain_update(b"\0")
        .chain_update(sanitizer.scrub(body).as_bytes())
        .finalize();
    let segments: Vec<&str> = path.split('/').collect();
    let last = segments.len() - 1;
    let mut renamed: Vec<String> = Vec::with_capacity(segments.len());
    for (index, segment) in segments.iter().enumerate() {
        if !sanitizer.path_carries_credential(segment) {
            renamed.push((*segment).to_owned());
            continue;
        }
        let mut hasher = Sha256::new();
        hasher.update(b"ai-memory redacted page path\0");
        hasher.update(renamed.join("/").as_bytes());
        hasher.update(b"\0");
        hasher.update(page);
        let digest = hasher.finalize();
        let short: String = digest[..4].iter().map(|b| format!("{b:02x}")).collect();
        let extension = if index == last { ".md" } else { "" };
        renamed.push(format!("redacted-{short}{extension}"));
    }
    let renamed = renamed.join("/");
    (!sanitizer.path_carries_credential(&renamed)).then_some(renamed)
}

#[cfg(test)]
mod tests {
    use super::{redact_credential_segments, slugify_page_path};
    use ai_memory_core::Sanitizer;
    use ai_memory_core::ids::PagePath;

    #[test]
    fn redact_credential_segments_renames_only_the_carrying_segment() {
        let sanitizer = Sanitizer::builtin();
        let key = concat!("aim_", "FAKEfake0123456789FAKEfake0123456789FAKEf");
        let renamed =
            redact_credential_segments(&format!("decisions/{key}.md"), "Title", "body", &sanitizer)
                .unwrap();
        assert!(renamed.starts_with("decisions/redacted-"), "{renamed}");
        assert!(
            renamed.ends_with(".md") && !renamed.contains(key),
            "{renamed}"
        );
        assert!(
            PagePath::new(renamed.as_str())
                .unwrap()
                .ensure_portable()
                .is_ok()
        );

        let dir =
            redact_credential_segments(&format!("{key}/notes.md"), "Title", "body", &sanitizer)
                .unwrap();
        assert!(
            dir.starts_with("redacted-") && dir.ends_with("/notes.md"),
            "{dir}"
        );
        assert!(!dir.ends_with(".md/notes.md"), "{dir}");

        let clean = "decisions/claim_handoff_before_starting_work_in_parallel.md";
        assert_eq!(
            redact_credential_segments(clean, "Title", "body", &sanitizer).as_deref(),
            Some(clean)
        );
    }

    /// The renamed segment must not be derived from the secret: a reader of
    /// the wiki or its git history could otherwise confirm a guessed
    /// low-entropy password offline. It is the page's, so a retried output
    /// lands on the same name and a different page on another.
    #[test]
    fn redacted_segment_name_depends_on_the_page_not_the_secret() {
        let sanitizer = Sanitizer::builtin();
        let name = |path: &str, title: &str| {
            redact_credential_segments(path, title, "same body", &sanitizer).unwrap()
        };
        let first = name("notes/DB_PASSWORD=hunter22.md", "Database access");
        assert!(first.starts_with("notes/redacted-"), "{first}");
        assert_eq!(
            first,
            name("notes/DB_PASSWORD=correct-horse9.md", "Database access")
        );
        assert_eq!(
            first,
            name("notes/DB_PASSWORD=hunter22.md", "Database access")
        );
        assert_ne!(first, name("notes/DB_PASSWORD=hunter22.md", "Cache access"));
        assert_ne!(
            first,
            name("gotchas/DB_PASSWORD=hunter22.md", "Database access")
        );
        // A secret in the title does not reach the name either.
        assert_eq!(
            name(
                "notes/DB_PASSWORD=hunter22.md",
                "DB_PASSWORD=hunter22 rotation"
            ),
            name(
                "notes/DB_PASSWORD=hunter22.md",
                "DB_PASSWORD=other999 rotation"
            ),
        );
        // Two pages with one title in one directory keep distinct names when
        // their bodies differ, so neither is lost to the other.
        let body = |body: &str| {
            redact_credential_segments("notes/DB_PASSWORD=hunter22.md", "Same", body, &sanitizer)
                .unwrap()
        };
        assert_ne!(body("first page"), body("second page"));
        assert_eq!(body("first page"), body("first page"));
    }

    #[test]
    fn slugify_page_path_repairs_trailing_and_dos_device_components() {
        // Each of these is one of the component shapes repaired here. Other
        // portability checks (for example the 255-byte component limit) stay
        // fail-closed in `ensure_portable` instead of silently rewriting a
        // model path beyond recognition.
        for (raw, expected) in [
            ("notes/v2./roadmap.md", "notes/v2/roadmap.md"),
            ("notes/q3 plan /roadmap.md", "notes/q3 plan/roadmap.md"),
            ("decisions/why? /x", "decisions/why-/x.md"),
            ("concepts/aux.md", "concepts/aux-.md"),
            ("CON/notes.md", "CON-/notes.md"),
            ("decisions/nul", "decisions/nul-.md"),
        ] {
            let slug = slugify_page_path(raw);
            assert_eq!(slug, expected, "{raw:?}");
            PagePath::new(&slug)
                .and_then(|path| path.ensure_portable())
                .unwrap_or_else(|err| panic!("{raw:?} -> {slug:?} still not portable: {err}"));
        }
    }

    #[test]
    fn slugify_page_path_replaces_illegal_chars_and_keeps_slashes() {
        assert_eq!(
            slugify_page_path("concepts/build(sandbox): orchestrate the run.md"),
            "concepts/build(sandbox)- orchestrate the run.md"
        );
        assert_eq!(
            slugify_page_path("a/b<c>d:e\"f|g?h*i\\j.md"),
            "a/b-c-d-e-f-g-h-i-j.md"
        );
        assert_eq!(
            slugify_page_path("concepts/clean-path.md"),
            "concepts/clean-path.md",
            "an already-portable path must be left unchanged"
        );
    }

    #[test]
    fn slugify_page_path_appends_md_when_the_model_omits_it() {
        // #885: multi-page consolidation echoes a bare model path with no
        // extension; the helper must land it as a portable `.md` page.
        let slug = slugify_page_path("decisions/smart-model-luna");
        assert!(
            slug.ends_with("-luna.md"),
            "bare model path must gain a .md extension, got {slug:?}"
        );
        assert_eq!(slug, "decisions/smart-model-luna.md");
    }

    #[test]
    fn slugify_page_path_extension_append_is_idempotent() {
        // A path already ending in `.md` (any casing) keeps its single
        // extension — the helper never double-extends.
        assert_eq!(
            slugify_page_path("decisions/smart-model-luna.md"),
            "decisions/smart-model-luna.md"
        );
        assert_eq!(
            slugify_page_path("decisions/SHOUTING.MD"),
            "decisions/SHOUTING.MD",
            "an existing .MD extension is recognized case-insensitively"
        );
    }

    #[test]
    fn slugify_page_path_does_not_fabricate_a_filename_from_an_empty_path() {
        // #885 regression: appending `.md` to an empty final component would
        // turn a missing/invalid path into `.md` (or `dir/.md`), which slips
        // past a caller's own empty-path rejection. An empty path stays empty,
        // and a trailing slash keeps its empty final component, so the missing
        // filename is still rejected upstream (auto-improve `invalid_path`).
        assert_eq!(slugify_page_path(""), "");
        assert_eq!(slugify_page_path("decisions/"), "decisions/");
    }
}
