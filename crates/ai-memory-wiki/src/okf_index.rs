//! Bundle-root `index.md` projection, metadata preservation, and directory
//! link encoding for OKF v0.3 (`open-knowledge-format` `SPEC.md` §3.2, §8, §8.1).

use std::fmt::Write as _;
use std::path::Path;

use crate::error::{WikiError, WikiResult};

const YAML_12_HEADER: &str = "%YAML 1.2\n---\n";

fn index_frontmatter_emit_options() -> serde_saphyr::SerializerOptions {
    serde_saphyr::ser_options! {
        yaml_12: true,
        folded_wrap_chars: usize::MAX,
    }
}

/// Render the already-ordered top-level directories of an OKF bundle.
///
/// Directory names are filesystem text, not Markdown or pre-encoded URLs.
/// Encoding each segment before adding the separator keeps literal percent
/// signs and fragment delimiters in the name when a reader follows the link.
#[must_use]
pub fn okf_directory_listing(families: &[String]) -> String {
    let mut listing = String::new();
    for family in families {
        let mut destination = String::new();
        for byte in family.bytes() {
            match byte {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                    destination.push(char::from(byte));
                }
                _ => {
                    let _ = write!(destination, "%{byte:02X}");
                }
            }
        }
        let mut label = String::new();
        let paired_underscores = family.matches('_').count() > 1;
        for character in family.chars() {
            if matches!(
                character,
                '\\' | '[' | ']' | '(' | ')' | '`' | '*' | '&' | '<' | '>' | '~'
            ) || (character == '_' && paired_underscores)
            {
                label.push('\\');
            }
            label.push(character);
        }
        let _ = writeln!(listing, "- [{label}/]({destination}/)");
    }
    listing
}

/// Render a bundle-root `index.md` for OKF v0.3 (`SPEC.md` §8, §8.1).
///
/// Always stamps quoted `okf_version: "0.3"` and, per OKF v0.3 §8.1 ("A producer
/// that regenerates `index.md` MUST keep the existing frontmatter of the
/// bundle-root `index.md`"), preserves `title`, `description`, `license`, and
/// any `x-*` extension keys from `existing_frontmatter`.
///
/// # Errors
/// Returns [`WikiError::Yaml`] if an existing frontmatter value cannot be serialized.
pub fn render_okf_bundle_index(
    existing_frontmatter: Option<&serde_json::Value>,
    heading: &str,
    intro: Option<&str>,
    families: &[String],
) -> WikiResult<String> {
    let entries = ai_memory_core::okf::build_root_index_frontmatter_entries(existing_frontmatter);
    let mut out = String::from("---\n");
    for (key, value) in entries {
        if key == "okf_version" {
            let ver = value.as_str().unwrap_or(ai_memory_core::okf::OKF_VERSION);
            let _ = writeln!(out, "okf_version: {ver:?}");
            continue;
        }
        let mut single = serde_json::Map::with_capacity(1);
        single.insert(key, value);
        let yaml = serde_saphyr::to_string_with_options(
            &serde_json::Value::Object(single),
            index_frontmatter_emit_options(),
        )?;
        let yaml = yaml.strip_prefix(YAML_12_HEADER).unwrap_or(&yaml);
        out.push_str(yaml);
        if !yaml.ends_with('\n') {
            out.push('\n');
        }
    }
    out.push_str("---\n\n");
    out.push_str(heading);
    out.push_str("\n\n");
    if let Some(intro) = intro {
        out.push_str(intro);
        out.push_str("\n\n");
    }
    out.push_str(&okf_directory_listing(families));
    Ok(out)
}

