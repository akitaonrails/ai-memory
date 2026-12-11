-- Per-project extra recall scopes, forwarded from the nearest `.ai-memory.toml`
-- `[recall] extra_scopes` setting at session start (#2696). Stored as a
-- canonical comma-separated `workspace/project` list (at most 25 deduplicated
-- entries, matching `MAX_QUERY_SCOPES`); NULL (the default for every existing
-- row) means no extra scopes.

ALTER TABLE projects ADD COLUMN extra_scopes TEXT;
