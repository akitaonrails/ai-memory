-- Record when a message was cancelled (#2694).
--
-- `message purge` ages finished mail from the moment it finished: a claimed
-- message from `claimed_at`, a cancelled one from `cancelled_at`. Rows
-- cancelled before this column existed keep NULL, and the purge falls back to
-- their `created_at` for them.
ALTER TABLE agent_messages ADD COLUMN cancelled_at INTEGER;
