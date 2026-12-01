#!/usr/bin/env bash
# Fail if a documented MCP tool count drifts from the registered tools.
#
# The tool surface is a deliberate budget (AGENTS.md: every new tool has to
# justify its slot). The count appears in the architecture note's section
# heading and again in the prose that argues for the budget, and the two
# drifted apart once already (the heading said 27, the prose said 25). The
# registration is the source of truth: one `#[tool(` per registered tool.

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$REPO_ROOT"

SERVER="crates/ai-memory-mcp/src/server.rs"
DOC="docs/ARCHITECTURE.md"

count=$(grep -Ec '^[[:space:]]*#\[tool\(' "$SERVER" || true)
if [ "$count" -eq 0 ]; then
    echo "check-tool-count: no #[tool( registrations found in $SERVER" >&2
    exit 1
fi

status=0
check_claim() {
    local label="$1" pattern="$2" claimed
    claimed=$(grep -Eo "$pattern" "$DOC" | grep -Eo '[0-9]+' | head -n 1 || true)
    if [ -z "$claimed" ]; then
        echo "check-tool-count: $label: no count found in $DOC" >&2
        status=1
    elif [ "$claimed" != "$count" ]; then
        echo "check-tool-count: $label: documents $claimed tools, but $SERVER registers $count" >&2
        status=1
    fi
}

check_claim "section heading" 'MCP tool surface \([0-9]+ tools\)'
check_claim "budget prose" 'count is now [0-9]+'

if [ "$status" -ne 0 ]; then
    echo "Update every documented tool count to $count, or add the tool deliberately." >&2
fi
exit "$status"