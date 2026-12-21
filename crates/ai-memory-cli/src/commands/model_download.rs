//! What `setup` and `init` tell the user about the local embedding model the
//! server downloads when it starts without the files.

use std::path::{Path, PathBuf};

use ai_memory_core::i18n::Localizer;

use super::path_util::display_path;
use crate::config::Config;

/// The download the server will make on its next start, as the plan reports it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct ModelDownload {
    model: &'static str,
    /// The model's page on the host the files come from.
    url: &'static str,
    approx_mb: u32,
    /// Where the files are written.
    dir: PathBuf,
    /// The sentence a person reads, in the configured language.
    pub(crate) notice: String,
}

/// The download a server running `config` makes on its next start, or `None`
/// when it makes none: embeddings off, another provider, a configuration the
/// server refuses, or files already in place. Shares
/// [`ai_memory_llm::EmbedderConfig::pending_local_download`] with `serve`, so
/// the notice and the download cannot disagree.
pub(crate) fn pending(
    i18n: &Localizer,
    config: &Config,
    config_path: &Path,
) -> Option<ModelDownload> {
    let embedder = config.embedder_config().ok()??;
    let (models_dir, spec) = embedder.pending_local_download().ok()??;
    let dir = ai_memory_llm::model_dir_for(models_dir, spec);
    let url = spec.base_url.trim_end_matches("/resolve/main");
    let mut notice = i18n.format(
        "cli-setup-model-download",
        &[
            ("value0", spec.id.to_owned()),
            ("value1", spec.approx_download_mb.to_string()),
            ("value2", url.to_owned()),
            ("value3", display_path(&dir).to_string()),
            ("value4", display_path(config_path).to_string()),
        ],
    );
    if !config_path.exists() {
        notice.push(' ');
        notice.push_str(&i18n.text("cli-setup-model-download-no-config"));
    }
    Some(ModelDownload {
        model: spec.id,
        url,
        approx_mb: spec.approx_download_mb,
        dir,
        notice,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(data_dir: &Path, provider: Option<&str>, model: Option<&str>) -> Config {
        Config {
            data_dir: data_dir.to_path_buf(),
            embedding_provider: provider.map(Into::into),
            embedding_model: model.map(Into::into),
            ..Config::default()
        }
    }

    fn notice_for(config: &Config) -> Option<ModelDownload> {
        pending(
            &Localizer::default(),
            config,
            &config.data_dir.join("config.toml"),
        )
    }

    /// The default install and an explicit `local` name the model the server
    /// fetches, its size, its source, the data that is not sent and the switch.
    #[test]
    fn a_pending_download_is_described_from_the_model_the_server_uses() {
        let tmp = tempfile::tempdir().unwrap();
        for (provider, model, id, size) in [
            (None, None, "all-MiniLM-L6-v2", "87 MB"),
            // A hosted model left behind without a provider is ignored.
            (
                None,
                Some("text-embedding-3-small"),
                "all-MiniLM-L6-v2",
                "87 MB",
            ),
            (Some("local"), None, "all-MiniLM-L6-v2", "87 MB"),
            (
                Some("local"),
                Some("multilingual-e5-small"),
                "intfloat/multilingual-e5-small",
                "470 MB",
            ),
        ] {
            let found = notice_for(&config(tmp.path(), provider, model))
                .unwrap_or_else(|| panic!("{provider:?} {model:?}: no notice"));
            assert_eq!(found.model, id);
            for part in [
                id,
                size,
                "https://huggingface.co/",
                "none of your data",
                "embedding_provider = \"none\"",
                "config.toml",
                "ai-memory init",
            ] {
                assert!(found.notice.contains(part), "{part}: {}", found.notice);
            }
            assert!(!found.url.ends_with("/resolve/main"), "{}", found.url);
        }
    }

    #[test]
    fn no_download_means_no_notice() {
        let tmp = tempfile::tempdir().unwrap();
        for provider in ["none", "off", "disabled", "openai", "openai-compat", "typo"] {
            assert_eq!(
                notice_for(&config(tmp.path(), Some(provider), None)),
                None,
                "{provider}"
            );
        }
        assert_eq!(
            notice_for(&config(tmp.path(), Some("local"), Some("no-such-model"))),
            None,
            "the server refuses this config before any download"
        );
    }

    /// Files of one model do not silence the notice for another, and a partial
    /// download still counts as pending.
    #[test]
    fn a_cached_model_needs_no_notice() {
        let tmp = tempfile::tempdir().unwrap();
        let spec = ai_memory_llm::resolve_local_model("all-MiniLM-L6-v2").unwrap();
        let dir = ai_memory_llm::model_dir_for(&tmp.path().join("models"), spec);
        std::fs::create_dir_all(&dir).unwrap();
        let default = config(tmp.path(), None, None);
        for (name, _) in spec.files {
            assert!(notice_for(&default).is_some(), "before {name}");
            std::fs::write(dir.join(name), b"x").unwrap();
        }
        assert_eq!(notice_for(&default), None);
        assert!(
            notice_for(&config(
                tmp.path(),
                Some("local"),
                Some("multilingual-e5-small")
            ))
            .is_some()
        );
    }

    /// The macOS menu bar app installs and starts a server without `setup`, so
    /// it carries its own copy of the notice.
    #[test]
    fn the_macos_app_names_the_model_the_server_downloads() {
        let spec = ai_memory_llm::resolve_local_model(ai_memory_llm::LOCAL_MODEL).unwrap();
        let app = include_str!(
            "../../../../companions/ai-memory-macos/Sources/AIMemoryMenuCore/BundledRuntime.swift"
        );
        let mut parts = vec![
            format!("downloads {} ", spec.id),
            format!("(about {} MB) from huggingface.co", spec.approx_download_mb),
            format!("models/{}", spec.dir_name),
            "embedding_provider = \\\"none\\\"".to_owned(),
        ];
        parts.extend(spec.files.iter().map(|(name, _)| format!("\"{name}\"")));
        for part in parts {
            assert!(app.contains(&part), "{part}");
        }
    }

    /// `ai-memory init` is only suggested while there is no config to edit.
    #[test]
    fn an_existing_config_is_edited_in_place() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("config.toml"), "").unwrap();
        let found = notice_for(&config(tmp.path(), None, None)).unwrap();
        assert!(!found.notice.contains("ai-memory init"), "{}", found.notice);
    }
}
