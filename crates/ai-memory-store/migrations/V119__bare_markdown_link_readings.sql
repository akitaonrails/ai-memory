-- A bare Markdown link on a nested page (`[b](b.md)` on `notes/a.md`) names
-- the project-root page when it exists, else the page beside the linking
-- page, else the root path. The answer used to be fixed when the linking page
-- was written, so the live link graph depended on write order and differed
-- from a clean reindex (#2954). Each such link now keeps both readings and the
-- page path whose existence decides each one; these triggers re-resolve it
-- whenever a latest page appears at, disappears from or moves off either path,
-- on every write, delete, eviction, purge and move path alike.
--
-- A link that re-resolves onto a target the same page already links is
-- dropped, as a fresh extraction would dedupe it. The primary key cannot catch
-- that: `to_workspace` and `to_project` are NULL on a local link, and SQLite
-- keeps NULLs distinct.
--
-- Rows written before this migration have NULL readings and keep their stored
-- target until the linking page is written again or `ai-memory reindex` runs.
ALTER TABLE links ADD COLUMN bare_root TEXT;
ALTER TABLE links ADD COLUMN bare_root_page TEXT;
ALTER TABLE links ADD COLUMN bare_beside TEXT;
ALTER TABLE links ADD COLUMN bare_beside_page TEXT;

CREATE INDEX idx_links_bare_root_page ON links(bare_root_page)
    WHERE bare_root_page IS NOT NULL;
CREATE INDEX idx_links_bare_beside_page ON links(bare_beside_page)
    WHERE bare_beside_page IS NOT NULL;

CREATE TRIGGER links_bare_markdown_page_ai AFTER INSERT ON pages
WHEN NEW.is_latest = 1
BEGIN
    DELETE FROM links
    WHERE (links.bare_root_page = NEW.path OR links.bare_beside_page = NEW.path) AND links.from_page_id IN (SELECT id FROM pages WHERE workspace_id = NEW.workspace_id AND project_id = NEW.project_id) AND EXISTS (SELECT 1 FROM links other WHERE other.from_page_id = links.from_page_id AND other.rowid <> links.rowid AND other.to_path = (CASE WHEN EXISTS (SELECT 1 FROM pages p WHERE p.workspace_id = NEW.workspace_id AND p.project_id = NEW.project_id AND p.path = links.bare_root_page AND p.is_latest = 1) THEN links.bare_root WHEN EXISTS (SELECT 1 FROM pages p WHERE p.workspace_id = NEW.workspace_id AND p.project_id = NEW.project_id AND p.path = links.bare_beside_page AND p.is_latest = 1) THEN links.bare_beside ELSE links.bare_root END) AND other.to_workspace IS links.to_workspace AND other.to_project IS links.to_project AND other.link_type = links.link_type);
    UPDATE links SET
        to_path = CASE WHEN EXISTS (SELECT 1 FROM pages p WHERE p.workspace_id = NEW.workspace_id AND p.project_id = NEW.project_id AND p.path = links.bare_root_page AND p.is_latest = 1) THEN links.bare_root WHEN EXISTS (SELECT 1 FROM pages p WHERE p.workspace_id = NEW.workspace_id AND p.project_id = NEW.project_id AND p.path = links.bare_beside_page AND p.is_latest = 1) THEN links.bare_beside ELSE links.bare_root END,
        to_page_id = (SELECT t.id FROM pages t WHERE t.workspace_id = NEW.workspace_id AND t.project_id = NEW.project_id AND t.is_latest = 1 AND t.path = (CASE WHEN EXISTS (SELECT 1 FROM pages p WHERE p.workspace_id = NEW.workspace_id AND p.project_id = NEW.project_id AND p.path = links.bare_root_page AND p.is_latest = 1) THEN links.bare_root WHEN EXISTS (SELECT 1 FROM pages p WHERE p.workspace_id = NEW.workspace_id AND p.project_id = NEW.project_id AND p.path = links.bare_beside_page AND p.is_latest = 1) THEN links.bare_beside ELSE links.bare_root END))
    WHERE (links.bare_root_page = NEW.path OR links.bare_beside_page = NEW.path) AND links.from_page_id IN (SELECT id FROM pages WHERE workspace_id = NEW.workspace_id AND project_id = NEW.project_id);
END;

CREATE TRIGGER links_bare_markdown_page_ad AFTER DELETE ON pages
WHEN OLD.is_latest = 1
BEGIN
    DELETE FROM links
    WHERE (links.bare_root_page = OLD.path OR links.bare_beside_page = OLD.path) AND links.from_page_id IN (SELECT id FROM pages WHERE workspace_id = OLD.workspace_id AND project_id = OLD.project_id) AND EXISTS (SELECT 1 FROM links other WHERE other.from_page_id = links.from_page_id AND other.rowid <> links.rowid AND other.to_path = (CASE WHEN EXISTS (SELECT 1 FROM pages p WHERE p.workspace_id = OLD.workspace_id AND p.project_id = OLD.project_id AND p.path = links.bare_root_page AND p.is_latest = 1) THEN links.bare_root WHEN EXISTS (SELECT 1 FROM pages p WHERE p.workspace_id = OLD.workspace_id AND p.project_id = OLD.project_id AND p.path = links.bare_beside_page AND p.is_latest = 1) THEN links.bare_beside ELSE links.bare_root END) AND other.to_workspace IS links.to_workspace AND other.to_project IS links.to_project AND other.link_type = links.link_type);
    UPDATE links SET
        to_path = CASE WHEN EXISTS (SELECT 1 FROM pages p WHERE p.workspace_id = OLD.workspace_id AND p.project_id = OLD.project_id AND p.path = links.bare_root_page AND p.is_latest = 1) THEN links.bare_root WHEN EXISTS (SELECT 1 FROM pages p WHERE p.workspace_id = OLD.workspace_id AND p.project_id = OLD.project_id AND p.path = links.bare_beside_page AND p.is_latest = 1) THEN links.bare_beside ELSE links.bare_root END,
        to_page_id = (SELECT t.id FROM pages t WHERE t.workspace_id = OLD.workspace_id AND t.project_id = OLD.project_id AND t.is_latest = 1 AND t.path = (CASE WHEN EXISTS (SELECT 1 FROM pages p WHERE p.workspace_id = OLD.workspace_id AND p.project_id = OLD.project_id AND p.path = links.bare_root_page AND p.is_latest = 1) THEN links.bare_root WHEN EXISTS (SELECT 1 FROM pages p WHERE p.workspace_id = OLD.workspace_id AND p.project_id = OLD.project_id AND p.path = links.bare_beside_page AND p.is_latest = 1) THEN links.bare_beside ELSE links.bare_root END))
    WHERE (links.bare_root_page = OLD.path OR links.bare_beside_page = OLD.path) AND links.from_page_id IN (SELECT id FROM pages WHERE workspace_id = OLD.workspace_id AND project_id = OLD.project_id);
END;

CREATE TRIGGER links_bare_markdown_page_au
AFTER UPDATE OF is_latest, path, workspace_id, project_id ON pages
WHEN OLD.is_latest = 1 OR NEW.is_latest = 1
BEGIN
    DELETE FROM links
    WHERE (links.bare_root_page = OLD.path OR links.bare_beside_page = OLD.path) AND links.from_page_id IN (SELECT id FROM pages WHERE workspace_id = OLD.workspace_id AND project_id = OLD.project_id) AND EXISTS (SELECT 1 FROM links other WHERE other.from_page_id = links.from_page_id AND other.rowid <> links.rowid AND other.to_path = (CASE WHEN EXISTS (SELECT 1 FROM pages p WHERE p.workspace_id = OLD.workspace_id AND p.project_id = OLD.project_id AND p.path = links.bare_root_page AND p.is_latest = 1) THEN links.bare_root WHEN EXISTS (SELECT 1 FROM pages p WHERE p.workspace_id = OLD.workspace_id AND p.project_id = OLD.project_id AND p.path = links.bare_beside_page AND p.is_latest = 1) THEN links.bare_beside ELSE links.bare_root END) AND other.to_workspace IS links.to_workspace AND other.to_project IS links.to_project AND other.link_type = links.link_type);
    UPDATE links SET
        to_path = CASE WHEN EXISTS (SELECT 1 FROM pages p WHERE p.workspace_id = OLD.workspace_id AND p.project_id = OLD.project_id AND p.path = links.bare_root_page AND p.is_latest = 1) THEN links.bare_root WHEN EXISTS (SELECT 1 FROM pages p WHERE p.workspace_id = OLD.workspace_id AND p.project_id = OLD.project_id AND p.path = links.bare_beside_page AND p.is_latest = 1) THEN links.bare_beside ELSE links.bare_root END,
        to_page_id = (SELECT t.id FROM pages t WHERE t.workspace_id = OLD.workspace_id AND t.project_id = OLD.project_id AND t.is_latest = 1 AND t.path = (CASE WHEN EXISTS (SELECT 1 FROM pages p WHERE p.workspace_id = OLD.workspace_id AND p.project_id = OLD.project_id AND p.path = links.bare_root_page AND p.is_latest = 1) THEN links.bare_root WHEN EXISTS (SELECT 1 FROM pages p WHERE p.workspace_id = OLD.workspace_id AND p.project_id = OLD.project_id AND p.path = links.bare_beside_page AND p.is_latest = 1) THEN links.bare_beside ELSE links.bare_root END))
    WHERE (links.bare_root_page = OLD.path OR links.bare_beside_page = OLD.path) AND links.from_page_id IN (SELECT id FROM pages WHERE workspace_id = OLD.workspace_id AND project_id = OLD.project_id);
    DELETE FROM links
    WHERE (links.bare_root_page = NEW.path OR links.bare_beside_page = NEW.path) AND links.from_page_id IN (SELECT id FROM pages WHERE workspace_id = NEW.workspace_id AND project_id = NEW.project_id) AND EXISTS (SELECT 1 FROM links other WHERE other.from_page_id = links.from_page_id AND other.rowid <> links.rowid AND other.to_path = (CASE WHEN EXISTS (SELECT 1 FROM pages p WHERE p.workspace_id = NEW.workspace_id AND p.project_id = NEW.project_id AND p.path = links.bare_root_page AND p.is_latest = 1) THEN links.bare_root WHEN EXISTS (SELECT 1 FROM pages p WHERE p.workspace_id = NEW.workspace_id AND p.project_id = NEW.project_id AND p.path = links.bare_beside_page AND p.is_latest = 1) THEN links.bare_beside ELSE links.bare_root END) AND other.to_workspace IS links.to_workspace AND other.to_project IS links.to_project AND other.link_type = links.link_type);
    UPDATE links SET
        to_path = CASE WHEN EXISTS (SELECT 1 FROM pages p WHERE p.workspace_id = NEW.workspace_id AND p.project_id = NEW.project_id AND p.path = links.bare_root_page AND p.is_latest = 1) THEN links.bare_root WHEN EXISTS (SELECT 1 FROM pages p WHERE p.workspace_id = NEW.workspace_id AND p.project_id = NEW.project_id AND p.path = links.bare_beside_page AND p.is_latest = 1) THEN links.bare_beside ELSE links.bare_root END,
        to_page_id = (SELECT t.id FROM pages t WHERE t.workspace_id = NEW.workspace_id AND t.project_id = NEW.project_id AND t.is_latest = 1 AND t.path = (CASE WHEN EXISTS (SELECT 1 FROM pages p WHERE p.workspace_id = NEW.workspace_id AND p.project_id = NEW.project_id AND p.path = links.bare_root_page AND p.is_latest = 1) THEN links.bare_root WHEN EXISTS (SELECT 1 FROM pages p WHERE p.workspace_id = NEW.workspace_id AND p.project_id = NEW.project_id AND p.path = links.bare_beside_page AND p.is_latest = 1) THEN links.bare_beside ELSE links.bare_root END))
    WHERE (links.bare_root_page = NEW.path OR links.bare_beside_page = NEW.path) AND links.from_page_id IN (SELECT id FROM pages WHERE workspace_id = NEW.workspace_id AND project_id = NEW.project_id);
END;
