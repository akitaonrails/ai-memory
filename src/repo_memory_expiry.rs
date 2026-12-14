use tokio::time::{interval, Duration};
use std::sync::Arc;
use crate::repo_memory::RepoMemoryStore;

/// Periodic job that removes or marks expired repo‑memory entries.
pub async fn start_expiration_job(store: Arc<RepoMemoryStore>) {
    let mut ticker = interval(Duration::from_secs(3600)); // hourly
    loop {
        ticker.tick().await;
        if let Err(e) = store.expire_old().await {
            eprintln!("Repo‑memory expiration job failed: {}", e);
        }
    }
}