/// Regenerate `<project_dir>/index.md` in place as an OKF v0.3 bundle index,
/// validating and preserving any existing bundle metadata (`title`, `description`,
/// `license`, and `x-*` extension keys per `SPEC.md` §8.1) while skipping
/// dot-directories (§3.2 rule 4) and the root `_pending` staging directory.
///
/// # Errors
/// Returns [`WikiError`] on I/O failure or if an existing `index.md` carries invalid
/// frontmatter (for example a concept `type` or unsupported `okf_version`).
pub fn regenerate_okf_bundle_index(
    git: &crate::git::GitAdapter,
    project_dir: &Path,
) -> WikiResult<String> {
    crate::confinement::inspect_tree(project_dir)?;
    let index_path = project_dir.join("index.md");
    let existing_fm = match std::fs::read_to_string(&index_path) {
        Ok(raw) => {
            let parsed = crate::markdown::parse(&raw)?;
            ai_memory_core::okf::validate_root_index_frontmatter(&parsed.frontmatter)
                .map_err(WikiError::Yaml)?;
            Some(parsed.frontmatter)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };

    let mut families: Vec<String> = Vec::new();
    for entry in std::fs::read_dir(project_dir)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == "_pending" || name.starts_with('.') {
            continue;
        }
        families.push(name);
    }
    families.sort();

    let rendered = render_okf_bundle_index(
        existing_fm.as_ref(),
        "# Bundle index — concept files by directory",
        None,
        &families,
    )?;
    git.write_atomic(&index_path, rendered.as_bytes())?;
    Ok(rendered)
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::TempDir;

    #[test]
    fn render_okf_bundle_index_preserves_metadata_and_upgrades_version_to_v0_3() {
        let existing = json!({
            "okf_version": "0.2",
            "title": "Acme: retail analytics",
            "description": "Use this bundle for sales and margin questions.",
            "license": "CC-BY-4.0",
            "x-acme-owner": "team:finance-fpa",
        });
        let families = vec!["decisions".to_string(), "notes".to_string()];
        let rendered = render_okf_bundle_index(
            Some(&existing),
            "# Bundle index — concept files by directory",
            None,
            &families,
        )
        .unwrap();

        assert!(
            rendered.starts_with("---\nokf_version: \"0.3\"\n"),
            "{rendered}"
        );
        let parsed = crate::markdown::parse(&rendered).unwrap();
        assert_eq!(parsed.frontmatter["okf_version"], "0.3");
        assert_eq!(parsed.frontmatter["title"], "Acme: retail analytics");
        assert_eq!(
            parsed.frontmatter["description"],
            "Use this bundle for sales and margin questions."
        );
        assert_eq!(parsed.frontmatter["license"], "CC-BY-4.0");
        assert_eq!(parsed.frontmatter["x-acme-owner"], "team:finance-fpa");
        assert!(parsed.body.contains("- [decisions/](decisions/)\n"));
        assert!(parsed.body.contains("- [notes/](notes/)\n"));
    }

    #[test]
    fn regenerate_okf_bundle_index_keeps_existing_metadata_and_skips_dot_and_pending_dirs() {
        let tmp = TempDir::new().unwrap();
        let git = crate::git::GitAdapter::open_or_init(tmp.path()).unwrap();
        let proj_dir = tmp.path().join("w/p");
        std::fs::create_dir_all(proj_dir.join("concepts")).unwrap();
        std::fs::create_dir_all(proj_dir.join("gotchas")).unwrap();
        std::fs::create_dir_all(proj_dir.join("_pending")).unwrap();
        std::fs::create_dir_all(proj_dir.join(".obsidian")).unwrap();
        std::fs::write(
            proj_dir.join("index.md"),
            concat!(
                "---\n",
                "okf_version: \"0.2\"\n",
                "title: Scratch knowledge\n",
                "description: Team engineering memory.\n",
                "license: MIT\n",
                "---\n\n",
                "# Old index\n",
            ),
        )
        .unwrap();

        let rendered = regenerate_okf_bundle_index(&git, &proj_dir).unwrap();
        let on_disk = std::fs::read_to_string(proj_dir.join("index.md")).unwrap();
        assert_eq!(rendered, on_disk);
        let parsed = crate::markdown::parse(&on_disk).unwrap();
        assert_eq!(parsed.frontmatter["okf_version"], "0.3");
        assert_eq!(parsed.frontmatter["title"], "Scratch knowledge");
        assert_eq!(
            parsed.frontmatter["description"],
            "Team engineering memory."
        );
        assert_eq!(parsed.frontmatter["license"], "MIT");
        assert!(parsed.body.contains("- [concepts/](concepts/)\n"));
        assert!(parsed.body.contains("- [gotchas/](gotchas/)\n"));
        assert!(!parsed.body.contains("_pending"));
        assert!(!parsed.body.contains(".obsidian"));
    }

    #[test]
    fn regenerate_okf_bundle_index_refuses_concept_or_unsupported_version() {
        let tmp = TempDir::new().unwrap();
        let git = crate::git::GitAdapter::open_or_init(tmp.path()).unwrap();
        let proj_dir = tmp.path().join("w/p");
        std::fs::create_dir_all(&proj_dir).unwrap();
        std::fs::write(
            proj_dir.join("index.md"),
            "---\ntype: Note\ntitle: Misplaced\n---\n\nBody.\n",
        )
        .unwrap();
        assert!(regenerate_okf_bundle_index(&git, &proj_dir).is_err());

        std::fs::write(
            proj_dir.join("index.md"),
            "---\nokf_version: \"0.1\"\n---\n",
        )
        .unwrap();
        assert!(regenerate_okf_bundle_index(&git, &proj_dir).is_err());
    }
}
