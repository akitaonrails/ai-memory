-- `redact --rescrub` (#3279) reports old bytes in the database file while the
-- `redact_reclaim_pending` row says a compaction is owed. Every delete records
-- that from 3.9 on, but a store upgraded from an older release may already
-- hold the bytes of rows deleted before then, which nothing recorded. Owe one
-- compaction on any store that holds data, so the first run after the upgrade
-- cannot call those bytes gone. A fresh store holds none and owes nothing.
INSERT OR IGNORE INTO maintenance_scheduler_state (job, last_success_at)
SELECT 'redact_reclaim_pending', CAST(unixepoch('subsec') * 1000000 AS INTEGER)
WHERE EXISTS (SELECT 1 FROM sessions)
   OR EXISTS (SELECT 1 FROM pages)
   OR EXISTS (SELECT 1 FROM observations)
   OR EXISTS (SELECT 1 FROM agent_messages)
   OR EXISTS (SELECT 1 FROM workstream_events)
   OR EXISTS (SELECT 1 FROM audit_log);
