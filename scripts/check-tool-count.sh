#!/usr/bin/env bash
# Fail if a documented MCP tool count or name drifts from the registered tools.
#
# The tool surface is a deliberate budget (AGENTS.md: every new tool has to
# justify its slot). The count appears in the architecture note's section
# heading, tool table, and budget prose, as well as AGENTS.md, and drifted
# apart once already (the heading and table said 27, the prose said 25). The
# registration is the source of truth: one `#[tool(` per registered tool.
#
# A count alone cannot see a rename: swapping one tool for another, or renaming
# both sides, leaves every number at the same value while the table names tools
# that no longer exist. The names are compared too, read from the same
# registrations.
#
# The pt-BR mirror of the architecture note restates the same heading, budget
# prose and table, and the install guides restate the same number in prose, so
# all of them are gated here as well. The pt-BR patterns avoid the accented
# words (`superfície`, `é`) so the check does not depend on the locale.

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
while [ "$#" -gt 0 ]; do
    case "$1" in
        --root)
            if [ "$#" -lt 2 ]; then
                echo "usage: check-tool-count.sh [--root <dir>]" >&2
                exit 2
            fi
            REPO_ROOT="$2"
            shift 2
            ;;
        *)
            echo "usage: check-tool-count.sh [--root <dir>]" >&2
            exit 2
            ;;
    esac
done
cd "$REPO_ROOT"

SERVER="crates/ai-memory-mcp/src/server.rs"
DOC="docs/ARCHITECTURE.md"
DOC_PT="docs/pt-BR/ARCHITECTURE.md"
AGENTS="AGENTS.md"
INSTALL="docs/install.md"
INSTALL_PT="docs/pt-BR/install.md"
MCP_INSTALL="docs/mcp-install.md"

count=$(grep -Ec '^[[:space:]]*#\[tool\(' "$SERVER" || true)
if [ "$count" -eq 0 ]; then
    echo "check-tool-count: no #[tool( registrations found in $SERVER" >&2
    exit 1
fi

status=0
check_claim() {
    local file="$1" label="$2" pattern="$3" matches match_count claimed
    matches=$(grep -Eo "$pattern" "$file" || true)
    match_count=$(printf '%s\n' "$matches" | sed '/^$/d' | wc -l | tr -d '[:space:]')
    if [ "$match_count" -eq 0 ]; then
        echo "check-tool-count: $label: no count found in $file" >&2
        status=1
        return
    fi
    if [ "$match_count" -gt 1 ]; then
        echo "check-tool-count: $label: expected 1 match in $file, found $match_count" >&2
        status=1
        return
    fi
    claimed=$(printf '%s\n' "$matches" | grep -Eo '[0-9]+' | head -n 1 || true)
    if [ "$claimed" != "$count" ]; then
        echo "check-tool-count: $label ($file): documents $claimed tools, but $SERVER registers $count" >&2
        status=1
    fi
}

check_claim "$DOC" "section heading" 'MCP tool surface \([0-9]+ tools\)'
check_claim "$DOC" "budget prose" 'count is now [0-9]+'
check_claim "$DOC_PT" "pt-BR section heading" 'ferramentas MCP \([0-9]+ ferramentas\)'
check_claim "$DOC_PT" "pt-BR budget prose" 'agora [^ ]* [0-9]+'
check_claim "$AGENTS" "AGENTS.md prose" 'The tool count is currently [0-9]+'
check_claim "$INSTALL" "install.md prose" 'all [0-9]+ tools'
check_claim "$INSTALL_PT" "pt-BR install.md prose" 'todas as [0-9]+ ferramentas'
check_claim "$MCP_INSTALL" "mcp-install.md prose" 'all [0-9]+ tools'

check_table() {
    local file="$1" label="$2" rows
    rows=$(grep -Ec '^\| `memory_[a-z_]+` \|' "$file" || true)
    if [ "$rows" -eq 0 ]; then
        echo "check-tool-count: $label ($file): no '| \`memory_...\` |' rows found" >&2
        status=1
    elif [ "$rows" != "$count" ]; then
        echo "check-tool-count: $label ($file): lists $rows tools, but $SERVER registers $count" >&2
        status=1
    fi
}

check_table "$DOC" "tool table"
check_table "$DOC_PT" "pt-BR tool table"

# The names, not only the count: a rename leaves every number identical.
#
# The attribute can rename a tool away from its method name, and rmcp derives
# the name from the method otherwise, so the attribute wins when present. A
# description that merely mentions a method is not a declaration: only a real
# `fn <name>(` counts.
registered_names() {
    awk '
        /^[[:space:]]*#\[tool\(/ { in_tool = 1; renamed = "" }
        in_tool && match($0, /name[[:space:]]*=[[:space:]]*"[A-Za-z0-9_]+"/) {
            renamed = substr($0, RSTART, RLENGTH)
            sub(/^[^"]*"/, "", renamed)
            sub(/"$/, "", renamed)
        }
        in_tool && match($0, /(async[[:space:]]+)?fn[[:space:]]+[A-Za-z0-9_]+[[:space:]]*\(/) {
            method = substr($0, RSTART, RLENGTH)
            sub(/^.*fn[[:space:]]+/, "", method)
            sub(/[[:space:]]*\($/, "", method)
            print (renamed != "" ? renamed : method)
            in_tool = 0
        }
    ' "$SERVER" | sort
}

documented_names() {
    grep -E '^\| `memory_[a-z_]+` \|' "$1" |
        sed -E 's/^\| `([a-z_]+)` \|.*/\1/' | sort || true
}

check_names() {
    local file="$1" label="$2" registered documented
    registered=$(registered_names)
    documented=$(documented_names "$file")
    if [ "$registered" != "$documented" ]; then
        echo "check-tool-count: the $label in $file names different tools than $SERVER registers" >&2
        echo "--- registered in $SERVER ---" >&2
        printf '%s\n' "$registered" >&2
        echo "--- named by the $label in $file ---" >&2
        printf '%s\n' "$documented" >&2
        status=1
    fi
}

check_names "$DOC" "table"
check_names "$DOC_PT" "pt-BR table"

if [ "$status" -ne 0 ]; then
    echo "Update every documented tool count, table row and name to match $SERVER, or add the tool deliberately." >&2
fi
exit "$status"
