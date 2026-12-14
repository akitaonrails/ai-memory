use super::*;
use std::sync::Arc;
use tokio::task;

#[tokio::test]
async fn entry_creation_and_listing() {
    // This test assumes a real GitHub token with repo scope is available via env var.
    let token = std::env::var("GH_TOKEN").expect("GH_TOKEN env var required");
    let repo = "testorg/testrepo".to_string(); // placeholder; adjust as needed
    let dir = std::path::PathBuf::from("./ai-memory/repo-memory");
    let store = RepoMemoryStore::new(token, repo, dir).await.unwrap();

    // Create a test entry
    let entry = RepoMemoryEntry::new(
        repo.clone(),
        "docs/README.md".into(),
        "## Test entry".into(),
        "test-agent".into(),
        None,
    );

    // Add the entry
    entry.add_entry(&store).await.unwrap();

    // List entries and verify
    let entries = store.list_entries().await.unwrap();
    assert!(!entries.is_empty());
    assert_eq!(entries[0].path, "docs/README.md");
    assert_eq!(entries[0].content, "## Test entry");
}