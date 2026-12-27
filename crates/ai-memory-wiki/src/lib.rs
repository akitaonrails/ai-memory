//! Wiki filesystem layer.
//!
//! Owns the markdown-on-disk source of truth: atomic writes, frontmatter
//! parsing/emission, and write-through to the [`ai_memory_store`] writer
//! actor so the SQLite index never diverges from the file. The watcher +
//! git layer arrive in M1-D and M5.

pub mod admission;
mod atomic;
pub mod backup;
mod confinement;
mod error;
mod frontmatter_yaml;
mod git;
mod ledger;
mod markdown;
pub mod migrations;
mod okf_index;
mod segments;
mod watcher;
mod wiki;

pub use admission::{
    AdmissionChain, AdmissionContext, AdmissionOp, FailurePolicy, MAX_ADMISSION_WEBHOOKS,
    MAX_RESPONSE_BYTES, WebhookConfig, WebhookHeader,
};
pub use atomic::{rename_with_retry, write_atomic};
pub use confinement::validate_wiki_tree;
pub use error::{WikiError, WikiResult};
pub use git::{
    COMMIT_AUTHOR_EMAIL, COMMIT_AUTHOR_NAME, GitAdapter, HistoryScan, fresh_repository_config,
};
pub use ledger::is_rotated_event_ledger;
pub use markdown::{
    LINK_SCANNER_VERSION, Literal, Markdown, atx_h1_title, decode_markdown_destination_path,
    delink_wikilinks, derive_title, emit, extract_links, extract_relation_links, html_comment_step,
    literal_ranges, markdown_options, normalize_wikilink_path, parse, push_wikilink,
    resolve_markdown_link_path, retarget_title_wikilinks, rewrite_local_wikilinks,
    rewrite_wikilink_targets, split_wikilink_label,
};
pub use migrations::run_pending as run_wiki_migrations;
pub use okf_index::{okf_directory_listing, regenerate_okf_bundle_index, render_okf_bundle_index};
pub use segments::SessionSegments;
pub use watcher::{DEBOUNCE_WINDOW, RECONCILE_INTERVAL, WatcherHandle};
pub use wiki::{
    ConditionalBatchWrite, ConditionalWrite, EventLedgerFile, FileRescrub, MergeProjectFile,
    MoveSessionOutcome, PAGE_CHECKPOINT_WALK_LIMIT, PurgeSessionOutcome, SessionPageFile, Wiki,
    WritePageRequest,
};

// Integration tests compile into this crate's test harness instead of a
// separate binary: every test binary is another link and, on macOS and
// Windows, another first-run malware scan. They still exercise only the
// public API; `extern crate self` lets them keep addressing it by crate name.
#[cfg(test)]
extern crate self as ai_memory_wiki;
#[cfg(test)]
#[allow(clippy::disallowed_methods)]
#[path = "../tests/suite/mod.rs"]
mod integration;
