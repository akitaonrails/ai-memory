-- Address a message to one session of the recipient project (#2745).
--
-- NULL keeps today's delivery: shared project mail, or harness mail when
-- `to_agent` is set. A non-NULL value is the `sessions.id` encoding (16-byte
-- UUID) of the only session that may claim the message. There is deliberately
-- no foreign key: `ON DELETE SET NULL` would turn mail meant for one session
-- into mail any session could claim once that session was deleted, so a
-- message addressed to a removed session stays unclaimable until its sender
-- cancels it.
ALTER TABLE agent_messages ADD COLUMN to_session_id BLOB;
CREATE INDEX idx_messages_session_inbox
ON agent_messages(to_workspace_id, to_project_id, state, to_session_id, created_at);
