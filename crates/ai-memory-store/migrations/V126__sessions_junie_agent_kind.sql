-- Expand sessions.agent_kind CHECK for JetBrains Junie CLI (`junie`) while
-- preserving V125's schema, indexes, and triggers: the `origin` (V108) and
-- `lineage` (V121) columns, the open-sessions-by-start index V102 adds and the
-- summary-backfill cursor index V118 adds, which a table rebuild would drop.
--
-- `Store::open` turns foreign keys off around the migration runner (a PRAGMA
-- inside refinery's transaction is ignored). With them on, `DROP TABLE
-- sessions` would delete every observation, ingest key, usage row, token call
-- and other row that references a session through ON DELETE CASCADE.

DROP TRIGGER IF EXISTS auto_improve_scheduler_claims_session_pairing_ai;
DROP TRIGGER IF EXISTS session_consolidation_jobs_session_pairing_ai;

CREATE TABLE sessions_new (
    id                       BLOB PRIMARY KEY NOT NULL,
    workspace_id             BLOB NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    project_id               BLOB NOT NULL REFERENCES projects(id)   ON DELETE CASCADE,
    agent_kind               TEXT NOT NULL CHECK (agent_kind IN ('claude-code','codex','open-code','cursor','gemini-cli','claude-desktop','openclaw','antigravity-cli','omp','pi','crush','grok','zero','devin','kimi-code','kiro-cli','command-code','hermes','pool','zcode','grizzybot','copilot-cli','droid','muse','codebuddy','workbuddy','ibm-bob','dsh','cline','qwen-code','qoder','mcode','junie','other')),
    cwd                      TEXT,
    started_at               INTEGER NOT NULL,
    ended_at                 INTEGER,
    summary_page_id          BLOB REFERENCES pages(id) ON DELETE SET NULL,
    ended_observation_count  INTEGER NOT NULL DEFAULT 0 CHECK (ended_observation_count >= 0),
    actor_user               TEXT,
    display_name             TEXT,
    display_name_updated_ns  INTEGER,
    origin                   TEXT,
    lineage                  TEXT
);

INSERT INTO sessions_new (
    id, workspace_id, project_id, agent_kind, cwd, started_at, ended_at,
    summary_page_id, ended_observation_count, actor_user,
    display_name, display_name_updated_ns, origin, lineage
)
SELECT
    id, workspace_id, project_id, agent_kind, cwd, started_at, ended_at,
    summary_page_id, ended_observation_count, actor_user,
    display_name, display_name_updated_ns, origin, lineage
FROM sessions;

DROP TABLE sessions;
ALTER TABLE sessions_new RENAME TO sessions;

CREATE INDEX idx_sessions_recent ON sessions(workspace_id, project_id, started_at DESC);
CREATE INDEX idx_sessions_project ON sessions(project_id);
CREATE INDEX idx_sessions_started_at ON sessions(started_at DESC);
CREATE INDEX idx_sessions_scope_ended
    ON sessions(workspace_id, project_id, ended_at ASC)
    WHERE ended_at IS NOT NULL;
CREATE INDEX idx_sessions_open_owner
    ON sessions(workspace_id, project_id, agent_kind, actor_user)
    WHERE ended_at IS NULL;
CREATE INDEX idx_sessions_open_started
    ON sessions(workspace_id, project_id, started_at DESC)
    WHERE ended_at IS NULL;
CREATE INDEX idx_sessions_summary_backfill_ended
    ON sessions (ended_at, id)
    WHERE summary_page_id IS NULL AND ended_at IS NOT NULL;

CREATE TRIGGER sessions_clear_display_name_on_scope_change
AFTER UPDATE OF workspace_id, project_id ON sessions
WHEN OLD.workspace_id != NEW.workspace_id OR OLD.project_id != NEW.project_id
BEGIN
    UPDATE sessions SET display_name = NULL, display_name_updated_ns = NULL WHERE id = NEW.id;
END;

CREATE TRIGGER sessions_ws_proj_pairing_ai
BEFORE INSERT ON sessions
FOR EACH ROW
WHEN NEW.workspace_id IS NOT (SELECT workspace_id FROM projects WHERE id = NEW.project_id)
BEGIN
    SELECT RAISE(ABORT, 'sessions.workspace_id does not match the project''s workspace');
END;

CREATE TRIGGER auto_improve_scheduler_claims_session_pairing_ai
BEFORE INSERT ON auto_improve_scheduler_claims
FOR EACH ROW
WHEN NEW.workspace_id IS NOT (SELECT workspace_id FROM sessions WHERE id = NEW.session_id)
  OR NEW.project_id IS NOT (SELECT project_id FROM sessions WHERE id = NEW.session_id)
BEGIN
    SELECT RAISE(ABORT, 'auto_improve_scheduler_claims scope does not match the session scope');
END;

CREATE TRIGGER session_consolidation_jobs_session_pairing_ai
BEFORE INSERT ON session_consolidation_jobs
FOR EACH ROW
WHEN NEW.workspace_id IS NOT (SELECT workspace_id FROM sessions WHERE id = NEW.session_id)
  OR NEW.project_id IS NOT (SELECT project_id FROM sessions WHERE id = NEW.session_id)
BEGIN
    SELECT RAISE(ABORT, 'session_consolidation_jobs scope does not match the session scope');
END;
