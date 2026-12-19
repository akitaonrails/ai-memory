// Standalone compatibility fixture, not an installed OMP extension.
const MAX_BYTES = 1024;
const MAX_HITS = 5;
const bytes = (s) => Buffer.byteLength(s, "utf8");
// Do not render controls, bidi overrides, or broken UTF-16 as citations.
const safeLabel = (s) => typeof s === "string" && s.trim() === s &&
  s.length > 0 && s.isWellFormed() && !/[\p{Cc}\p{Cf}\p{Zl}\p{Zp}]/u.test(s);

export function recallRequest(workspace, project, input) {
  if (![workspace, project].every(safeLabel) || typeof input !== "string") return null;
  const query = input.trim();
  if (!safeLabel(query) || bytes(query) > MAX_BYTES) return null;
  return {
    name: "memory_query",
    arguments: { workspace, project, query, global: false, answer: false, limit: MAX_HITS },
  };
}

// The caller must supply a response from its authorized, explicitly scoped
// memory_query call. This is presentation, not a scope or authorization check.
// Only complete page paths are displayed. Snippets, titles, raw observations,
// diagnostics, and global hits are deliberately never shown.
export function renderRecall(result) {
  if (!result || result.isError || !Array.isArray(result.content) ||
      result.content.length !== 1 || result.content[0]?.type !== "text") {
    return { status: "unavailable" };
  }
  const wire = result.content[0].text;
  if (typeof wire !== "string" || bytes(wire) > 64 * 1024) return { status: "unavailable" };

  let payload;
  try { payload = JSON.parse(wire); } catch { return { status: "unavailable" }; }
  if (!Array.isArray(payload?.hits)) return { status: "unavailable" };
  if (payload.hits.length === 0) return { status: "no-pages" };

  const paths = new Set();
  let usedBytes = 0;
  for (const hit of payload.hits.slice(0, MAX_HITS)) {
    const path = hit?.path;
    if (hit?.superseded === true || !safeLabel(path) || paths.has(path)) continue;
    const added = bytes(path) + (paths.size === 0 ? 0 : 1);
    if (usedBytes + added > MAX_BYTES) continue;
    paths.add(path);
    usedBytes += added;
  }
  return paths.size ? { status: "ok", text: [...paths].join("\n") }
    : { status: "no-displayable-pages" };
}
