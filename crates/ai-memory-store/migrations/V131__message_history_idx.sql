-- List a mailbox's whole history newest first without sorting it. No other
-- mailbox index holds every state in created_at order. The trailing state lets
-- a filtered view skip the other rows without reading each message.
CREATE INDEX IF NOT EXISTS idx_agent_messages_inbox_history
    ON agent_messages (to_workspace_id, to_project_id, created_at, id, state);

CREATE INDEX IF NOT EXISTS idx_agent_messages_outbox_history
    ON agent_messages (from_workspace_id, from_project_id, created_at, id, state);
