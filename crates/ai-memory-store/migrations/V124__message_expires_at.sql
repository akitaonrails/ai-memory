-- Optional expiry for inbox messages (#2857).
--
-- NULL keeps today's behaviour: the message waits until it is popped or
-- cancelled. A non-NULL value is the expiry instant in microseconds since the
-- Unix epoch, like `pages.expires_at`. From that instant the message is hidden
-- from listings and notices, every claim path refuses it, and the forget
-- sweep deletes it while it is still pending. Existing rows keep NULL.
ALTER TABLE agent_messages ADD COLUMN expires_at INTEGER;
CREATE INDEX idx_messages_expiry
ON agent_messages(to_workspace_id, to_project_id, expires_at)
WHERE expires_at IS NOT NULL;
