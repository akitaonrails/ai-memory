-- Index for fair per-(workspace_id, project_id) round-robin ordering in
-- session_consolidation::claim_next.
CREATE INDEX IF NOT EXISTS idx_session_consolidation_jobs_project_started
    ON session_consolidation_jobs (workspace_id, project_id, started_at DESC);
