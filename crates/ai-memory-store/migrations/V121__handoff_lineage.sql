-- Conversation lineage for automatic handoffs (#2702).
--
-- A launcher that hosts several concurrent conversations in one folder sets
-- AI_MEMORY_LINEAGE per conversation. The session row keeps the first valid
-- key its hooks carried; an automatic handoff copies its source session's key
-- when it is written. Session-start delivery, same-directory expiry, the
-- cut-off-session notice and the recovery packet then match lineage with
-- `IS` (NULL equals NULL). Existing rows stay NULL, which is the lineage of
-- every session that never set the variable, so their behaviour is unchanged.
-- Manual handoffs ignore the column and stay project-wide.
ALTER TABLE sessions ADD COLUMN lineage TEXT;
ALTER TABLE handoffs ADD COLUMN lineage TEXT;
