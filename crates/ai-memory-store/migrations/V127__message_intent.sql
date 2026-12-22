-- Sender-declared intent for inbox messages (#2986).
--
-- NULL means the sender did not say, which is every message queued before
-- this migration: existing rows stay unclassified and are never backfilled.
-- The server stores and returns the value and makes no decision on it.
ALTER TABLE agent_messages ADD COLUMN intent TEXT
    CHECK (intent IS NULL OR intent IN ('action_requested','information'));
