-- A purge and its preview first enumerate native sessions for one harness,
-- then read only the matching sessions' events in each workstream (#3364).
CREATE INDEX IF NOT EXISTS idx_workstream_events_session
    ON workstream_events (agent_kind, native_session_id, workstream_id);
