-- Let an unscoped summary backfill seek directly to its next batch.
CREATE INDEX IF NOT EXISTS idx_sessions_summary_backfill_ended
    ON sessions (ended_at, id)
    WHERE summary_page_id IS NULL AND ended_at IS NOT NULL;
