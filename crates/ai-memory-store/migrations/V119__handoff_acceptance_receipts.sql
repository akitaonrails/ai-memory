-- Forward-only evidence. Legacy accepted rows are deliberately not backfilled.
-- Receipt lifetime follows its receiver scope/session, not its source baton.
-- Moving a receiver must not let a later purge of the old baton scope delete
-- evidence now owned by the destination. Source ids are snapshots.
-- Receipt lifetime follows explicit receiver project/session deletion, but not
-- a lifecycle-only receiver returning its baton to open on an empty end.
CREATE TABLE handoff_acceptance_receipts (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    handoff_id BLOB NOT NULL,
    workspace_id BLOB NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    project_id BLOB NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    from_session_id BLOB REFERENCES sessions(id) ON DELETE SET NULL,
    accepted_by_session BLOB NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    accepted_by TEXT NOT NULL,
    accepted_at INTEGER NOT NULL,
    owner_user TEXT,
    accepted_by_user TEXT,
    UNIQUE (handoff_id, accepted_by_session, accepted_at)
);
CREATE INDEX idx_handoff_receipts_session
    ON handoff_acceptance_receipts(workspace_id, project_id, accepted_by_session, id);
