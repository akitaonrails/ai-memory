//! Log capture shared by unit tests that assert on what a module logs (and,
//! as important, on what it never logs, such as an API key).

use std::sync::{Arc, Mutex};

/// Collects what a subscriber writes so a test can assert on log lines.
#[derive(Clone, Default)]
pub(crate) struct CapturedLog(Arc<Mutex<Vec<u8>>>);

impl CapturedLog {
    pub(crate) fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }
}

impl std::io::Write for CapturedLog {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for CapturedLog {
    type Writer = Self;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

fn info_subscriber(writer: CapturedLog) -> impl tracing::Subscriber + Send + Sync {
    tracing_subscriber::fmt()
        .with_writer(writer)
        .with_max_level(tracing::Level::INFO)
        .with_ansi(false)
        .finish()
}

/// Captures this thread's log lines. tracing-core caches each callsite's
/// interest process-wide, so a parallel test reaching the same `warn!`
/// with no subscriber can pin it to `never` and drop the line here. As in
/// `ai-memory-mcp`'s `install_capture`, a second live `Dispatch` stops that
/// and `rebuild_interest_cache()` heals a callsite already pinned. The
/// companion must outlive the capture, so the caller holds it.
pub(crate) fn capture_info_logs() -> (
    CapturedLog,
    tracing::subscriber::DefaultGuard,
    tracing::Dispatch,
) {
    let captured = CapturedLog::default();
    let companion = tracing::Dispatch::new(info_subscriber(CapturedLog::default()));
    let guard = tracing::subscriber::set_default(info_subscriber(captured.clone()));
    tracing::callsite::rebuild_interest_cache();
    (captured, guard, companion)
}
