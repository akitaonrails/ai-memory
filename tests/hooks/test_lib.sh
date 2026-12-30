#!/bin/sh
# Smoke tests for hooks/_lib.sh. Run from the repo root:
#
#   sh tests/hooks/test_lib.sh
#
# Exits non-zero on any failure. POSIX shell; the loopback HTTP fixture uses
# Python's standard library.
set -eu

# shellcheck source=../../hooks/_lib.sh
. "$(dirname "$0")/../../hooks/_lib.sh"

PASS=0
FAIL=0
TMP=$(mktemp -d)
# Pin HOME inside the temp tree so walk-up never leaves the sandbox.
ORIG_HOME=${HOME:-}
HOME="$TMP"
export HOME
# The data dir comes from XDG_DATA_HOME before HOME, so an exported one would
# send this suite's spooled events, and its auth-header lookups, to the
# caller's real install.
CALLER_SPOOL="${AI_MEMORY_DATA_DIR:-${XDG_DATA_HOME:-$ORIG_HOME/.local/share}/ai-memory}/hook-spool"
unset AI_MEMORY_DATA_DIR XDG_DATA_HOME XDG_CONFIG_HOME XDG_STATE_HOME XDG_CACHE_HOME
unset AI_MEMORY_RUN_ID AI_MEMORY_MANAGED_WORKSTREAM_ID AI_MEMORY_MANAGED_WORKSTREAM_NAME
unset AI_MEMORY_AUTO_HANDOFF AI_MEMORY_LINEAGE AI_MEMORY_SESSION_ID AI_MEMORY_CAPTURE_OWNER AI_MEMORY_INTERNAL_PROVIDER
HTTP_PID=""
trap '[ -z "$HTTP_PID" ] || { kill "$HTTP_PID" 2>/dev/null || true; wait "$HTTP_PID" 2>/dev/null || true; }; rm -rf "$TMP"; HOME=$ORIG_HOME' EXIT

assert_eq() {
    desc="$1"; want="$2"; got="$3"
    if [ "$want" = "$got" ]; then
        PASS=$((PASS+1))
        printf '  ok  %s\n' "$desc"
    else
        FAIL=$((FAIL+1))
        printf '  FAIL %s\n    want=%s\n    got =%s\n' "$desc" "$want" "$got"
    fi
}

# Git Bash reports $PWD and mktemp's directory as MSYS paths (/h/..., /tmp/...).
# powershell.exe resolves neither, so a path handed to it has to be converted
# first. cygpath ships with Git for Windows and exists nowhere else, where the
# path is already native.
host_path() {
    if command -v cygpath >/dev/null 2>&1; then
        cygpath -w "$1"
    else
        printf '%s' "$1"
    fi
}

# --- only successful HTTP replies become context ----------------------
# Exercise real curl, including all three auth branches. Without the status
# guard, a redirect or error page is printed as the agent's handoff or brief.
# Windows runners ship `python` but not always a working `python3` (Git Bash
# may find only the Store alias), so take the first that runs Python 3.
HTTP_PYTHON=""
for HTTP_CANDIDATE in python3 python; do
    if "$HTTP_CANDIDATE" -c 'import sys; sys.exit(sys.version_info[0] != 3)' >/dev/null 2>&1; then
        HTTP_PYTHON=$HTTP_CANDIDATE
        break
    fi
done
[ -n "$HTTP_PYTHON" ] || { printf 'the HTTP fixture needs Python 3 (python3 or python)\n' >&2; exit 1; }
"$HTTP_PYTHON" - "$TMP/http-port" <<'PY' &
import sys
from http.server import BaseHTTPRequestHandler, HTTPServer
from urllib.parse import parse_qs, urlsplit


class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        url = urlsplit(self.path)
        status = int(url.path.split('/')[1])
        auth = parse_qs(url.query)['auth'][0]
        expected = {'none': None, 'env': 'Bearer env-fixture', 'file': 'Bearer file-fixture'}
        if (self.headers.get('Authorization') != expected[auth]
                or self.headers.get('X-AI-Memory-Client') != 'hook-sh'):
            status = 401
        bodies = {200: b'context line one\ncontext line two',
                  201: b'context with final newlines\n\n',
                  204: b'', 299: b'context ending in digits\n500'}
        body = bodies.get(status, b'HTTP error body must not become context')
        self.send_response(status)
        self.send_header('Content-Type', 'text/plain; charset=utf-8')
        self.send_header('Content-Length', str(len(body)))
        if 300 <= status < 400:
            self.send_header('Location', '/200/handoff?' + url.query)
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *args):
        pass


server = HTTPServer(('127.0.0.1', 0), Handler)
with open(sys.argv[1], 'w') as ready:
    ready.write(str(server.server_port))
server.serve_forever()
PY
HTTP_PID=$!
HTTP_WAIT=0
while [ ! -s "$TMP/http-port" ]; do
    kill -0 "$HTTP_PID" 2>/dev/null || { printf 'HTTP fixture exited\n' >&2; exit 1; }
    HTTP_WAIT=$((HTTP_WAIT + 1))
    [ "$HTTP_WAIT" -lt 100 ] || { printf 'HTTP fixture did not start\n' >&2; exit 1; }
    sleep 0.05
done
HTTP_SERVER="http://127.0.0.1:$(cat "$TMP/http-port")"
for HTTP_AUTH in none env file; do
    AI_MEMORY_DATA_DIR="$TMP/http-$HTTP_AUTH"
    export AI_MEMORY_DATA_DIR
    mkdir -p "$AI_MEMORY_DATA_DIR"
    unset AI_MEMORY_AUTH_TOKEN
    case "$HTTP_AUTH" in
        env) AI_MEMORY_AUTH_TOKEN=env-fixture; export AI_MEMORY_AUTH_TOKEN ;;
        file) printf 'Authorization: Bearer file-fixture\n' >"$AI_MEMORY_DATA_DIR/auth-header" ;;
    esac
    for HTTP_HELPER in ai_memory_get_handoff ai_memory_get_brief; do
        for HTTP_STATUS in 200 201 204 299 302 307 308 401 404 500; do
            case "$HTTP_STATUS" in
                200) HTTP_WANT='context line one
context line two|' ;;
                201) HTTP_WANT='context with final newlines

|' ;;
                299) HTTP_WANT='context ending in digits
500|' ;;
                *) HTTP_WANT='|' ;;
            esac
            # The sentinel preserves final newlines across command substitution.
            HTTP_GOT=$(set +e
                "$HTTP_HELPER" "$HTTP_SERVER/$HTTP_STATUS/context?auth=$HTTP_AUTH&cwd=%2Ffixture"
                printf '|')
            assert_eq "$HTTP_HELPER: $HTTP_STATUS context ($HTTP_AUTH auth)" "$HTTP_WANT" "$HTTP_GOT"
        done
    done
done
kill "$HTTP_PID"
wait "$HTTP_PID" 2>/dev/null || true
HTTP_PID=""
unset AI_MEMORY_AUTH_TOKEN AI_MEMORY_DATA_DIR
for HTTP_HELPER in ai_memory_get_handoff ai_memory_get_brief; do
    assert_eq "$HTTP_HELPER: connection failure stays empty with curl's exit code" '|7' \
        "$(set +e; "$HTTP_HELPER" "$HTTP_SERVER/200/context?auth=none&cwd=%2Ffixture" 2>/dev/null; printf '|%s' "$?")"
done

# --- parse_toml_key ---------------------------------------------------
cat >"$TMP/sample.toml" <<EOF
# Comment line
workspace = "movvia"
project = "pe-portais"
project_strategy = "repo-root"

# Trailing comment
EOF

assert_eq "parse workspace"           "movvia"     "$(ai_memory_parse_toml_key "$TMP/sample.toml" workspace)"
assert_eq "parse project"             "pe-portais" "$(ai_memory_parse_toml_key "$TMP/sample.toml" project)"
assert_eq "parse project_strategy"    "repo-root"  "$(ai_memory_parse_toml_key "$TMP/sample.toml" project_strategy)"
assert_eq "absent key returns empty"  ""           "$(ai_memory_parse_toml_key "$TMP/sample.toml" missing)"
assert_eq "absent file returns empty" ""           "$(ai_memory_parse_toml_key "$TMP/no-such-file.toml" workspace)"

printf '\357\273\277workspace = "bom-workspace"\ndefault_global = true\n' >"$TMP/bom.toml"
assert_eq "BOM does not hide first-line key" "bom-workspace" \
    "$(ai_memory_parse_toml_key "$TMP/bom.toml" workspace)"
assert_eq "BOM does not hide first-line flag" "true" \
    "$(ai_memory_parse_toml_flag "$TMP/bom.toml" default_global)"
printf '\357\273\277aliases = ["former-name"]\n' >"$TMP/bom-aliases.toml"
bom_aliases_declared=no
ai_memory_marker_declares_settings "$TMP/bom-aliases.toml" && bom_aliases_declared=yes
assert_eq "BOM does not hide first-line aliases boundary" "yes" "$bom_aliases_declared"
assert_eq "BOM does not hide first-line aliases value" '["former-name"]' \
    "$(ai_memory_aliases_json "$TMP/bom-aliases.toml")"

# --- find_marker ------------------------------------------------------
mkdir -p "$TMP/a/b/c/d"
printf 'workspace = "deep"\n' >"$TMP/a/.ai-memory.toml"
assert_eq "walks up to find marker" "$TMP/a/.ai-memory.toml" \
    "$(ai_memory_find_marker "$TMP/a/b/c/d")"
assert_eq "no marker returns empty" "" \
    "$(ai_memory_find_marker "$TMP/nonexistent/path")"

# A checkout outside HOME may inherit a marker inside its own git tree, but
# never one from an unrelated parent. A plain directory outside HOME checks
# only its exact cwd.
OUTSIDE_HOME="$TMP/account-home"
mkdir -p "$OUTSIDE_HOME" "$TMP/outside/repo/src" "$TMP/outside/plain"
printf 'workspace = "wrong"\n' >"$TMP/outside/.ai-memory.toml"
mkdir -p "$TMP/outside/repo/.git"
printf 'workspace = "right"\n' >"$TMP/outside/repo/.ai-memory.toml"
HOME="$OUTSIDE_HOME"
export HOME
assert_eq "outside HOME finds marker within checkout" \
    "$TMP/outside/repo/.ai-memory.toml" \
    "$(ai_memory_find_marker "$TMP/outside/repo/src")"
rm -f "$TMP/outside/repo/.ai-memory.toml"
assert_eq "outside HOME stops at checkout root" "" \
    "$(ai_memory_find_marker "$TMP/outside/repo/src")"
assert_eq "outside HOME plain dir rejects parent marker" "" \
    "$(ai_memory_find_marker "$TMP/outside/plain")"
HOME="$TMP"
export HOME

# A trailing slash on $HOME does not move the boundary.
mkdir -p "$TMP/slash-home/org/repo/.git" "$TMP/slash-home/plain/src"
printf 'workspace = "org"\n' >"$TMP/slash-home/org/.ai-memory.toml"
printf 'workspace = "above-home"\nserver = "team-b"\n' >"$TMP/.ai-memory.toml"
for slash_home in "$TMP/slash-home" "$TMP/slash-home/" "$TMP/slash-home//"; do
    HOME="$slash_home"
    export HOME
    assert_eq "HOME=$slash_home: marker above the checkout root" \
        "$TMP/slash-home/org/.ai-memory.toml" \
        "$(ai_memory_find_marker "$TMP/slash-home/org/repo")"
    assert_eq "HOME=$slash_home: settings marker above the checkout root" \
        "$TMP/slash-home/org/.ai-memory.toml" \
        "$(ai_memory_find_settings_marker "$TMP/slash-home/org/repo")"
    assert_eq "HOME=$slash_home: walk stops at HOME" "" \
        "$(ai_memory_find_marker "$TMP/slash-home/plain/src")"
    assert_eq "HOME=$slash_home: server walk stops at HOME" "no" \
        "$(ai_memory_server_routed "$TMP/slash-home/plain/src" && echo yes || echo no)"
done
rm -f "$TMP/.ai-memory.toml"
HOME="$TMP"
export HOME

# --- extract_cwd ------------------------------------------------------
PAYLOAD='{"session_id":"x","cwd":"/home/u/foo","tool":"Read"}'
assert_eq "extract cwd from payload"     "/home/u/foo" "$(ai_memory_extract_cwd "$PAYLOAD")"
assert_eq "extract cwd from empty json"  ""            "$(ai_memory_extract_cwd '{}')"
PAYLOAD_NESTED='{"session_id":"x","cwd":"/home/u/root","tool_input":{"cwd":"/tmp/nested"}}'
assert_eq "extract cwd keeps the outer cwd before tool input" "/home/u/root" "$(ai_memory_extract_cwd "$PAYLOAD_NESTED")"
PAYLOAD_NESTED_FIRST='{"tool_input":{"cwd":"/tmp/nested"},"cwd":"/home/u/root"}'
assert_eq "extract cwd keeps the outer cwd after tool input" "/home/u/root" \
    "$(ai_memory_extract_cwd "$PAYLOAD_NESTED_FIRST")"
assert_eq "extract cwd ignores a tool result when the event has no cwd" "" \
    "$(ai_memory_extract_cwd '{"tool_response":[{"cwd":"/tmp/nested"}]}')"
PAYLOAD_OLD_CURSOR='{"tool_input":{"workspace_roots":["/tmp/nested"]},"cwd":"","workspace_roots":["/home/u/root"]}'
assert_eq "extract cwd takes only outer roots when cwd is blank" "/home/u/root" \
    "$(ai_memory_extract_cwd "$PAYLOAD_OLD_CURSOR")"
assert_eq "extract cwd ignores nested roots when the event has no roots" "" \
    "$(ai_memory_extract_cwd '{"cursor_version":"1","cwd":"","tool_input":{"workspace_roots":["/tmp/nested"]}}')"
PAYLOAD_AGY='{"conversationId":"x","workspacePaths":["/home/u/agy","/tmp/other"]}'
assert_eq "extract cwd from antigravity workspacePaths" "/home/u/agy" "$(ai_memory_extract_cwd "$PAYLOAD_AGY")"
# Antigravity documents `cwd` as the agent's default command directory and
# `workspacePaths` as the mounted workspaces; a tool call on a file outside
# the repository moves `cwd` to that file's directory, so `workspacePaths[0]`
# wins and `cwd` is only the fallback (#2888).
PAYLOAD_AGY_OUTSIDE='{"conversationId":"x","cwd":"/home/u/.gemini/antigravity-cli/brain/x/.system_generated/steps/102","workspacePaths":["/home/u/agy"],"toolCall":{"name":"read_file","args":{"Path":"/home/u/.gemini/antigravity-cli/brain/x/.system_generated/steps/102/output.txt"}}}'
assert_eq "extract cwd prefers antigravity workspacePaths over tool cwd" "/home/u/agy" \
    "$(ai_memory_extract_cwd "$PAYLOAD_AGY_OUTSIDE")"
PAYLOAD_AGY_EMPTY_PATHS='{"conversationId":"x","cwd":"/home/u/agy","workspacePaths":[]}'
assert_eq "extract cwd falls back to cwd when antigravity workspacePaths is empty" "/home/u/agy" \
    "$(ai_memory_extract_cwd "$PAYLOAD_AGY_EMPTY_PATHS")"
PAYLOAD_AGY_BLANK_PATH='{"conversationId":"x","cwd":"/home/u/agy","workspacePaths":[""]}'
assert_eq "extract cwd falls back to cwd when antigravity workspacePaths[0] is blank" "/home/u/agy" \
    "$(ai_memory_extract_cwd "$PAYLOAD_AGY_BLANK_PATH")"
PAYLOAD_AGY_NO_WORKSPACE='{"conversationId":"x","cwd":""}'
assert_eq "extract cwd is empty for an antigravity conversation with no workspace" "" \
    "$(ai_memory_extract_cwd "$PAYLOAD_AGY_NO_WORKSPACE")"
# Only the payload's own key outranks `cwd`, as in the native hook: the same
# name inside a tool argument or result, or quoted in a string, must not move
# the event to another project. The control has both; the top-level one wins.
PAYLOAD_NESTED_PATHS='{"session_id":"x","cwd":"/home/u/proj-a","tool_input":{"workspacePaths":["/home/u/proj-b"]},"tool_response":[{"workspacePaths":["/home/u/proj-b"]}]}'
assert_eq "extract cwd ignores workspacePaths nested in a tool call" "/home/u/proj-a" \
    "$(ai_memory_extract_cwd "$PAYLOAD_NESTED_PATHS")"
PAYLOAD_NESTED_ROOTS='{"cursor_version":"1","cwd":"/home/u/proj-a","tool_input":{"workspace_roots":["/home/u/proj-b"]}}'
assert_eq "extract cwd ignores cursor workspace_roots nested in a tool call" "/home/u/proj-a" \
    "$(ai_memory_extract_cwd "$PAYLOAD_NESTED_ROOTS")"
PAYLOAD_QUOTED_PATHS='{"cwd":"/home/u/proj-a","prompt":"say \"workspacePaths\": [\"/home/u/proj-b\"] }"}'
assert_eq "extract cwd ignores workspacePaths quoted in a string" "/home/u/proj-a" \
    "$(ai_memory_extract_cwd "$PAYLOAD_QUOTED_PATHS")"
PAYLOAD_BOTH_PATHS='{"tool_input":{"workspacePaths":["/home/u/proj-b"]},"cwd":"/home/u/moved","note":"} \" {","workspacePaths" : [ "/home/u/proj-a"]}'
assert_eq "extract cwd finds the top-level workspacePaths after a nested one" "/home/u/proj-a" \
    "$(ai_memory_extract_cwd "$PAYLOAD_BOTH_PATHS")"
PAYLOAD_WINDOWS='{"session_id":"x","cwd":"C:\\dev\\myproject"}'
assert_eq "extract cwd unescapes Windows JSON path" 'C:\dev\myproject' \
    "$(ai_memory_extract_cwd "$PAYLOAD_WINDOWS")"
# Cursor sends the workspace directory only as `workspace_roots`: its
# sessionStart omits `cwd` and its tool events send `cwd: ""`. Both must
# resolve or every Cursor event is filed under the default scratch project.
PAYLOAD_CURSOR_START='{"session_id":"x","hook_event_name":"sessionStart","cursor_version":"2026.09.02","workspace_roots":["/home/u/cur"]}'
assert_eq "extract cwd from cursor workspace_roots" "/home/u/cur" \
    "$(ai_memory_extract_cwd "$PAYLOAD_CURSOR_START")"
PAYLOAD_CURSOR_TOOL='{"session_id":"x","cwd":"","hook_event_name":"postToolUse","workspace_roots":["/home/u/cur"]}'
assert_eq "extract cwd falls through cursor empty cwd" "/home/u/cur" \
    "$(ai_memory_extract_cwd "$PAYLOAD_CURSOR_TOOL")"
# Cursor tool events with a non-empty per-command `cwd` alongside
# `workspace_roots` must prefer `workspace_roots[0]`, falling back to `cwd`
# only when `workspace_roots` is missing or empty (#2546).
PAYLOAD_CURSOR_TOOL_CWD='{"session_id":"x","cwd":"/home/u/.config/foo","hook_event_name":"postToolUse","cursor_version":"2026.11.01","workspace_roots":["/checkouts/repo-a"]}'
assert_eq "extract cwd prefers cursor workspace_roots over tool cwd" "/checkouts/repo-a" \
    "$(ai_memory_extract_cwd "$PAYLOAD_CURSOR_TOOL_CWD")"
PAYLOAD_CURSOR_SHELL_CWD='{"session_id":"x","cwd":"/home/u/.config/foo","hook_event_name":"beforeShellExecution","cursor_version":"2026.11.01","workspace_roots":["/checkouts/repo-a"]}'
assert_eq "extract cwd prefers cursor workspace_roots over shell cwd" "/checkouts/repo-a" \
    "$(ai_memory_extract_cwd "$PAYLOAD_CURSOR_SHELL_CWD")"
PAYLOAD_CURSOR_EMPTY_ROOTS_CWD='{"session_id":"x","cwd":"/home/u/.config/foo","hook_event_name":"postToolUse","cursor_version":"2026.11.01","workspace_roots":[]}'
assert_eq "extract cwd falls back to cwd when cursor workspace_roots is empty" "/home/u/.config/foo" \
    "$(ai_memory_extract_cwd "$PAYLOAD_CURSOR_EMPTY_ROOTS_CWD")"
# Codex 0.166+ reports a tool call's `workdir` as `cwd` and runs the hook in
# the session's directory (openai/codex #57198, #57203). A workdir in no
# repository and under no marker routes by the hook's own directory; a
# workdir inside a checkout keeps its cwd. Mirrors codex_session_cwd_for_tool.
CODEX_SESSION="$TMP/codex/api"
mkdir -p "$CODEX_SESSION/.git" "$CODEX_SESSION/crates/core" "$TMP/codex/scratch1" \
    "$TMP/codex/web/.git" "$TMP/codex/notes"
printf 'project = "notes"\n' > "$TMP/codex/notes/.ai-memory.toml"
codex_cwd() { (cd "$CODEX_SESSION" && ai_memory_codex_tool_cwd "$1"); }
assert_eq "codex scratch workdir routes by the session directory" "$CODEX_SESSION" \
    "$(codex_cwd "$TMP/codex/scratch1")"
assert_eq "codex removed workdir routes by the session directory" "$CODEX_SESSION" \
    "$(codex_cwd "$TMP/codex/removed/build")"
assert_eq "codex workdir inside the session checkout keeps its cwd" "$CODEX_SESSION/crates/core" \
    "$(codex_cwd "$CODEX_SESSION/crates/core")"
assert_eq "codex workdir in another checkout keeps its cwd" "$TMP/codex/web" \
    "$(codex_cwd "$TMP/codex/web")"
assert_eq "codex workdir under a marker keeps its cwd" "$TMP/codex/notes" \
    "$(codex_cwd "$TMP/codex/notes")"
assert_eq "codex session directory reported as-is" "$CODEX_SESSION" \
    "$(codex_cwd "$CODEX_SESSION")"
assert_eq "codex empty cwd stays empty" "" "$(codex_cwd "")"
PAYLOAD_NON_CURSOR_BOTH='{"session_id":"x","cwd":"/home/u/.config/foo","workspace_roots":["/checkouts/repo-a"]}'
assert_eq "extract cwd keeps cwd for non-cursor payload" "/home/u/.config/foo" \
    "$(ai_memory_extract_cwd "$PAYLOAD_NON_CURSOR_BOTH")"
# A large tool result must not make extraction quadratic in the payload
# size: `${payload#*"key"}` pinned a CPU for minutes at a few hundred KB (#870).
BIG=$(awk 'BEGIN { for (i = 0; i < 262144; i++) printf "x" }')
PAYLOAD_CURSOR_BIG="{\"tool_output\":\"$BIG\",\"cwd\":\"\",\"workspace_roots\":[\"/home/u/big\"]}"
assert_eq "extract cwd from a 256 KB cursor tool payload" "/home/u/big" \
    "$(ai_memory_extract_cwd "$PAYLOAD_CURSOR_BIG")"
# Only the first occurrence of a key is read, so a non-string top-level value
# never lets a nested field of the same name take its place.
PAYLOAD_NULL_CWD='{"cwd":null,"tool_input":{"cwd":"/tmp/nested"},"workspace_roots":["/home/u/top"]}'
assert_eq "extract cwd ignores nested cwd after a null one" "/home/u/top" \
    "$(ai_memory_extract_cwd "$PAYLOAD_NULL_CWD")"
PAYLOAD_EMPTY_ROOTS='{"cwd":"","workspace_roots":[],"tool_input":{"workspace_roots":["/tmp/nested"]}}'
assert_eq "extract cwd ignores nested roots after an empty array" "" \
    "$(ai_memory_extract_cwd "$PAYLOAD_EMPTY_ROOTS")"

antigravity_initial() {
    if ai_memory_antigravity_is_initial_invocation "$1"; then
        printf 'yes'
    else
        printf 'no'
    fi
}
assert_eq "antigravity invocation zero is initial" "yes" \
    "$(antigravity_initial '{"invocationNum":0,"conversationId":"agy"}')"
assert_eq "antigravity later invocation is not initial" "no" \
    "$(antigravity_initial '{"invocationNum":3,"conversationId":"agy"}')"
assert_eq "antigravity missing invocation fails closed" "no" \
    "$(antigravity_initial '{"conversationId":"agy"}')"
assert_eq "antigravity quoted invocation fails closed" "no" \
    "$(antigravity_initial '{"invocationNum":"0","conversationId":"agy"}')"
assert_eq "antigravity fractional invocation fails closed" "no" \
    "$(antigravity_initial '{"invocationNum":0.5,"conversationId":"agy"}')"
assert_eq "extract antigravity conversation id" "agy" \
    "$(ai_memory_extract_session_id '{"conversationId":"agy"}')"
PAYLOAD_AGY_BIG="{\"prompt\":\"$BIG\",\"invocationNum\":0,\"conversationId\":\"agy\"}"
assert_eq "antigravity initial invocation after a 256 KB field" "yes" \
    "$(antigravity_initial "$PAYLOAD_AGY_BIG")"
assert_eq "extract session id after a 256 KB field" "agy" \
    "$(ai_memory_extract_session_id "$PAYLOAD_AGY_BIG")"

# A subagent marker only counts as a top-level key with a non-empty string
# value, so a tool result that quotes the key name is still a root payload.
subagent_payload() {
    if ai_memory_payload_is_subagent "$1"; then printf 'yes'; else printf 'no'; fi
}
assert_eq "top-level agent_id marks a subagent" "yes" \
    "$(subagent_payload '{"session_id":"s","agent_id":"planner"}')"
assert_eq "top-level parentSessionId marks a subagent" "yes" \
    "$(subagent_payload '{"parentSessionId":"p","session_id":"s"}')"
assert_eq "blank marker value is not a subagent" "no" \
    "$(subagent_payload '{"session_id":"s","agent_id":"  "}')"
assert_eq "marker key quoted in a tool result is not a subagent" "no" \
    "$(subagent_payload '{"session_id":"s","tool_response":"keys = [\"subagentType\", \"agent_id\"]"}')"
assert_eq "marker key and value quoted in a tool result is not a subagent" "no" \
    "$(subagent_payload '{"session_id":"s","tool_response":"{\"agent_id\": \"x\"}"}')"
assert_eq "marker nested in tool input is not a subagent" "no" \
    "$(subagent_payload '{"session_id":"s","tool_input":{"agent_id":"x"}}')"
assert_eq "marker nested after a non-string field is not a subagent" "no" \
    "$(subagent_payload '{"session_id":"s","tool_input":{"timeout":30,"agent_id":"x"}}')"
assert_eq "no marker at all is not a subagent" "no" \
    "$(subagent_payload '{"session_id":"s","tool_name":"read_file"}')"

FAKE_CURL_BIN="$TMP/fake-curl-bin"
FAKE_CURL_LOG="$TMP/fake-curl.log"
mkdir -p "$FAKE_CURL_BIN"
cat >"$FAKE_CURL_BIN/curl" <<'EOF'
#!/bin/sh
printf '%s\n' "$*" >>"$AI_MEMORY_CURL_LOG"
case "$*" in
    *'/handoff?'*) printf 'next-session-context' ;;
esac
case "$*" in *'\n%{http_code}'*) printf '\n200' ;; esac
EOF
chmod +x "$FAKE_CURL_BIN/curl"

rm -f "$FAKE_CURL_LOG"
AGY_LATER_OUTPUT=$(printf '%s' '{"invocationNum":2,"conversationId":"agy","workspacePaths":["/work"]}' \
    | PATH="$FAKE_CURL_BIN:$PATH" AI_MEMORY_CURL_LOG="$FAKE_CURL_LOG" \
        AI_MEMORY_HOOK_URL='http://memory.test' sh hooks/antigravity-cli/session-start.sh)
assert_eq "antigravity later invocation returns empty hook output" "{}" "$AGY_LATER_OUTPUT"
assert_eq "antigravity later invocation makes no HTTP request" "0" \
    "$([ -f "$FAKE_CURL_LOG" ] && wc -l <"$FAKE_CURL_LOG" | tr -d ' ' || printf '0')"

rm -f "$FAKE_CURL_LOG"
AGY_INITIAL_OUTPUT=$(printf '%s' '{"invocationNum":0,"conversationId":"agy","workspacePaths":["/work"]}' \
    | PATH="$FAKE_CURL_BIN:$PATH" AI_MEMORY_CURL_LOG="$FAKE_CURL_LOG" \
        AI_MEMORY_HOOK_URL='http://memory.test' sh hooks/antigravity-cli/session-start.sh)
assert_eq "antigravity initial invocation injects handoff" \
    '{"injectSteps":[{"systemMessage":{"systemMessage":"next-session-context"}}]}' "$AGY_INITIAL_OUTPUT"
assert_eq "antigravity initial invocation posts then fetches" "2" \
    "$(wc -l <"$FAKE_CURL_LOG" | tr -d ' ')"
assert_eq "antigravity handoff fetch carries conversation id" "yes" \
    "$(grep -q '/handoff?.*session_id=agy' "$FAKE_CURL_LOG" && printf 'yes' || printf 'no')"

# Native SessionStart: no invocationNum, so it is a start boundary.
rm -f "$FAKE_CURL_LOG"
AGY_SESSION_START_OUTPUT=$(printf '%s' '{"conversationId":"agy-native","workspacePaths":["/work"]}' \
    | PATH="$FAKE_CURL_BIN:$PATH" AI_MEMORY_CURL_LOG="$FAKE_CURL_LOG" \
        AI_MEMORY_DATA_DIR="$TMP/agy-native" AI_MEMORY_HOOK_URL='http://memory.test' \
        sh hooks/antigravity-cli/session-start.sh)
assert_eq "antigravity SessionStart injects a persistent handoff" \
    '{"injectSteps":[{"systemMessage":{"systemMessage":"next-session-context"}}]}' "$AGY_SESSION_START_OUTPUT"
assert_eq "antigravity SessionStart posts session-start" "yes" \
    "$(grep -q '/hook?event=session-start&agent=antigravity-cli' "$FAKE_CURL_LOG" && printf 'yes' || printf 'no')"

# PreInvocation: a later invocation, or one without its counter, does nothing.
for agy_payload in '{"invocationNum":2,"conversationId":"agy-pre","workspacePaths":["/work"]}' \
    '{"conversationId":"agy-pre","workspacePaths":["/work"]}'; do
    rm -f "$FAKE_CURL_LOG"
    AGY_PRE_OUTPUT=$(printf '%s' "$agy_payload" \
        | PATH="$FAKE_CURL_BIN:$PATH" AI_MEMORY_CURL_LOG="$FAKE_CURL_LOG" \
            AI_MEMORY_DATA_DIR="$TMP/agy-pre" AI_MEMORY_HOOK_URL='http://memory.test' \
            sh hooks/antigravity-cli/pre-invocation.sh)
    assert_eq "antigravity PreInvocation outside invocation zero is empty: $agy_payload" "{}" "$AGY_PRE_OUTPUT"
    assert_eq "antigravity PreInvocation outside invocation zero sends nothing: $agy_payload" "0" \
        "$([ -f "$FAKE_CURL_LOG" ] && wc -l <"$FAKE_CURL_LOG" | tr -d ' ' || printf '0')"
done
# Without a SessionStart, the first turn's PreInvocation starts the
# conversation; the conversation's second turn is a no-op.
rm -f "$FAKE_CURL_LOG"
AGY_PRE_FIRST=$(printf '%s' '{"invocationNum":0,"conversationId":"agy-pre","workspacePaths":["/work"]}' \
    | PATH="$FAKE_CURL_BIN:$PATH" AI_MEMORY_CURL_LOG="$FAKE_CURL_LOG" \
        AI_MEMORY_DATA_DIR="$TMP/agy-pre" AI_MEMORY_HOOK_URL='http://memory.test' \
        sh hooks/antigravity-cli/pre-invocation.sh)
assert_eq "antigravity first PreInvocation without SessionStart injects the handoff" \
    '{"injectSteps":[{"systemMessage":{"systemMessage":"next-session-context"}}]}' "$AGY_PRE_FIRST"
rm -f "$FAKE_CURL_LOG"
AGY_PRE_SECOND=$(printf '%s' '{"invocationNum":0,"conversationId":"agy-pre","workspacePaths":["/work"]}' \
    | PATH="$FAKE_CURL_BIN:$PATH" AI_MEMORY_CURL_LOG="$FAKE_CURL_LOG" \
        AI_MEMORY_DATA_DIR="$TMP/agy-pre" AI_MEMORY_HOOK_URL='http://memory.test' \
        sh hooks/antigravity-cli/pre-invocation.sh)
assert_eq "antigravity later turn PreInvocation is empty" "{}" "$AGY_PRE_SECOND"
assert_eq "antigravity later turn PreInvocation sends nothing" "0" \
    "$([ -f "$FAKE_CURL_LOG" ] && wc -l <"$FAKE_CURL_LOG" | tr -d ' ' || printf '0')"
# SessionStart then the first turn's PreInvocation: one start, one handoff.
rm -f "$FAKE_CURL_LOG"
for agy_step in 'session-start {"conversationId":"agy-once","workspacePaths":["/work"]}' \
    'pre-invocation {"invocationNum":0,"conversationId":"agy-once","workspacePaths":["/work"]}'; do
    printf '%s' "${agy_step#* }" \
        | PATH="$FAKE_CURL_BIN:$PATH" AI_MEMORY_CURL_LOG="$FAKE_CURL_LOG" \
            AI_MEMORY_DATA_DIR="$TMP/agy-once" AI_MEMORY_HOOK_URL='http://memory.test' \
            sh "hooks/antigravity-cli/${agy_step%% *}.sh" >/dev/null
done
assert_eq "antigravity SessionStart plus first PreInvocation claims one handoff" "1" \
    "$(grep -c '/handoff?' "$FAKE_CURL_LOG")"

PS_ANTIGRAVITY_STATIC=$(grep -q 'function Test-AiMemoryAntigravityStartBoundary' hooks/lib/ai-memory-hook.ps1 \
    && grep -q '\$AntigravityStartOutput -and -not' hooks/lib/ai-memory-hook.ps1 \
    && grep -q 'systemMessage = @{ systemMessage =' hooks/lib/ai-memory-hook.ps1 \
    && grep -q -- '-AntigravityPreInvocation' hooks/antigravity-cli/pre-invocation.ps1 \
    && printf 'ok' || printf 'missing')
assert_eq "powershell antigravity hook has invocation guard" "ok" "$PS_ANTIGRAVITY_STATIC"

PS_UTF8_STATIC=$(grep -Fq '$BodyBytes = [Text.Encoding]::UTF8.GetBytes($Payload)' hooks/lib/ai-memory-hook.ps1 \
    && grep -Fq 'application/json; charset=utf-8' hooks/lib/ai-memory-hook.ps1 \
    && grep -Fq -- '-Body $BodyBytes' hooks/lib/ai-memory-hook.ps1 \
    && printf 'ok' || printf 'missing')
assert_eq "powershell hook posts explicit UTF-8 JSON bytes" "ok" "$PS_UTF8_STATIC"
PS_HOME_STATIC=$(grep -Fq '$userHome = if ($env:HOME)' hooks/lib/ai-memory-hook.ps1 \
    && ! grep -Eq '\$home[[:space:]]*=' hooks/lib/ai-memory-hook.ps1 \
    && printf 'ok' || printf 'missing')
assert_eq "powershell marker helper avoids read-only HOME" "ok" "$PS_HOME_STATIC"

# #2180: the launcher's automation stamp must reach the server from both
# bundles, or a Windows automation session's prompts are harvested into the
# operator's cross-project profile. Static, like the other PowerShell pins.
PS_SESSION_ORIGIN_STATIC=$(grep -Fq 'session_origin=automation' hooks/_lib.sh \
    && grep -Fq '$env:AI_MEMORY_SESSION_ORIGIN.Trim() -ceq '\''automation'\''' hooks/lib/ai-memory-hook.ps1 \
    && grep -Fq 'session_origin=automation' hooks/lib/ai-memory-hook.ps1 \
    && printf 'ok' || printf 'missing')
assert_eq "both hook bundles forward an automation session origin" "ok" "$PS_SESSION_ORIGIN_STATIC"
# The guard's own behaviour is exercised by the Windows-only Rust test
# (`powershell_server_routed.rs`); this pins that the hook entry point calls
# it before it builds the query, on every platform the shell suite runs.
PS_ROUTED_STATIC=$(grep -q 'function Test-AiMemoryServerRouted' hooks/lib/ai-memory-hook.ps1 \
    && awk '/function Invoke-AiMemoryHook/ {f=1}
            f && /Test-AiMemoryServerRouted/ && !t {t=NR}
            f && /Get-AiMemoryMarkerQuery/ && !q {q=NR}
            END {exit !(t && q && t < q)}' hooks/lib/ai-memory-hook.ps1 \
    && printf 'ok' || printf 'missing')
assert_eq "powershell hook refuses a routed repository before building its query" "ok" "$PS_ROUTED_STATIC"

# --- json_string -------------------------------------------------------
JSON_INPUT='quoted "thing" \ path
next line'
assert_eq "json_string escapes text" '"quoted \"thing\" \\ path\nnext line"' \
    "$(printf '%s' "$JSON_INPUT" | ai_memory_json_string)"

# A raw control byte (JSON forbids U+0000..U+001F inside a string) must become
# a \u00XX escape, not reach stdout bare -- a replayed ANSI-coloured tool
# result otherwise made the whole SessionStart packet invalid JSON (#732).
CTRL_OUT="$(printf 'a\033[0mb' | ai_memory_json_string)"
case "$CTRL_OUT" in
    *'\u001b'*) CTRL_ESCAPED=yes ;;
    *) CTRL_ESCAPED=no ;;
esac
assert_eq "json_string escapes a control byte as a \u escape" "yes" "$CTRL_ESCAPED"

# --- marker_qs --------------------------------------------------------
QS=$(ai_memory_marker_qs "$TMP/a/b/c")
assert_eq "marker_qs single key" "&cwd=$(ai_memory_url_encode "$TMP/a/b/c")&workspace=deep&profile_contribute=1&profile_consume=1&extra_scopes=" "$QS"

printf 'workspace = "ws1"\nproject = "p1"\nproject_strategy = "repo-root"\n' >"$TMP/a/b/.ai-memory.toml"
QS2=$(ai_memory_marker_qs "$TMP/a/b/c")
assert_eq "closer marker wins" "&cwd=$(ai_memory_url_encode "$TMP/a/b/c")&workspace=ws1&project=p1&project_src=marker&project_strategy=repo-root&profile_contribute=1&profile_consume=1&extra_scopes=" "$QS2"

QS3=$(ai_memory_marker_qs "$TMP/nonexistent")
assert_eq "no marker -> cwd only" "&cwd=$(ai_memory_url_encode "$TMP/nonexistent")" "$QS3"

mkdir -p "$TMP/aliases"
git -C "$TMP/aliases" init -q
git -C "$TMP/aliases" remote add origin git@git.example.test:acme/api.git
printf 'project = "acme-api"\naliases = [" former-name ", "legacy_name", "former-name"]\n' >"$TMP/aliases/.ai-memory.toml"
ALIAS_JSON='["former-name","legacy_name"]'
ALIAS_QS=$(ai_memory_marker_qs "$TMP/aliases")
assert_eq "marker aliases keep canonical project and forward remote identity" "yes" \
    "$(case "$ALIAS_QS" in (*'&project=acme-api&project_src=marker'*"&identity=git.example.test%2Facme%2Fapi&identity_src=git_remote&identity_style=path&aliases=$(ai_memory_url_encode "$ALIAS_JSON")"*) printf yes ;; (*) printf no ;; esac)"

mkdir -p "$TMP/home-routes/src/api/lib" "$TMP/home-routes/src/api-sibling"
HOME="$TMP/home-routes"
export HOME
cat >"$HOME/.ai-memory.toml" <<EOF
workspace = "fallback"
project = "fallback"
[routes.path."~/src"]
route_workspace = "oss"
route_project = "broad"
[routes.path."~/src/api"]
route_workspace = "oss"
route_project = "acme-api"
route_aliases = ["old-api"]
EOF
HOME_ROUTE=$(ai_memory_marker_qs "$HOME/src/api/lib")
assert_eq "home route uses longest component path and marker provenance" "yes" \
    "$(case "$HOME_ROUTE" in (*'&workspace=oss&project=acme-api&project_src=marker'*) printf yes ;; (*) printf no ;; esac)"
assert_eq "non-git home path route omits aliases" "no" \
    "$(case "$HOME_ROUTE" in (*'&aliases='*) printf yes ;; (*) printf no ;; esac)"
PS_ROUTE_STATIC=$(grep -Fq 'if ($aliases) { $qs += "&aliases=' hooks/lib/ai-memory-hook.ps1 \
    && grep -Fq 'if (-not $stack.Count) { return $null }' hooks/lib/ai-memory-hook.ps1 \
    && printf ok || printf fail)
assert_eq "powershell route bundle omits cleared aliases and rejects roots (static)" "ok" "$PS_ROUTE_STATIC"
mkdir -p "$HOME/src/api/.git"
git -C "$HOME/src/api" init -q
git -C "$HOME/src/api" remote add origin git@github.com:acme/api.git
cat >>"$HOME/.ai-memory.toml" <<EOF
[routes.identity."github.com/acme/api"]
route_workspace = "identity"
route_project = "identity-api"
route_identity_style = "path"
route_aliases = ["main"]
[routes.identity."gitlab.com/acme/api"]
route_workspace = "wrong"
route_project = "wrong"
EOF
HOME_IDENTITY_ROUTE=$(ai_memory_marker_qs "$HOME/src/api/lib")
assert_eq "home exact hostful identity wins path and forwards aliases safely" "yes" \
    "$(case "$HOME_IDENTITY_ROUTE" in (*'&workspace=identity&project=identity-api&project_src=marker'*'&identity=github.com%2Facme%2Fapi&identity_src=git_remote&identity_style=path'*'&aliases=%5B%22main%22%5D'*) printf yes ;; (*) printf no ;; esac)"
# The route's fields are split with an unquoted expansion; `["main"]` is a
# bracket glob, so a one-letter file in the hook's own cwd must not replace it.
mkdir -p "$TMP/glob-cwd"
: >"$TMP/glob-cwd/m"
HOME_GLOB_ROUTE=$(cd "$TMP/glob-cwd" && ai_memory_marker_qs "$HOME/src/api/lib")
assert_eq "home route aliases are not glob-expanded in the hook's cwd" "yes" \
    "$(case "$HOME_GLOB_ROUTE" in (*'&aliases=%5B%22main%22%5D'*) printf yes ;; (*) printf no ;; esac)"
HOME_SIBLING=$(ai_memory_marker_qs "$HOME/src/api-sibling")
assert_eq "home route does not string-prefix match a sibling" "yes" \
    "$(case "$HOME_SIBLING" in (*'&project=broad&project_src=marker'*) printf yes ;; (*) printf no ;; esac)"
printf 'workspace = "local"\nproject = "local-project"\n' >"$HOME/src/api/.ai-memory.toml"
LOCAL_ROUTE=$(ai_memory_marker_qs "$HOME/src/api/lib")
assert_eq "local settings marker wins over home route" "yes" \
    "$(case "$LOCAL_ROUTE" in (*'&workspace=local&project=local-project&project_src=marker'*) printf yes ;; (*) printf no ;; esac)"
rm -f "$HOME/src/api/.ai-memory.toml"
cat >"$HOME/.ai-memory.toml" <<EOF
workspace = "wrong"
project = "wrong"
project_strategy = "repo-root"
drop_subagent_captures = "true"
[recall]
default_global = true
[briefing]
inject_on_session_start = true
max_chars = 3210
[profile]
contribute = true
consume = false
[routes.path."~/src/api"]
route_workspace = "right"
route_project = "api"
EOF
HOME_FLAG_ROUTE=$(ai_memory_marker_qs "$HOME/src/api")
assert_eq "home route replaces scope and keeps root privacy settings" "yes" \
    "$(case "$HOME_FLAG_ROUTE" in (*'&workspace=right&project=api&project_src=marker'*'&drop_subagent=true&default_global=true&profile_contribute=1&profile_consume=0'*) printf yes ;; (*) printf no ;; esac)"
printf 'workspace = "wrong"\nproject = "wrong"\n[routes.path."relative"]\nroute_workspace = "oss"\nroute_project = "api"\n' >"$HOME/.ai-memory.toml"
assert_eq "malformed home routes fail closed instead of root fallback" "&ai_memory_invalid_home_routes=1" \
    "$(ai_memory_marker_qs "$HOME/src/api")"
printf 'workspace = wrong\n' >"$HOME/.ai-memory.toml"
assert_eq "malformed root-only home marker keeps legacy parser behavior" "yes" \
    "$(case "$(ai_memory_marker_qs "$HOME/src/api")" in (*'&ai_memory_invalid_home_routes=1'*) printf no ;; (*) printf yes ;; esac)"
ai_memory_home
ROUTE_FS=$(printf '\034')
printf '[routes.path."C:/Work/API"]\nroute_workspace="windows"\nroute_project="drive"\n[routes.path."//Server/Share/API"]\nroute_workspace="windows"\nroute_project="unc"\n' >"$HOME/.ai-memory.toml"
assert_eq "home drive route matches components" "windows${ROUTE_FS}drive${ROUTE_FS}${ROUTE_FS}" \
    "$(ai_memory_home_route "$HOME/.ai-memory.toml" 'c:/work/api/lib' '')"
assert_eq "home UNC route matches components" "windows${ROUTE_FS}unc${ROUTE_FS}${ROUTE_FS}" \
    "$(ai_memory_home_route "$HOME/.ai-memory.toml" '//server/share/api/lib' '')"
# A Windows cwd keeps its backslashes all the way into the matcher: awk's
# `-v` would read `\b` and `\n` as escapes before `cleanpath` saw them.
assert_eq "home drive route matches a backslash cwd" "windows${ROUTE_FS}drive${ROUTE_FS}${ROUTE_FS}" \
    "$(ai_memory_home_route "$HOME/.ai-memory.toml" 'C:\Work\API\bin\new' '')"
printf '[routes.path."C:/"]\nroute_workspace="windows"\nroute_project="drive"\n' >"$HOME/.ai-memory.toml"
assert_eq "home drive root route is rejected" "invalid" \
    "$(ai_memory_home_route "$HOME/.ai-memory.toml" 'C:/child' '')"
printf '[routes.path."//server/share"]\nroute_workspace="windows"\nroute_project="unc"\n' >"$HOME/.ai-memory.toml"
assert_eq "home UNC root route is rejected" "invalid" \
    "$(ai_memory_home_route "$HOME/.ai-memory.toml" '//server/share/child' '')"
HOME="$TMP"
export HOME

# --- capture-only marker transparency (#668) ---------------------------
# A nested marker whose only content is [capture] must not shadow an outer
# marker's workspace/project: ai_memory_marker_qs skips it and forwards the
# OUTER marker's fields, while ai_memory_find_marker (used for [capture]
# itself) still resolves the INNER (nearest) marker.
mkdir -p "$TMP/scope/inner"
printf 'workspace = "acme"\nproject = "infra"\n' >"$TMP/scope/.ai-memory.toml"
printf '[capture]\nignore_paths = ["secret/**"]\n' >"$TMP/scope/inner/.ai-memory.toml"

assert_eq "capture-only marker: find_marker still resolves nearest" \
    "$TMP/scope/inner/.ai-memory.toml" \
    "$(ai_memory_find_marker "$TMP/scope/inner")"
assert_eq "capture-only marker: find_settings_marker skips it for the outer" \
    "$TMP/scope/.ai-memory.toml" \
    "$(ai_memory_find_settings_marker "$TMP/scope/inner")"
# `[messaging] inbox_notice_on_prompt` is a setting like the others: the
# native walk (`declares_more_than_capture`) stops at such a marker, so the
# script walk must too, or the two resolve different scopes for one cwd.
mkdir -p "$TMP/inbox-scope/inner"
printf 'workspace = "acme"\n' >"$TMP/inbox-scope/.ai-memory.toml"
printf '[messaging]\ninbox_notice_on_prompt = true\n' >"$TMP/inbox-scope/inner/.ai-memory.toml"
assert_eq "inbox-notice-only marker is a settings boundary" \
    "$TMP/inbox-scope/inner/.ai-memory.toml" \
    "$(ai_memory_find_settings_marker "$TMP/inbox-scope/inner")"
mkdir -p "$TMP/attach-scope/inner"
printf 'workspace = "acme"\n' >"$TMP/attach-scope/.ai-memory.toml"
printf '[workstream]\nattach_direct_launches = true\n' >"$TMP/attach-scope/inner/.ai-memory.toml"
assert_eq "workstream-attach-only marker is a settings boundary" \
    "$TMP/attach-scope/inner/.ai-memory.toml" \
    "$(ai_memory_find_settings_marker "$TMP/attach-scope/inner")"
printf '[retrieval]\ndefault_result_limit = 5\n' >"$TMP/attach-scope/inner/.ai-memory.toml"
assert_eq "retrieval-only marker is a settings boundary" \
    "$TMP/attach-scope/inner/.ai-memory.toml" \
    "$(ai_memory_find_settings_marker "$TMP/attach-scope/inner")"
assert_eq "capture-only marker: marker_qs forwards the OUTER scope" \
    "&cwd=$(ai_memory_url_encode "$TMP/scope/inner")&workspace=acme&project=infra&project_src=marker&profile_contribute=1&profile_consume=1&extra_scopes=" \
    "$(ai_memory_marker_qs "$TMP/scope/inner")"

# --- repository identity (#708) ----------------------------------------
# An undeclared checkout sends its normalised remote, with the credentials in
# the URL dropped on this side; a declared project outranks the remote and
# routes by name (nothing sent); an explicit identity outranks both.
# Normalisation itself is checked case by case against the shared fixture by
# `identity_parity_tests` in install_hooks.rs.
if command -v git >/dev/null 2>&1; then
    mkdir -p "$TMP/idrepo"
    git -C "$TMP/idrepo" init -q
    git -C "$TMP/idrepo" remote add origin "https://someone:tok3n@git.example.test/Acme/API.git"
    ID_CWD=$(ai_memory_url_encode "$TMP/idrepo")
    assert_eq "identity: undeclared checkout sends its remote" \
        "&cwd=$ID_CWD&identity=$(ai_memory_url_encode git.example.test/acme/api)&identity_src=git_remote&identity_style=path" \
        "$(ai_memory_marker_qs "$TMP/idrepo")"
    printf 'project = "mine"\n' >"$TMP/idrepo/.ai-memory.toml"
    assert_eq "identity: a declared project routes by name" \
        "&cwd=$ID_CWD&project=mine&project_src=marker&profile_contribute=1&profile_consume=1&extra_scopes=" \
        "$(ai_memory_marker_qs "$TMP/idrepo")"
    printf 'project = "mine"\nidentity = "Acme/Platform"\n' >"$TMP/idrepo/.ai-memory.toml"
    assert_eq "identity: an explicit identity outranks the project" \
        "&cwd=$ID_CWD&project=mine&project_src=marker&identity=$(ai_memory_url_encode acme/platform)&identity_src=explicit&profile_contribute=1&profile_consume=1&extra_scopes=" \
        "$(ai_memory_marker_qs "$TMP/idrepo")"
    # #1033: either explicit style rides along with a remote identity only.
    printf 'identity_style = "path"\n' >"$TMP/idrepo/.ai-memory.toml"
    assert_eq "identity: the path style rides along with the remote" \
        "&cwd=$ID_CWD&identity=$(ai_memory_url_encode git.example.test/acme/api)&identity_src=git_remote&identity_style=path&profile_contribute=1&profile_consume=1&extra_scopes=" \
        "$(ai_memory_marker_qs "$TMP/idrepo")"
    printf 'identity_style = "host_path"\n' >"$TMP/idrepo/.ai-memory.toml"
    assert_eq "identity: the host-path opt-out rides along with the remote" \
        "&cwd=$ID_CWD&identity=$(ai_memory_url_encode git.example.test/acme/api)&identity_src=git_remote&identity_style=host_path&profile_contribute=1&profile_consume=1&extra_scopes=" \
        "$(ai_memory_marker_qs "$TMP/idrepo")"
    printf 'identity_style = "path"\nidentity = "Acme/Platform"\n' >"$TMP/idrepo/.ai-memory.toml"
    assert_eq "identity: a declared identity sends no style" \
        "&cwd=$ID_CWD&identity=$(ai_memory_url_encode acme/platform)&identity_src=explicit&profile_contribute=1&profile_consume=1&extra_scopes=" \
        "$(ai_memory_marker_qs "$TMP/idrepo")"
    rm -rf "$TMP/idrepo"
fi

# A marker declaring [briefing] but no workspace/project is NOT capture-only
# (it declares a forwarded setting), so it stays a resolution boundary: the
# outer marker's scope must not leak through it.
printf '[briefing]\ninject_on_session_start = true\n' >"$TMP/scope/inner/.ai-memory.toml"
assert_eq "briefing-only marker is a settings boundary, not transparent" \
    "" "$(ai_memory_parse_toml_key "$(ai_memory_find_settings_marker "$TMP/scope/inner")" workspace)"
assert_eq "marker_qs stops at the briefing-only boundary" \
    "&cwd=$(ai_memory_url_encode "$TMP/scope/inner")&profile_contribute=1&profile_consume=1&extra_scopes=" \
    "$(ai_memory_marker_qs "$TMP/scope/inner")"

# A marker that only sets `[profile]` keys is a settings boundary too, and
# marker_qs forwards both flags (quoted or bare) as explicit 0/1 values.
mkdir -p "$TMP/profile-only/inner"
printf 'workspace = "outer"\n' >"$TMP/profile-only/.ai-memory.toml"
printf '[profile]\ncontribute = false\nconsume = "no"\n' >"$TMP/profile-only/inner/.ai-memory.toml"
assert_eq "profile-only marker is a settings boundary" \
    "$TMP/profile-only/inner/.ai-memory.toml" "$(ai_memory_find_settings_marker "$TMP/profile-only/inner")"
assert_eq "marker_qs forwards [profile] contribute and consume" \
    "&cwd=$(ai_memory_url_encode "$TMP/profile-only/inner")&profile_contribute=0&profile_consume=0&extra_scopes=" \
    "$(ai_memory_marker_qs "$TMP/profile-only/inner")"
assert_eq "marker_qs sends explicit [profile] defaults when a marker omits the keys" \
    "&cwd=$(ai_memory_url_encode "$TMP/profile-only")&workspace=outer&profile_contribute=1&profile_consume=1&extra_scopes=" \
    "$(ai_memory_marker_qs "$TMP/profile-only")"
# AI_MEMORY_AUTO_HANDOFF=off opts this execution out of the automatic handoff
# (#1951); only an explicit falsy value is forwarded, next to the managed run.
assert_eq "auto handoff unset sends nothing" "" "$(ai_memory_managed_qs)"
assert_eq "auto handoff off is forwarded" "&auto_handoff=0" \
    "$(AI_MEMORY_AUTO_HANDOFF=' Off ' ai_memory_managed_qs)"
assert_eq "auto handoff on sends nothing" "" "$(AI_MEMORY_AUTO_HANDOFF=on ai_memory_managed_qs)"
assert_eq "auto handoff rides with the managed run" "&managed_run=r1&auto_handoff=0" \
    "$(AI_MEMORY_RUN_ID=r1 AI_MEMORY_AUTO_HANDOFF=0 ai_memory_managed_qs)"

# AI_MEMORY_LINEAGE keeps an automatic handoff inside its conversation (#2702):
# a valid key is forwarded (trimmed, percent-encoded) after every other
# invocation flag; unset or blank is silent; an invalid key is dropped with one
# stderr line that never echoes the value, and the hook carries on.
assert_eq "lineage unset sends nothing" "" "$(ai_memory_managed_qs)"
assert_eq "a blank lineage sends nothing" "" "$(AI_MEMORY_LINEAGE='  ' ai_memory_managed_qs 2>&1)"
assert_eq "a valid lineage is forwarded" "&lineage=orca%3Abot-7.chat_42" \
    "$(AI_MEMORY_LINEAGE=' orca:bot-7.chat_42 ' ai_memory_managed_qs)"
assert_eq "lineage rides after the managed run and auto-handoff flag" \
    "&managed_run=r1&auto_handoff=0&lineage=conv-1" \
    "$(AI_MEMORY_RUN_ID=r1 AI_MEMORY_AUTO_HANDOFF=off AI_MEMORY_LINEAGE=conv-1 ai_memory_managed_qs)"
_ai_long=$(printf '%0129d' 0)
assert_eq "a 128-character lineage is accepted" "&lineage=$(printf '%0128d' 0)" \
    "$(AI_MEMORY_LINEAGE="$(printf '%0128d' 0)" ai_memory_managed_qs)"
for _ai_bad in 'has space' 'semi;colon' 'slash/x' "$_ai_long"; do
    assert_eq "invalid lineage '$_ai_bad' sends nothing" "" \
        "$(AI_MEMORY_LINEAGE="$_ai_bad" ai_memory_managed_qs 2>/dev/null)"
    _ai_err=$(AI_MEMORY_LINEAGE="$_ai_bad" ai_memory_managed_qs 2>&1 >/dev/null)
    case "$_ai_err" in
        *"$_ai_bad"*) _ai_echoed=yes ;;
        *) _ai_echoed=no ;;
    esac
    assert_eq "invalid lineage '$_ai_bad' is diagnosed once without its value" \
        "1 AI_MEMORY_LINEAGE no" \
        "$(printf '%s\n' "$_ai_err" | grep -c .) $(printf '%s' "$_ai_err" | grep -o AI_MEMORY_LINEAGE | head -n 1) $_ai_echoed"
done

# A harness that trusts $PWD reports the symlinked checkout; the run boundary
# also gets the resolved one, and only then.
mkdir -p "$TMP/run-cwd/real"
ln -s real "$TMP/run-cwd/link"
RUN_CWD_REAL=$(cd "$TMP/run-cwd/real" && pwd -P)
# Git Bash without symlink rights copies the directory instead.
if [ -L "$TMP/run-cwd/link" ]; then
    assert_eq "managed run adds the resolved checkout for a symlinked cwd" \
        "&managed_run=r1&managed_cwd=$(ai_memory_url_encode "$RUN_CWD_REAL")" \
        "$(AI_MEMORY_RUN_ID=r1 ai_memory_managed_qs "$TMP/run-cwd/link")"
fi
assert_eq "managed run sends no resolved checkout when it is the reported one" \
    "&managed_run=r1" "$(AI_MEMORY_RUN_ID=r1 ai_memory_managed_qs "$RUN_CWD_REAL")"
assert_eq "managed run never respells a Windows cwd" \
    "&managed_run=r1" "$(cd "$TMP/run-cwd" && { mkdir -p 'C:' 2>/dev/null || true; } && AI_MEMORY_RUN_ID=r1 ai_memory_managed_qs 'C:/')"
assert_eq "managed run ignores a cwd that cannot be entered" \
    "&managed_run=r1" "$(AI_MEMORY_RUN_ID=r1 ai_memory_managed_qs "$TMP/run-cwd/missing")"
assert_eq "a direct launch sends no resolved checkout" "" \
    "$(ai_memory_managed_qs "$TMP/run-cwd/link")"

# AI_MEMORY_SESSION_ORIGIN=automation marks an orchestrator-launched session so
# the profile harvester can skip its prompts (#2180); only the recognised token
# is forwarded, between the managed run and the auto-handoff flag.
assert_eq "session origin automation is forwarded" "&session_origin=automation" \
    "$(AI_MEMORY_SESSION_ORIGIN=automation ai_memory_managed_qs)"
assert_eq "session origin tolerates surrounding whitespace" "&session_origin=automation" \
    "$(AI_MEMORY_SESSION_ORIGIN=' automation ' ai_memory_managed_qs)"
assert_eq "an unknown session origin sends nothing" "" \
    "$(AI_MEMORY_SESSION_ORIGIN=interactive ai_memory_managed_qs)"
assert_eq "session origin rides with the managed run" \
    "&managed_run=r1&session_origin=automation" \
    "$(AI_MEMORY_RUN_ID=r1 AI_MEMORY_SESSION_ORIGIN=automation ai_memory_managed_qs)"

mkdir -p "$TMP/handoff-off/inner" "$TMP/handoff-on" "$TMP/ps-handoff-empty"
printf 'workspace = "outer"\n' >"$TMP/handoff-off/.ai-memory.toml"
printf '[handoff]\ndeliver_on_session_start = "false"\n' >"$TMP/handoff-off/inner/.ai-memory.toml"
printf '[handoff]\ndeliver_on_session_start = true\n' >"$TMP/handoff-on/.ai-memory.toml"
printf 'workspace = "outer"\n[handoff]\ndeliver_on_session_start = ""\n' >"$TMP/ps-handoff-empty/.ai-memory.toml"
assert_eq "handoff-only marker is a settings boundary" \
    "$TMP/handoff-off/inner/.ai-memory.toml" "$(ai_memory_find_settings_marker "$TMP/handoff-off/inner")"
assert_eq "marker_qs forwards the [handoff] opt-out" \
    "&cwd=$(ai_memory_url_encode "$TMP/handoff-off/inner")&profile_contribute=1&profile_consume=1&extra_scopes=&handoff=0" \
    "$(ai_memory_marker_qs "$TMP/handoff-off/inner")"
assert_eq "marker_qs omits handoff for a sibling project without the key" \
    "&cwd=$(ai_memory_url_encode "$TMP/handoff-off")&workspace=outer&profile_contribute=1&profile_consume=1&extra_scopes=" \
    "$(ai_memory_marker_qs "$TMP/handoff-off")"
assert_eq "marker_qs forwards a declared handoff opt-in" \
    "&cwd=$(ai_memory_url_encode "$TMP/handoff-on")&profile_contribute=1&profile_consume=1&extra_scopes=&handoff=1" \
    "$(ai_memory_marker_qs "$TMP/handoff-on")"
# [recovery] uses the same key without opting out of handoffs.
mkdir -p "$TMP/recovery-off/inner" "$TMP/recovery-on"
printf 'workspace = "outer"\n' >"$TMP/recovery-off/.ai-memory.toml"
printf '[recovery]\ndeliver_on_session_start = "false"\n' >"$TMP/recovery-off/inner/.ai-memory.toml"
printf '[recovery]\ndeliver_on_session_start = true\n' >"$TMP/recovery-on/.ai-memory.toml"
assert_eq "recovery-only marker is a settings boundary" \
    "$TMP/recovery-off/inner/.ai-memory.toml" "$(ai_memory_find_settings_marker "$TMP/recovery-off/inner")"
assert_eq "marker_qs forwards recovery without disabling handoff" \
    "&cwd=$(ai_memory_url_encode "$TMP/recovery-off/inner")&profile_contribute=1&profile_consume=1&extra_scopes=&recovery=0" \
    "$(ai_memory_marker_qs "$TMP/recovery-off/inner")"
assert_eq "marker_qs forwards a declared recovery opt-in" \
    "&cwd=$(ai_memory_url_encode "$TMP/recovery-on")&profile_contribute=1&profile_consume=1&extra_scopes=&recovery=1" \
    "$(ai_memory_marker_qs "$TMP/recovery-on")"
printf '[handoff]\ndeliver_on_session_start = false\n[recovery]\ndeliver_on_session_start = false\n' >"$TMP/recovery-on/.ai-memory.toml"
assert_eq "marker_qs forwards independent handoff and recovery opt-outs" \
    "&cwd=$(ai_memory_url_encode "$TMP/recovery-on")&profile_contribute=1&profile_consume=1&extra_scopes=&handoff=0&recovery=0" \
    "$(ai_memory_marker_qs "$TMP/recovery-on")"
# `[recall] extra_scopes` (#2696): forwarded verbatim (URL-encoded) once a
# marker resolves, empty when the key is absent so removing it clears the
# stored list, and the key alone makes a marker a settings boundary. The
# `[briefing] include_extra_scopes` opt-in rides with the brief query.
mkdir -p "$TMP/extra-scopes/inner"
printf 'workspace = "outer"\n' >"$TMP/extra-scopes/.ai-memory.toml"
printf '[recall]\nextra_scopes = "default/org-context, acme/shared" # org\n[briefing]\ninject_on_session_start = true\ninclude_extra_scopes = true\n' \
    >"$TMP/extra-scopes/inner/.ai-memory.toml"
assert_eq "extra_scopes marker is a settings boundary" \
    "$TMP/extra-scopes/inner/.ai-memory.toml" "$(ai_memory_find_settings_marker "$TMP/extra-scopes/inner")"
assert_eq "marker_qs forwards [recall] extra_scopes" \
    "&cwd=$(ai_memory_url_encode "$TMP/extra-scopes/inner")&profile_contribute=1&profile_consume=1&extra_scopes=default%2Forg-context%2C%20acme%2Fshared" \
    "$(ai_memory_marker_qs "$TMP/extra-scopes/inner")"
assert_eq "briefing query forwards [briefing] include_extra_scopes" \
    "&briefing=true&briefing_extra_scopes=true" "$(ai_memory_briefing_qs "$TMP/extra-scopes/inner")"
assert_eq "a resolved marker without extra_scopes clears it" \
    "&cwd=$(ai_memory_url_encode "$TMP/extra-scopes")&workspace=outer&profile_contribute=1&profile_consume=1&extra_scopes=" \
    "$(ai_memory_marker_qs "$TMP/extra-scopes")"
XS_PS=$(grep -Fq '&extra_scopes=$([uri]::EscapeDataString($extraScopes))' hooks/lib/ai-memory-hook.ps1 \
    && grep -Fq '&briefing_extra_scopes=$([uri]::EscapeDataString($includeExtra))' hooks/lib/ai-memory-hook.ps1 \
    && grep -q '"extra_scopes", "include_extra_scopes"' hooks/lib/ai-memory-hook.ps1 \
    && printf 'ok' || printf 'missing')
assert_eq "powershell forwards [recall] extra_scopes and the brief opt-in (static)" "ok" "$XS_PS"
# `[briefing] inject_on_subagent_start` alone is a settings boundary too, and
# only the subagent-start query forwards it; the session-start opt-in stays
# its own.
mkdir -p "$TMP/subagent-only/inner" "$TMP/subagent-key-only/inner" "$TMP/session-brief-only"
printf 'workspace = "outer"\n' >"$TMP/subagent-only/.ai-memory.toml"
printf '[briefing]\ninject_on_subagent_start = true\nmax_chars = 6000\n' >"$TMP/subagent-only/inner/.ai-memory.toml"
printf 'workspace = "outer"\n' >"$TMP/subagent-key-only/.ai-memory.toml"
printf '[briefing]\ninject_on_subagent_start = true\n' >"$TMP/subagent-key-only/inner/.ai-memory.toml"
printf '[briefing]\ninject_on_session_start = true\n' >"$TMP/session-brief-only/.ai-memory.toml"
assert_eq "subagent-brief-only marker is a settings boundary" \
    "$TMP/subagent-key-only/inner/.ai-memory.toml" "$(ai_memory_find_settings_marker "$TMP/subagent-key-only/inner")"
assert_eq "the subagent briefing query forwards its own opt-in" \
    "&briefing=true&briefing_budget=6000" "$(ai_memory_subagent_briefing_qs "$TMP/subagent-only/inner")"
assert_eq "the session-start briefing query ignores the subagent opt-in" \
    "" "$(ai_memory_briefing_qs "$TMP/subagent-only/inner")"
assert_eq "the subagent briefing query ignores the session-start opt-in" \
    "" "$(ai_memory_subagent_briefing_qs "$TMP/session-brief-only")"
HF_PS=$(grep -q 'deliver_on_session_start' hooks/lib/ai-memory-hook.ps1 \
    && grep -Fq '&handoff=$handoffValue' hooks/lib/ai-memory-hook.ps1 \
    && grep -Fq '&recovery=$recoveryValue' hooks/lib/ai-memory-hook.ps1 \
    && grep -q 'Get-AiMemoryTomlScopedFlag' hooks/lib/ai-memory-hook.ps1 \
    && printf 'ok' || printf 'missing')
assert_eq "powershell marker query forwards delivery values (static)" "ok" "$HF_PS"
PSH=""
if command -v pwsh >/dev/null 2>&1; then
    PSH=$(command -v pwsh)
elif command -v powershell >/dev/null 2>&1; then
    PSH=$(command -v powershell)
fi
if [ -n "$PSH" ]; then
    PS_LIB=$(host_path "$PWD/hooks/lib/ai-memory-hook.ps1")
    PS_CWD=$(host_path "$TMP/profile-only/inner")
    PS_QS=$(HOME="$TMP" "$PSH" -NoProfile -ExecutionPolicy Bypass -Command \
        ". '$PS_LIB'; Get-AiMemoryMarkerQuery -Cwd '$PS_CWD'")
    case "$PS_QS" in
        *"&profile_contribute=0&profile_consume=0"*) PS_PROFILE="ok" ;;
        *) PS_PROFILE="got: $PS_QS" ;;
    esac
    assert_eq "powershell marker query forwards [profile] flags" "ok" "$PS_PROFILE"
else
    PS_PROFILE=$(grep -q '&profile_contribute=' hooks/lib/ai-memory-hook.ps1 \
        && grep -q '&profile_consume=' hooks/lib/ai-memory-hook.ps1 \
        && printf 'ok' || printf 'missing')
    assert_eq "powershell marker query forwards [profile] flags (static)" "ok" "$PS_PROFILE"
fi
if [ -n "$PSH" ]; then
    PS_REC_CWD=$(host_path "$TMP/recovery-off/inner")
    PS_REC_QS=$(HOME="$TMP" "$PSH" -NoProfile -ExecutionPolicy Bypass -Command \
        ". '$PS_LIB'; Get-AiMemoryMarkerQuery -Cwd '$PS_REC_CWD'")
    case "$PS_REC_QS" in
        *"&profile_contribute=1&profile_consume=1&extra_scopes=&recovery=0"*) PS_RECOVERY="ok" ;;
        *) PS_RECOVERY="got: $PS_REC_QS" ;;
    esac
    case "$PS_REC_QS" in
        *"&handoff="*) PS_RECOVERY="unexpected handoff value: $PS_REC_QS" ;;
    esac
    assert_eq "powershell forwards recovery without disabling handoff" "ok" "$PS_RECOVERY"
fi
if [ -n "$PSH" ]; then
    PS_HAND_CWD=$(host_path "$TMP/handoff-on")
    PS_HAND_QS=$(HOME="$TMP" "$PSH" -NoProfile -ExecutionPolicy Bypass -Command \
        ". '$PS_LIB'; Get-AiMemoryMarkerQuery -Cwd '$PS_HAND_CWD'")
    assert_eq "powershell forwards a declared handoff opt-in" \
        "&cwd=$(ai_memory_url_encode "$PS_HAND_CWD")&profile_contribute=1&profile_consume=1&extra_scopes=&handoff=1" \
        "$PS_HAND_QS"
    PS_EMPTY_CWD=$(host_path "$TMP/ps-handoff-empty")
    PS_EMPTY_QS=$(HOME="$TMP" "$PSH" -NoProfile -ExecutionPolicy Bypass -Command \
        ". '$PS_LIB'; Get-AiMemoryMarkerQuery -Cwd '$PS_EMPTY_CWD'")
    assert_eq "powershell treats an exact empty delivery value as absent" \
        "&cwd=$(ai_memory_url_encode "$PS_EMPTY_CWD")&workspace=outer&profile_contribute=1&profile_consume=1&extra_scopes=" \
        "$PS_EMPTY_QS"
fi
if [ -n "$PSH" ]; then
    PS_XS_CWD=$(host_path "$TMP/extra-scopes/inner")
    PS_XS=$(HOME="$TMP" "$PSH" -NoProfile -ExecutionPolicy Bypass -Command \
        ". '$PS_LIB'; (Get-AiMemoryMarkerQuery -Cwd '$PS_XS_CWD') + '|' + (Get-AiMemoryBriefingQuery -Cwd '$PS_XS_CWD')")
    assert_eq "powershell forwards [recall] extra_scopes and the brief opt-in" \
        "&cwd=$(ai_memory_url_encode "$PS_XS_CWD")&profile_contribute=1&profile_consume=1&extra_scopes=default%2Forg-context%2C%20acme%2Fshared|&briefing=true&briefing_extra_scopes=true" \
        "$PS_XS"
fi
if [ -n "$PSH" ]; then
    PS_SUB_CWD=$(host_path "$TMP/subagent-only/inner")
    PS_SUB_MARKER=$(host_path "$TMP/subagent-key-only/inner/.ai-memory.toml")
    PS_SUB=$(HOME="$TMP" "$PSH" -NoProfile -ExecutionPolicy Bypass -Command \
        ". '$PS_LIB'; (Get-AiMemoryBriefingQuery -Cwd '$PS_SUB_CWD' -Key 'inject_on_subagent_start') + '|' + (Get-AiMemoryBriefingQuery -Cwd '$PS_SUB_CWD') + '|' + (Test-AiMemoryMarkerDeclaresSettings -File '$PS_SUB_MARKER')")
    assert_eq "powershell forwards only the subagent opt-in, a settings boundary" \
        "&briefing=true&briefing_budget=6000||True" "$PS_SUB"
else
    PS_SUB=$(grep -q '"inject_on_subagent_start"' hooks/lib/ai-memory-hook.ps1 \
        && grep -q '/brief?agent=' hooks/lib/ai-memory-hook.ps1 \
        && grep -q 'SubagentStartBrief' hooks/claude-code/subagent-start.ps1 \
        && printf 'ok' || printf 'missing')
    assert_eq "powershell delivers the subagent brief (static)" "ok" "$PS_SUB"
fi
# #2134: a hook installed without a baked token relies on the server's token
# file; the wrapper must fall back to it when AI_MEMORY_AUTH_TOKEN is unset.
PS_TOKEN_STATIC=$(grep -q 'function Get-AiMemoryStoredToken' hooks/lib/ai-memory-hook.ps1 \
    && grep -Fq 'if (-not $BearerToken) { $BearerToken = Get-AiMemoryStoredToken }' hooks/lib/ai-memory-hook.ps1 \
    && printf 'ok' || printf 'missing')
assert_eq "powershell wrapper falls back to the stored token file (static)" "ok" "$PS_TOKEN_STATIC"
if [ -n "$PSH" ]; then
    mkdir -p "$TMP/ps-token/auth-tokens" "$TMP/ps-token-empty"
    printf 'stored-secret\n' > "$TMP/ps-token/auth-tokens/default"
    PS_TOKEN_DIR=$(host_path "$TMP/ps-token")
    PS_TOKEN_EMPTY_DIR=$(host_path "$TMP/ps-token-empty")
    PS_TOKEN_OUT=$("$PSH" -NoProfile -ExecutionPolicy Bypass -Command \
        "\$env:AI_MEMORY_DATA_DIR='$PS_TOKEN_DIR'; . '$PS_LIB'; \$present = Get-AiMemoryStoredToken; \$env:AI_MEMORY_DATA_DIR='$PS_TOKEN_EMPTY_DIR'; \$absent = Get-AiMemoryStoredToken; \$present + '|' + \$absent")
    assert_eq "powershell reads the stored token file, empty when absent" "stored-secret|" "$PS_TOKEN_OUT"
fi

# A capture-only marker with no scope-declaring ancestor: still transparent,
# and resolution falls back exactly as it does with no marker at all.
mkdir -p "$TMP/no-outer-scope/inner"
printf '[capture]\nignore_paths = ["a/**"]\n' >"$TMP/no-outer-scope/inner/.ai-memory.toml"
assert_eq "capture-only marker with no ancestor scope: settings walk finds none" \
    "" "$(ai_memory_find_settings_marker "$TMP/no-outer-scope/inner")"
assert_eq "capture-only marker with no ancestor scope: marker_qs is cwd-only" \
    "&cwd=$(ai_memory_url_encode "$TMP/no-outer-scope/inner")" \
    "$(ai_memory_marker_qs "$TMP/no-outer-scope/inner")"

# --- repo-root strategy: host-side resolution -------------------------
# Outside any git repo the helper stays silent (caller keeps basename(cwd)).
assert_eq "repo_root_project on non-git path is empty" "" \
    "$(ai_memory_repo_root_project "$TMP/nonexistent")"

if command -v git >/dev/null 2>&1; then
    REPO="$TMP/repos/acme-api"
    mkdir -p "$REPO"
    git init -q "$REPO"
    git -C "$REPO" -c user.email=t@example.com -c user.name=t \
        commit -q --no-gpg-sign --allow-empty -m init

    # A subdirectory of the main checkout collapses to the repo basename
    # (not the subdir name) when the marker selects repo-root and pins no
    # explicit project.
    mkdir -p "$REPO/crates/cli"
    printf 'workspace = "oss"\nproject_strategy = "repo-root"\n' >"$REPO/.ai-memory.toml"
    QSR=$(ai_memory_marker_qs "$REPO/crates/cli")
    assert_eq "repo-root: subdir resolves to repo basename" \
        "&cwd=$(ai_memory_url_encode "$REPO/crates/cli")&workspace=oss&project=acme-api&project_src=repo-root&project_strategy=repo-root&profile_contribute=1&profile_consume=1&extra_scopes=" \
        "$QSR"

    rm -f "$REPO/.ai-memory.toml"
    AI_MEMORY_PROJECT_STRATEGY=repo-root
    export AI_MEMORY_PROJECT_STRATEGY
    QSE=$(ai_memory_marker_qs "$REPO/crates/cli")
    assert_eq "repo-root env: no marker resolves to repo basename" \
        "&cwd=$(ai_memory_url_encode "$REPO/crates/cli")&project=acme-api&project_src=repo-root&project_strategy=repo-root" \
        "$QSE"

    printf 'workspace = "oss"\nproject = "pinned"\nproject_strategy = "basename"\n' \
        >"$REPO/.ai-memory.toml"
    QSO=$(ai_memory_marker_qs "$REPO/crates/cli")
    assert_eq "marker project strategy overrides env default" \
        "&cwd=$(ai_memory_url_encode "$REPO/crates/cli")&workspace=oss&project=pinned&project_src=marker&project_strategy=basename&profile_contribute=1&profile_consume=1&extra_scopes=" \
        "$QSO"
    unset AI_MEMORY_PROJECT_STRATEGY

    printf 'workspace = "oss"\nproject_strategy = "repo-root"\n' >"$REPO/.ai-memory.toml"

    # A linked worktree whose directory lives OUTSIDE the main repo tree
    # (a common layout: tools that keep worktrees in a separate directory)
    # has no .ai-memory.toml ancestor of its own, yet still collapses to the
    # MAIN repo basename via the commondir pointer. The strategy comes from a
    # marker placed above the worktrees directory.
    WT="$TMP/worktrees/acme-api/wt-feature"
    mkdir -p "$TMP/worktrees/acme-api"
    printf 'workspace = "oss"\nproject_strategy = "repo-root"\n' >"$TMP/worktrees/.ai-memory.toml"
    if git -C "$REPO" worktree add -q "$WT" >/dev/null 2>&1; then
        QSW=$(ai_memory_marker_qs "$WT")
        assert_eq "repo-root: out-of-tree worktree collapses to main repo" \
            "&cwd=$(ai_memory_url_encode "$WT")&workspace=oss&project=acme-api&project_src=repo-root&project_strategy=repo-root&profile_contribute=1&profile_consume=1&extra_scopes=" \
            "$QSW"
    fi

    # An explicit project pin always wins over repo-root resolution.
    printf 'workspace = "oss"\nproject = "pinned"\nproject_strategy = "repo-root"\n' \
        >"$REPO/.ai-memory.toml"
    QSP=$(ai_memory_marker_qs "$REPO/crates/cli")
    assert_eq "explicit project pin beats repo-root" \
        "&cwd=$(ai_memory_url_encode "$REPO/crates/cli")&workspace=oss&project=pinned&project_src=marker&project_strategy=repo-root&profile_contribute=1&profile_consume=1&extra_scopes=" \
        "$QSP"

    PSH=""
    if command -v pwsh >/dev/null 2>&1; then
        PSH=$(command -v pwsh)
    elif command -v powershell >/dev/null 2>&1; then
        PSH=$(command -v powershell)
    fi
    if [ -n "$PSH" ]; then
        PS_LIB=$(host_path "$PWD/hooks/lib/ai-memory-hook.ps1")
        PS_CWD=$(host_path "$REPO/crates/cli")
        PS_REPO=$("$PSH" -NoProfile -ExecutionPolicy Bypass -Command \
            ". '$PS_LIB'; Get-AiMemoryRepoRootProject -Cwd '$PS_CWD'")
        assert_eq "powershell repo-root helper resolves repo basename" "acme-api" "$PS_REPO"
    else
        PS_STATIC=$(grep -q 'function Get-AiMemoryRepoRootProject' hooks/lib/ai-memory-hook.ps1 \
            && grep -q -- '--git-common-dir' hooks/lib/ai-memory-hook.ps1 \
            && grep -q 'Get-AiMemoryRepoRootProject -Cwd' hooks/lib/ai-memory-hook.ps1 \
            && printf 'ok' || printf 'missing')
        assert_eq "powershell repo-root helper has static parity" "ok" "$PS_STATIC"
    fi
fi

# --- url_encode -------------------------------------------------------
assert_eq "url_encode passes safe slug"   "movvia" "$(ai_memory_url_encode "movvia")"
assert_eq "url_encode escapes ampersand"  "a%26b"  "$(ai_memory_url_encode "a&b")"
assert_eq "url_encode escapes equals"     "a%3Db"  "$(ai_memory_url_encode "a=b")"
assert_eq "url_encode escapes plus"       "a%2Bb"  "$(ai_memory_url_encode "a+b")"
assert_eq "url_encode escapes Windows cwd" "C%3A%5Cdev%5Cmyproject" \
    "$(ai_memory_url_encode 'C:\dev\myproject')"
assert_eq "url_encode encodes UTF-8 per byte" "r%C3%A9po" "$(ai_memory_url_encode 'répo')"
# macOS /bin/sh is bash 3.2, which sign-extends bytes >= 0x80 in `printf "'c"`.
assert_eq "url_encode encodes an accented macOS path" \
    "%2FUsers%2Fme%2F%C3%81rea%20de%20Trabalho" \
    "$(ai_memory_url_encode '/Users/me/Área de Trabalho')"

# --- offline spool ----------------------------------------------------
# Without an explicit data-dir, the script fallback must agree with the
# native client's platform default. In particular, macOS setup stores state
# under Application Support rather than a shadow ~/.local/share tree.
MAC_HOME="$TMP/mac-home"
mkdir -p "$MAC_HOME/Library/Application Support/ai-memory"
: > "$MAC_HOME/Library/Application Support/ai-memory/auth-header"
MAC_STATE=$(
    HOME="$MAC_HOME"; export HOME
    unset AI_MEMORY_DATA_DIR XDG_DATA_HOME
    uname() { printf 'Darwin\n'; }
    ai_memory_state_dir
)
assert_eq "state_dir uses the macOS data directory" \
    "$MAC_HOME/Library/Application Support/ai-memory" "$MAC_STATE"
MAC_AUTH=$(
    HOME="$MAC_HOME"; export HOME
    unset AI_MEMORY_DATA_DIR XDG_DATA_HOME
    uname() { printf 'Darwin\n'; }
    ai_memory_auth_header_file
)
assert_eq "auth header follows the macOS state directory" \
    "$MAC_HOME/Library/Application Support/ai-memory/auth-header" "$MAC_AUTH"

# SECURITY.md promises the data dir is 0700 independent of umask. The shell
# bundle creates it with `mkdir -p` like the native writer's
# `create_private_dir`, so every missing directory it creates is made under
# umask 077: a caller's permissive umask must not leave the spool, the
# briefing markers or the session-id bridge traversable by other accounts.
# An existing directory belongs to the operator and keeps its mode.
PRIVATE_BIN="$TMP/private-bin"
mkdir -p "$PRIVATE_BIN"
PRIVATE_REAL_MKDIR=$(command -v mkdir)
PRIVATE_UMASK_LOG="$TMP/private-mkdir.umask"
: >"$PRIVATE_UMASK_LOG"
cat >"$PRIVATE_BIN/mkdir" <<EOF
#!/bin/sh
printf '%s\\n' "\$(umask)" >>"$PRIVATE_UMASK_LOG"
exec "$PRIVATE_REAL_MKDIR" "\$@"
EOF
chmod +x "$PRIVATE_BIN/mkdir"
PRIVATE_DATA="$TMP/private-state"
(
    umask 022
    AI_MEMORY_DATA_DIR="$PRIVATE_DATA"
    PATH="$PRIVATE_BIN:$PATH"
    export AI_MEMORY_DATA_DIR PATH
    ai_memory_spool_event 'http://127.0.0.1:1/hook?event=stop&agent=cursor' '{"e":"private"}'
    ai_memory_mark_briefed "$PRIVATE_DATA/briefed/k1"
    ai_memory_session_id_qs stoptest session-start '{}' >/dev/null
)
assert_eq "spool, briefed and hook-state dirs are created under umask 077" "0" \
    "$(grep -cv '^0*77$' "$PRIVATE_UMASK_LOG" 2>/dev/null || true)"
assert_eq "every creation site used the private mkdir" "3" \
    "$(wc -l <"$PRIVATE_UMASK_LOG" | tr -d ' ')"
assert_eq "briefing marker written inside the private state dir" "1" \
    "$([ -f "$PRIVATE_DATA/briefed/k1" ] && printf 1 || printf 0)"
PRIVATE_EXISTING="$TMP/private-existing"
mkdir -p "$PRIVATE_EXISTING"
chmod 755 "$PRIVATE_EXISTING"
(
    umask 022
    AI_MEMORY_DATA_DIR="$PRIVATE_EXISTING"
    export AI_MEMORY_DATA_DIR
    ai_memory_spool_event 'http://127.0.0.1:1/hook?event=stop&agent=cursor' '{"e":"existing"}'
)
case "$(command uname -s)" in
    MINGW*|MSYS*|CYGWIN*) ;;
    *)
        assert_eq "a new spool state dir is owner-only" "drwx------" \
            "$(ls -ld "$PRIVATE_DATA" | cut -c1-10)"
        assert_eq "its briefing and session-id dirs are owner-only" "drwx------ drwx------" \
            "$(ls -ld "$PRIVATE_DATA/briefed" "$PRIVATE_DATA/hook-state" 2>/dev/null | cut -c1-10 | tr '\n' ' ' | sed 's/ $//')"
        assert_eq "an existing widened state dir keeps its mode" "drwxr-xr-x" \
            "$(ls -ld "$PRIVATE_EXISTING" | cut -c1-10)"
        assert_eq "its spool dir is still owner-only" "drwx------" \
            "$(ls -ld "$PRIVATE_EXISTING/hook-spool" | cut -c1-10)"
        ;;
esac

# The spool dir follows the data dir, which the harness pins inside $TMP.
AI_MEMORY_DATA_DIR="$TMP/spool-data"
export AI_MEMORY_DATA_DIR

MS=$(ai_memory_now_ms)
assert_eq "now_ms is 13 digits" "13" "$(printf '%s' "$MS" | wc -c | tr -d ' ')"
case "$MS" in
    *[!0-9]*) assert_eq "now_ms is all digits" "digits" "$MS" ;;
    *) assert_eq "now_ms is all digits" "digits" "digits" ;;
esac

# A body carrying every escape ai_memory_json_string emits must survive the
# write/read round trip byte for byte, or a drained event is corrupted.
SPOOL_BODY='{"t":"quote \" backslash \\ newline
tab\ttail"}'
ai_memory_spool_event "http://127.0.0.1:1/hook?event=stop&agent=cursor" "$SPOOL_BODY"
SPOOL_FILE=$(ls "$TMP/spool-data/hook-spool/"*.json 2>/dev/null | head -n 1)
assert_eq "spool_event writes one entry" "1" \
    "$(ls "$TMP/spool-data/hook-spool/"*.json 2>/dev/null | wc -l | tr -d ' ')"
assert_eq "spooled body round-trips" "$SPOOL_BODY" "$(ai_memory_json_field body "$SPOOL_FILE")"
case "$(ai_memory_json_field url "$SPOOL_FILE")" in
    *ingest_key=sh*) SPOOL_HAS_INGEST_KEY=yes ;;
    *) SPOOL_HAS_INGEST_KEY=no ;;
esac
assert_eq "spool_event mints an ingest_key" "yes" "$SPOOL_HAS_INGEST_KEY"
assert_eq "spool entry is 0600" "600" \
    "$(ls -l "$SPOOL_FILE" | cut -c2-10 | tr 'rwx-' '4210' | awk '{print substr($0,1,3)+0 substr($0,4,3)+0 substr($0,7,3)+0}' >/dev/null 2>&1; \
       if [ -r "$SPOOL_FILE" ] && [ ! -x "$SPOOL_FILE" ]; then printf '600'; else printf 'other'; fi)"
assert_eq "spool filename is <ms>-<pid>-<seq>.json" "ok" \
    "$(basename "$SPOOL_FILE" | grep -Eq '^[0-9]{13}-[0-9]+-[0-9a-f]{16}\.json$' && printf ok || printf bad)"

# The spool cap SECURITY.md documents (at most 10,000 entries, the same cap
# `hook_spool.rs` enforces for the native writer through `MAX_SPOOL_FILES`)
# holds for the script writer too: a spool already at the cap drops the new
# event instead of growing without bound while the server stays unreachable.
# Expiry stays the drain's job, so nothing here touches a queued entry.
AI_MEMORY_DATA_DIR="$TMP/spool-capped"
export AI_MEMORY_DATA_DIR
AI_MEMORY_SPOOL_MAX_FILES=2
export AI_MEMORY_SPOOL_MAX_FILES
ai_memory_spool_event "http://127.0.0.1:1/hook?event=stop&agent=cursor" '{"n":1}'
ai_memory_spool_event "http://127.0.0.1:1/hook?event=stop&agent=cursor" '{"n":2}'
ai_memory_spool_event "http://127.0.0.1:1/hook?event=stop&agent=cursor" '{"n":3}'
assert_eq "a spool at the cap refuses the new event" "2" \
    "$(ls "$TMP/spool-capped/hook-spool/"*.json 2>/dev/null | wc -l | tr -d ' ')"
unset AI_MEMORY_SPOOL_MAX_FILES

AI_MEMORY_DATA_DIR="$TMP/spool-data"
export AI_MEMORY_DATA_DIR

# A `\uXXXX` escape means a richer serializer wrote the entry (the native
# binary). The shell reader declines it rather than mangling the payload, so
# `ai-memory hook-drain` still delivers it.
printf '%s' '{"url":"http://x/y","body":"{\"a\":\"\u0007\"}","created_ms":1,"auth_mode":"none","attempts":0}' \
    >"$TMP/spool-data/hook-spool/foreign.json"
ai_memory_json_field body "$TMP/spool-data/hook-spool/foreign.json" >/dev/null 2>&1 \
    && FOREIGN=read || FOREIGN=declined
assert_eq "json_field declines a \\u escape" "declined" "$FOREIGN"
rm -f "$TMP/spool-data/hook-spool/foreign.json"

# A timeout can hide a successful server write. The initial attempt and the
# spooled replay must carry the same key so the server can reject the replay.
rm -f "$TMP/spool-data/hook-spool/"*.json
CURL_ATTEMPT_FILE="$TMP/curl-attempt-url"
curl() {
    while [ "$#" -gt 0 ]; do
        case "$1" in
            http://* | https://*) printf '%s' "$1" >"$CURL_ATTEMPT_FILE" ;;
        esac
        shift
    done
    cat >/dev/null
    return 28
}
printf '%s' '{"e":"ambiguous"}' \
    | ai_memory_post_hook "http://127.0.0.1:49374/hook?event=stop&agent=cursor" >/dev/null 2>&1
unset -f curl
SPOOL_FILE=$(ls "$TMP/spool-data/hook-spool/"*.json 2>/dev/null | head -n 1)
ATTEMPT_URL=$(cat "$CURL_ATTEMPT_FILE")
SPOOL_URL=$(ai_memory_json_field url "$SPOOL_FILE")
case "$ATTEMPT_URL" in
    *ingest_key=sh*) ATTEMPT_HAS_INGEST_KEY=yes ;;
    *) ATTEMPT_HAS_INGEST_KEY=no ;;
esac
assert_eq "post_hook keys the initial delivery" "yes" "$ATTEMPT_HAS_INGEST_KEY"
assert_eq "post_hook preserves the key after an ambiguous delivery" \
    "$ATTEMPT_URL" "$SPOOL_URL"

# An unreachable server must leave the event on disk instead of dropping it.
rm -f "$TMP/spool-data/hook-spool/"*.json
printf '%s' '{"e":"unreachable"}' \
    | ai_memory_post_hook "http://127.0.0.1:1/hook?event=post-tool-use&agent=cursor" >/dev/null 2>&1
assert_eq "post_hook spools an undelivered event" "1" \
    "$(ls "$TMP/spool-data/hook-spool/"*.json 2>/dev/null | wc -l | tr -d ' ')"

# A 429 saturation response must spool the event for retry, while terminal 4xx is dropped.
rm -f "$TMP/spool-data/hook-spool/"*.json
curl() {
    cat >/dev/null
    printf '429'
    return 0
}
printf '%s' '{"e":"saturated"}' \
    | ai_memory_post_hook "http://127.0.0.1:49374/hook?event=post-tool-use&agent=cursor" >/dev/null 2>&1
assert_eq "post_hook spools on 429 saturation" "1" \
    "$(ls "$TMP/spool-data/hook-spool/"*.json 2>/dev/null | wc -l | tr -d ' ')"

rm -f "$TMP/spool-data/hook-spool/"*.json
curl() {
    cat >/dev/null
    printf '400'
    return 0
}
printf '%s' '{"e":"bad-request"}' \
    | ai_memory_post_hook "http://127.0.0.1:49374/hook?event=post-tool-use&agent=cursor" >/dev/null 2>&1
assert_eq "post_hook drops terminal 400 refusal" "0" \
    "$(ls "$TMP/spool-data/hook-spool/"*.json 2>/dev/null | wc -l | tr -d ' ')"

# A 429 saturation response during drain must keep the entry queued rather than retiring it.
rm -f "$TMP/spool-data/hook-spool/"*.json
ai_memory_spool_event "http://127.0.0.1:49374/hook?event=stop&agent=cursor" '{"e":"drain-saturated"}'
curl() {
    cat >/dev/null
    printf '429'
    return 0
}
ai_memory_drain_spool 64 >/dev/null 2>&1
assert_eq "drain keeps entry queued on 429 saturation" "1" \
    "$(ls "$TMP/spool-data/hook-spool/"*.json 2>/dev/null | wc -l | tr -d ' ')"
unset -f curl

# Native OIDC entries carry no inline token: only the native drain can resolve
# auth.json. Script drains must leave them byte-identical and continue with
# entries they can deliver, even if an anonymous POST would return 200.
for OIDC_STATUS in 200 401; do
    AI_MEMORY_DATA_DIR="$TMP/oidc-drain-$OIDC_STATUS"
    export AI_MEMORY_DATA_DIR
    OIDC_DIR="$AI_MEMORY_DATA_DIR/hook-spool"
    mkdir -p "$OIDC_DIR"
    OIDC_ENTRY="$OIDC_DIR/0000000000000-1-0000000000000000.json"
    OIDC_CREATED=$(ai_memory_now_ms)
    printf '{"url":"http://127.0.0.1:49374/hook?event=oidc","body":"{\\"e\\":\\"native-oidc\\"}","created_ms":%s,"auth_mode":"oidc","attempts":0}' "$OIDC_CREATED" >"$OIDC_ENTRY"
    cp "$OIDC_ENTRY" "$AI_MEMORY_DATA_DIR/expected.json"
    OIDC_LOG="$AI_MEMORY_DATA_DIR/requests.log"
    : >"$OIDC_LOG"
    curl() {
        _oidc_url=''
        while [ "$#" -gt 0 ]; do
            case "$1" in http://*) _oidc_url="$1" ;; esac
            shift
        done
        cat >/dev/null
        printf '%s\n' "$_oidc_url" >>"$OIDC_LOG"
        case "$_oidc_url" in
            *event=oidc) printf '%s' "$OIDC_STATUS" ;;
            *) printf '200' ;;
        esac
    }
    AI_MEMORY_AUTH_TOKEN=static-probe
    export AI_MEMORY_AUTH_TOKEN
    ai_memory_spool_event 'http://127.0.0.1:49374/hook?event=static' '{"auth_mode":"oidc","e":"static"}'
    unset AI_MEMORY_AUTH_TOKEN
    ai_memory_spool_event 'http://127.0.0.1:49374/hook?event=none' '{"auth_mode":"oidc","e":"anonymous"}'
    printf '{"url":"http://127.0.0.1:49374/hook?event=legacy","body":"{\\"auth_mode\\":\\"oidc\\"}","created_ms":%s,"attempts":0}' "$OIDC_CREATED" >"$OIDC_DIR/9999999999999-1-0000000000000000.json"
    ai_memory_drain_spool 64 >/dev/null 2>&1
    assert_eq "OIDC drain ($OIDC_STATUS): native entry is untouched" yes \
        "$(cmp -s "$OIDC_ENTRY" "$AI_MEMORY_DATA_DIR/expected.json" && printf yes || printf no)"
    assert_eq "OIDC drain ($OIDC_STATUS): native entry is never posted" 0 \
        "$(grep -c 'event=oidc$' "$OIDC_LOG" || true)"
    for OIDC_CONTROL in static none legacy; do
        assert_eq "OIDC drain ($OIDC_STATUS): $OIDC_CONTROL control delivers" 1 \
            "$(grep -Ec "event=$OIDC_CONTROL(&|\$)" "$OIDC_LOG" || true)"
    done
    assert_eq "OIDC drain ($OIDC_STATUS): only the native entry stays queued" 1 \
        "$(find "$OIDC_DIR" -name '*.json' | wc -l | tr -d ' ')"
    unset -f curl
done

unset AI_MEMORY_DATA_DIR

# --- PowerShell bundle spool parity (static) ---------------------------
# The PS lib shares this offline-spool contract (same <data>/hook-spool
# dir, same entry writer, same dispatch as `ai_memory_post_hook`: 2xx kicks
# a detached drain, a terminal 4xx is dropped, everything undeliverable is
# spooled), so a Windows script install loses no events during a server
# outage either (#580 parity). Static first — no pwsh needed — then a
# behavioral probe where pwsh exists.
PS_LIB="$(dirname "$0")/../../hooks/lib/ai-memory-hook.ps1"
PS_SPOOL_STATIC=$(grep -q 'function Write-AiMemorySpoolEvent' "$PS_LIB" \
    && grep -q 'function Invoke-AiMemoryDrainSpool' "$PS_LIB" \
    && grep -q 'function Invoke-AiMemoryKickDrain' "$PS_LIB" \
    && grep -Fq '"hook-spool"' "$PS_LIB" \
    && grep -Fq '"{0:D13}-{1}-{2:x16}.json"' "$PS_LIB" \
    && grep -Fq '"auth_mode"' "$PS_LIB" \
    && grep -Fq 'Write-AiMemorySpoolEvent -Url' "$PS_LIB" \
    && grep -Fq 'Invoke-AiMemoryKickDrain' "$PS_LIB" \
    && grep -Fq 'if ($Status -lt 400 -or $Status -ge 500 -or $Status -eq 408 -or $Status -eq 425 -or $Status -eq 429) {' "$PS_LIB" \
    && grep -Fq 'if ($code -eq 408 -or $code -eq 425 -or $code -eq 429) {' "$PS_LIB" \
    && grep -Fq -- '--ai-memory-drain-spool' "$PS_LIB" \
    && grep -Fq '$script:AiMemoryLibFile = $PSCommandPath' "$PS_LIB" \
    && grep -Fq 'RedirectStandardOutput' "$PS_LIB" \
    && printf ok || printf bad)
assert_eq "powershell bundle spools undelivered events (static)" "ok" "$PS_SPOOL_STATIC"
# The ingest key must ride the initial POST too, or an ambiguous delivery
# and its spooled replay could double-ingest (the reason the shell bundle
# mints `ai_memory_ingest_key` before the first POST).
PS_KEY_STATIC=$(grep -Fq '&ingest_key=ps$(' "$PS_LIB" \
    && printf ok || printf bad)
assert_eq "powershell POST and spool replay share an ingest key (static)" "ok" "$PS_KEY_STATIC"

if command -v pwsh >/dev/null 2>&1; then
    PS_SPOOL_OUT=$(pwsh -NoProfile -File "$(dirname "$0")/test_spool_ps.ps1" "$(host_path "$PS_LIB")" 2>&1) \
        && PASS=$((PASS + $(printf '%s\n' "$PS_SPOOL_OUT" | sed -n 's/.*checks=\([0-9]*\).*/\1/p') )) \
        || { FAIL=$((FAIL + 1)); printf '  FAIL powershell spool behavioral probe\n%s\n' "$PS_SPOOL_OUT"; }
else
    printf '  skip powershell spool behavioral probe (pwsh unavailable)\n'
fi

# --- Windows wrapper volume-token hand-off (boundary 10m) --------------
# The wrapper copies the volume's root bearer to a host file so the native
# host commands can authenticate. scripts/check-native-packaging.sh asserts
# the POSIX wrapper's copy is mode 600 and never in argv; this asserts the
# Windows wrapper's copy is owner-only, so a read grant inherited from above
# the data dir (a sandbox group on %LOCALAPPDATA%) does not reach a bearer
# that spooled hook entries then carry. Static first — no pwsh needed — then
# a behavioral probe where pwsh exists.
PS_WRAPPER="$(dirname "$0")/../../bin/ai-memory.ps1"
PS_TOKEN_STATIC=$(grep -Fq 'function Set-AiMemoryOwnerOnlyAcl' "$PS_WRAPPER" \
    && grep -Fq '/inheritance:r /grant:r' "$PS_WRAPPER" \
    && grep -Fq '$Mode = if ($Directory) { "700" } else { "600" }' "$PS_WRAPPER" \
    && grep -Fq '[IO.FileShare]::None' "$PS_WRAPPER" \
    && grep -Fq 'Set-AiMemoryOwnerOnlyAcl -Path $Temporary -Directory $false' "$PS_WRAPPER" \
    && grep -Fq 'Set-AiMemoryOwnerOnlyAcl -Path $StageDir -Directory $true' "$PS_WRAPPER" \
    && printf ok || printf bad)
assert_eq "windows wrapper restricts its token copy to the owner (static)" "ok" "$PS_TOKEN_STATIC"

if command -v pwsh >/dev/null 2>&1; then
    PS_WRAPPER_OUT=$(pwsh -NoProfile -File "$(dirname "$0")/test_wrapper_token_ps.ps1" "$(host_path "$PS_WRAPPER")" 2>&1) \
        && PASS=$((PASS + $(printf '%s\n' "$PS_WRAPPER_OUT" | sed -n 's/.*checks=\([0-9]*\).*/\1/p' | head -1))) \
        || { FAIL=$((FAIL + 1)); printf '  FAIL windows wrapper token behavioral probe\n%s\n' "$PS_WRAPPER_OUT"; }
else
    printf '  skip windows wrapper token behavioral probe (pwsh unavailable)\n'
fi

# --- external capture ownership (AI_MEMORY_CAPTURE_OWNER) -------------
# A wrapper, extension or managed launcher that already produces this
# session's capture events announces itself with AI_MEMORY_CAPTURE_OWNER.
# The bundle must then stop PRODUCING events (no POST, no spool entry, no
# piggyback drain) while still DELIVERING: the synchronous handoff GET keeps
# working, a backlog already on disk stays put, and an explicit drain still
# ships it. Every case below runs the real `ai_memory_post_hook` /
# `ai_memory_get_handoff` / `ai_memory_drain_spool` path with curl stubbed,
# so what is asserted is what the shipped functions do.

# Stub curl: log method + URL, answer 200 to a POST and a body to a GET.
# Only `--data-binary @-` reads the body from stdin. Consuming it for every
# POST would block on an inherited terminal stdin the moment a caller passes
# `@file` or an inline body, which the real curl never touches.
curl() {
    _tm=GET
    _tu=""
    _tdata=""
    _twrite=no
    case "$*" in *'\n%{http_code}'*) _twrite=yes ;; esac
    while [ "$#" -gt 0 ]; do
        case "$1" in
            -X) shift; [ "$#" -gt 0 ] || break; _tm="$1" ;;
            --data-binary) shift; [ "$#" -gt 0 ] || break; _tdata="$1" ;;
            --data-binary=*) _tdata="${1#--data-binary=}" ;;
            http://* | https://*) _tu="$1" ;;
        esac
        shift
    done
    if [ "$_tdata" = "@-" ]; then
        cat >/dev/null
    fi
    if [ "$_tm" = POST ]; then
        printf 'POST %s\n' "$_tu" >>"$CURL_LOG"
        printf '200'
    else
        printf 'GET %s\n' "$_tu" >>"$CURL_LOG"
        printf 'HANDOFF BODY'
        case "$_twrite" in yes) printf '\n200' ;; esac
    fi
    return 0
}

# Each case gets its own data dir, so the spool and the curl log start empty
# without anything having to be cleared between cases.
owner_case() {
    AI_MEMORY_DATA_DIR="$TMP/owner-$1"
    export AI_MEMORY_DATA_DIR
    mkdir -p "$AI_MEMORY_DATA_DIR"
    CURL_LOG="$AI_MEMORY_DATA_DIR/curl.log"
    touch "$CURL_LOG"
}
owner_requests() { awk 'END { print NR + 0 }' "$CURL_LOG"; }
owner_posts()    { awk '/^POST /{ n++ } END { print n + 0 }' "$CURL_LOG"; }
owner_spooled()  { ls "$AI_MEMORY_DATA_DIR/hook-spool/"*.json 2>/dev/null | wc -l | tr -d ' '; }

# 1. Owner set: an event produced now is dropped whole, and the backlog that
#    was already queued is neither extended nor drained behind it.
owner_case suppressed
ai_memory_spool_event "http://127.0.0.1:1/hook?event=stop&agent=cursor" '{"e":"backlog"}'
BACKLOG=$(owner_spooled)
assert_eq "owner: backlog is queued before the gate" "1" "$BACKLOG"
AI_MEMORY_CAPTURE_OWNER="external-runner"
export AI_MEMORY_CAPTURE_OWNER
printf '%s' '{"e":"owned"}' \
    | ai_memory_post_hook "http://127.0.0.1:49374/hook?event=post-tool-use&agent=cursor" >/dev/null 2>&1
assert_eq "owner: post_hook sends nothing" "0" "$(owner_requests)"
assert_eq "owner: post_hook spools nothing and drains nothing" "$BACKLOG" "$(owner_spooled)"

# 2. Delivery is untouched: the handoff GET still runs and still returns, but
#    it OFFERS the baton (claim=0) rather than consuming a handoff the owner's
#    own interactive session left open (#2148).
HANDOFF=$(set +e; ai_memory_get_handoff "http://127.0.0.1:49374/handoff?agent=cursor&cwd=%2Fwork")
assert_eq "owner: handoff GET still delivered" "HANDOFF BODY" "$HANDOFF"
assert_eq "owner: the GET is the only request" "1" "$(owner_requests)"
assert_eq "owner: still no POST"               "0" "$(owner_posts)"
assert_eq "owner: the handoff GET offers the baton (claim=0)" "1" \
    "$(awk '/^GET .*\/handoff\?.*claim=0/{n++} END{print n+0}' "$CURL_LOG")"

# A provider-owned SessionStart has no context recipient. Even an offer-only
# GET would register the temporary project on the server.
HANDOFF=$(AI_MEMORY_INTERNAL_PROVIDER=cursor ai_memory_get_start_handoff '{}' "http://127.0.0.1:49374/handoff?agent=cursor&cwd=%2Fwork")
assert_eq "internal provider: no context is delivered" "" "$HANDOFF"
assert_eq "internal provider: no additional GET" "1" "$(owner_requests)"

# 2b. Claim control: with no owner the same handoff GET claims (no claim=0).
unset AI_MEMORY_CAPTURE_OWNER
owner_case internal_provider_only
printf '%s' '{"e":"provider-only"}' \
    | AI_MEMORY_INTERNAL_PROVIDER=cursor ai_memory_post_hook "http://127.0.0.1:49374/hook?event=post-tool-use&agent=cursor" >/dev/null 2>&1
assert_eq "internal provider without owner: post_hook sends nothing" "0" "$(owner_requests)"
assert_eq "internal provider without owner: post_hook spools nothing" "0" "$(owner_spooled)"

owner_case claim_control
HANDOFF=$(set +e; ai_memory_get_handoff "http://127.0.0.1:49374/handoff?agent=cursor&cwd=%2Fwork")
assert_eq "no owner: handoff GET still delivered" "HANDOFF BODY" "$HANDOFF"
assert_eq "no owner: the handoff GET claims (no claim=0)" "0" \
    "$(awk '/claim=0/{n++} END{print n+0}' "$CURL_LOG")"

# 3. Standalone control: with no owner the same call POSTs as before.
owner_case control
printf '%s' '{"e":"control"}' \
    | ai_memory_post_hook "http://127.0.0.1:49374/hook?event=post-tool-use&agent=cursor" >/dev/null 2>&1
assert_eq "no owner: post_hook POSTs" "1" "$(owner_posts)"

# 4. An exported-but-blank variable must not disable capture: empty and
#    whitespace-only keep the default behaviour.
AI_MEMORY_CAPTURE_OWNER=""
export AI_MEMORY_CAPTURE_OWNER
owner_case empty
printf '%s' '{"e":"empty"}' \
    | ai_memory_post_hook "http://127.0.0.1:49374/hook?event=post-tool-use&agent=cursor" >/dev/null 2>&1
assert_eq "empty owner: post_hook POSTs" "1" "$(owner_posts)"

AI_MEMORY_CAPTURE_OWNER=$(printf ' \t ')
export AI_MEMORY_CAPTURE_OWNER
owner_case whitespace
printf '%s' '{"e":"blank"}' \
    | ai_memory_post_hook "http://127.0.0.1:49374/hook?event=post-tool-use&agent=cursor" >/dev/null 2>&1
assert_eq "whitespace owner: post_hook POSTs" "1" "$(owner_posts)"

# 5. An EXPLICIT drain is delivery, not production: it must still ship a
#    queued event while the owner is set, and retire it on a 2xx.
unset AI_MEMORY_CAPTURE_OWNER
owner_case drain
ai_memory_spool_event "http://127.0.0.1:49374/hook?event=stop&agent=cursor" '{"e":"pending"}'
AI_MEMORY_CAPTURE_OWNER="external-runner"
export AI_MEMORY_CAPTURE_OWNER
ai_memory_drain_spool 64 >/dev/null 2>&1
assert_eq "owner: explicit drain still delivers the backlog" "1" "$(owner_posts)"
assert_eq "owner: delivered entry is retired"                "0" "$(owner_spooled)"

unset -f curl
unset AI_MEMORY_CAPTURE_OWNER
unset AI_MEMORY_DATA_DIR

# --- grok post-tool-use.sh: shipped shell handoff path -----------------
# The native router (`commands/hook.rs`) and this script implement the same
# contract: one destructive `GET /handoff` per Grok session on the first
# PostToolUse, wrapped as PostToolUse additionalContext; child-session
# payloads never fetch (the GET would burn the parent's baton). A PATH curl
# shim runs the real shipped script, so what is asserted is what ships.
GROK_HOOK="$(dirname "$0")/../../hooks/grok/post-tool-use.sh"
mkdir -p "$TMP/bin"
cat >"$TMP/bin/curl" <<'EOF'
#!/bin/sh
# Fake curl: log "METHOD URL"; answer 200 to a POST, HANDOFF BODY to a GET.
_gm=GET
_gu=""
_gw=no
case "$*" in *'\n%{http_code}'*) _gw=yes ;; esac
while [ $# -gt 0 ]; do
    case "$1" in
        -X) shift; [ $# -gt 0 ] || break; _gm=$1 ;;
        http://* | https://*) _gu=$1 ;;
    esac
    shift
done
printf '%s %s\n' "$_gm" "$_gu" >>"$GROK_LOG"
if [ "$_gm" = POST ]; then printf '200'; else printf 'HANDOFF BODY'; fi
if [ "$_gm" = GET ] && [ "$_gw" = yes ]; then printf '\n200'; fi
EOF
chmod +x "$TMP/bin/curl"
PATH="$TMP/bin:$PATH"
export PATH

grok_case() {
    GROK_CASE_DIR="$TMP/grok-$1"
    mkdir -p "$GROK_CASE_DIR/data"
    AI_MEMORY_DATA_DIR="$GROK_CASE_DIR/data"
    export AI_MEMORY_DATA_DIR
    GROK_LOG="$GROK_CASE_DIR/curl.log"
    : >"$GROK_LOG"
    export GROK_LOG
}
grok_gets() { awk '/^GET /{ n++ } END { print n + 0 }' "$GROK_LOG"; }
grok_run() {
    printf '%s' "$1" | sh "$(dirname "$0")/../../hooks/grok/post-tool-use.sh" 2>/dev/null
}
grok_payload() {
    printf '{"session_id":"%s","cwd":"%s","tool_name":"read_file"}' "$1" "$GROK_CASE_DIR"
}

# 1. First PostToolUse of a session: fetches once and wraps as additionalContext.
grok_case first
OUT=$(grok_run "$(grok_payload g-sess)")
case "$OUT" in
    *'"hookSpecificOutput"'*'"PostToolUse"'*'"additionalContext":"HANDOFF BODY"'*)
        PASS=$((PASS + 1)); printf '  ok  %s\n' "grok: first post-tool-use wraps the handoff" ;;
    *) FAIL=$((FAIL + 1)); printf '  FAIL grok: first post-tool-use wraps the handoff\n    got =%s\n' "$OUT" ;;
esac
assert_eq "grok: first post-tool-use GETs the handoff with session id" "1" "$(grok_gets)"
[ -f "$AI_MEMORY_DATA_DIR/briefed/post-g-sess" ] && PASS=$((PASS + 1)) || {
    FAIL=$((FAIL + 1)); printf '  FAIL grok: shown marker post-g-sess missing\n'
}

# 2. Second call in the same session: `{}`, no second (destructive) GET.
OUT=$(grok_run "$(grok_payload g-sess)")
assert_eq "grok: second post-tool-use prints empty object" "{}" "$OUT"
assert_eq "grok: second call does not re-fetch the handoff" "1" "$(grok_gets)"

# 3. Subagent payloads never fetch — every key the native router knows.
grok_child_payload() {
    printf '{"session_id":"child","cwd":"%s","tool_name":"read_file","%s":"planner-a"}' \
        "$GROK_CASE_DIR" "$1"
}
for key in subagentType subagent_type agent_type agent_id parentSessionId; do
    grok_case "child-$key"
    OUT=$(grok_run "$(grok_child_payload "$key")")
    assert_eq "grok: $key payload does not fetch the handoff" "{}" "$OUT"
    assert_eq "grok: $key payload sent zero GETs" "0" "$(grok_gets)"
done

# 3b. A marker key nested in a tool's arguments or result is data, not a
# claim about the session: a root payload like this still fetches.
grok_case nested-marker
NESTED='{"session_id":"g-nested","cwd":"'"$GROK_CASE_DIR"'","tool_name":"bash","tool_input":{"timeout":30,"agent_id":"planner-a"}}'
OUT=$(grok_run "$NESTED")
case "$OUT" in
    *'"additionalContext":"HANDOFF BODY"'*)
        PASS=$((PASS + 1))
        printf '  ok  %s\n' "grok: a marker nested in tool input still fetches" ;;
    *)
        FAIL=$((FAIL + 1))
        printf '  FAIL grok: a marker nested in tool input still fetches\n    got =%s\n' "$OUT" ;;
esac
assert_eq "grok: nested marker payload GETs the handoff once" "1" "$(grok_gets)"

# 3c. A blank top-level marker is not a child session either — parity with
# `payload_is_subagent`, which requires a non-empty string.
grok_case blank-marker
BLANK='{"session_id":"g-blank","cwd":"'"$GROK_CASE_DIR"'","tool_name":"read_file","agent_id":"   "}'
OUT=$(grok_run "$BLANK")
case "$OUT" in
    *'"additionalContext":"HANDOFF BODY"'*)
        PASS=$((PASS + 1))
        printf '  ok  %s\n' "grok: a blank marker value still fetches" ;;
    *)
        FAIL=$((FAIL + 1))
        printf '  FAIL grok: a blank marker value still fetches\n    got =%s\n' "$OUT" ;;
esac
assert_eq "grok: blank marker payload GETs the handoff once" "1" "$(grok_gets)"

unset AI_MEMORY_DATA_DIR GROK_LOG
PATH=${PATH#"$TMP/bin:"}
export PATH

# --- gemini-cli bundle: @ files and the reply never leave the script ---
# Gemini CLI appends every @-referenced file to the prompt BeforeAgent and
# AfterAgent carry, and AfterAgent adds the model's reply as prompt_response.
# The fallback cannot cut either out of the JSON, so it drops such an event
# before posting or spooling it. The shipped scripts run through a PATH curl
# shim that logs every request and answers 503, so an event the script does
# not drop is both attempted and spooled.
mkdir -p "$TMP/gemini-bin"
cat >"$TMP/gemini-bin/curl" <<'EOF'
#!/bin/sh
_gm=GET
_gu=""
_gdata=""
while [ $# -gt 0 ]; do
    case "$1" in
        -X) shift; [ $# -gt 0 ] || break; _gm=$1 ;;
        --data-binary) shift; [ $# -gt 0 ] || break; _gdata=$1 ;;
        http://* | https://*) _gu=$1 ;;
    esac
    shift
done
[ "$_gdata" = "@-" ] && cat >/dev/null
printf '%s %s\n' "$_gm" "$_gu" >>"$GEMINI_LOG"
printf '503'
EOF
chmod +x "$TMP/gemini-bin/curl"
PATH="$TMP/gemini-bin:$PATH"
export PATH
gemini_case() {
    GEMINI_CASE_DIR="$TMP/gemini-$1"
    mkdir -p "$GEMINI_CASE_DIR/data"
    AI_MEMORY_DATA_DIR="$GEMINI_CASE_DIR/data"
    export AI_MEMORY_DATA_DIR
    GEMINI_LOG="$GEMINI_CASE_DIR/curl.log"
    : >"$GEMINI_LOG"
    export GEMINI_LOG
}
gemini_posts() { grep -c "^POST .*event=$1&" "$GEMINI_LOG"; }
gemini_spooled() { find "$AI_MEMORY_DATA_DIR" -name '*.json' -path '*hook-spool*' | wc -l | tr -d ' '; }
gemini_run() {
    printf '%s' "$2" | sh "$(dirname "$0")/../../hooks/gemini-cli/$1.sh" 2>/dev/null
}

gemini_case prompt
gemini_run user-prompt-submit "{\"session_id\":\"g1\",\"cwd\":\"$GEMINI_CASE_DIR\",\"hook_event_name\":\"BeforeAgent\",\"prompt\":\"Refactor the auth middleware\"}"
assert_eq "gemini: a plain prompt is posted" "1" "$(gemini_posts user-prompt)"

gemini_case at-files
gemini_run user-prompt-submit "{\"session_id\":\"g1\",\"cwd\":\"$GEMINI_CASE_DIR\",\"hook_event_name\":\"BeforeAgent\",\"prompt\":\"explain @.env\\n--- Content from referenced files ---\\nAPI_KEY=secret\\n--- End of content ---\"}"
assert_eq "gemini: a prompt carrying @ files is not posted" "0" "$(gemini_posts user-prompt)"
assert_eq "gemini: a prompt carrying @ files is not spooled" "0" "$(gemini_spooled)"

gemini_case stop
gemini_run stop "{\"session_id\":\"g1\",\"cwd\":\"$GEMINI_CASE_DIR\",\"hook_event_name\":\"AfterAgent\",\"prompt\":\"x\",\"stop_hook_active\":false}"
assert_eq "gemini: a Stop without the reply is posted" "1" "$(gemini_posts stop)"

gemini_case reply
gemini_run stop "{\"session_id\":\"g1\",\"cwd\":\"$GEMINI_CASE_DIR\",\"hook_event_name\":\"AfterAgent\",\"prompt\":\"x\",\"prompt_response\":\"the reply\",\"stop_hook_active\":false}"
assert_eq "gemini: a Stop carrying the reply is not posted" "0" "$(gemini_posts stop)"
assert_eq "gemini: a Stop carrying the reply is not spooled" "0" "$(gemini_spooled)"

# The PowerShell lib drops the same two events (static, no pwsh needed).
GEMINI_PS_STATIC=$(grep -Fq '$Agent -eq "gemini-cli" -and $Event -eq "user-prompt" -and $Payload' "$PS_LIB" \
    && grep -Fq "Contains('--- Content from referenced files ---')" "$PS_LIB" \
    && grep -Fq '$Agent -eq "gemini-cli" -and $Event -eq "stop" -and $Payload' "$PS_LIB" \
    && grep -Fq "Contains('\"prompt_response\"')" "$PS_LIB" \
    && printf ok || printf bad)
assert_eq "gemini: the powershell bundle drops the same events (static)" "ok" "$GEMINI_PS_STATIC"

unset AI_MEMORY_DATA_DIR GEMINI_LOG
PATH=${PATH#"$TMP/gemini-bin:"}
export PATH

# --- session-start bundles that must never fetch a handoff (#998) ------
# grok, kimi-code and pool each document in their own session-start.sh why
# SessionStart must not call /handoff at all: Grok and Kimi discard its
# stdout, and Pool's own comment says fetching there would be destructive
# and silently lose an undelivered handoff. #1001 (the real [briefing]
# delivery fix for #998) only touches the eight session-start bundles that
# DO fetch a handoff; these three are deliberately not among them, and a
# regression here would silently burn a single-use handoff with nothing to
# show for it on the harness side. A PATH curl shim runs the real shipped
# scripts, so what is asserted is what ships.
mkdir -p "$TMP/bin"
cat >"$TMP/bin/curl" <<'EOF'
#!/bin/sh
printf '%s\n' "$*" >>"$SSTART_LOG"
exit 0
EOF
chmod +x "$TMP/bin/curl"
PATH="$TMP/bin:$PATH"
export PATH

for bundle in grok kimi-code pool; do
    SSTART_LOG="$TMP/session-start-$bundle.log"
    : >"$SSTART_LOG"
    export SSTART_LOG
    printf '{"cwd":"%s","session_id":"sstart-%s"}' "$TMP" "$bundle" \
        | sh "$(dirname "$0")/../../hooks/$bundle/session-start.sh" >/dev/null 2>&1
    assert_eq "$bundle: session-start posts the capture event" "1" \
        "$(wc -l <"$SSTART_LOG" | tr -d ' ')"
    assert_eq "$bundle: session-start never fetches a handoff" "0" \
        "$(grep -c '/handoff' "$SSTART_LOG")"
done

unset SSTART_LOG
PATH=${PATH#"$TMP/bin:"}
export PATH

# --- grok PowerShell bundle parity -------------------------------------
# The PS lib is the documented fallback when the native binary is absent.
# Static parity first (no pwsh needed): the child-session key set must
# match the native router's five keys, and the per-process `$PID` fallback
# key must never come back (it breaks the once-per-session gate).
PS_LIB="$(dirname "$0")/../../hooks/lib/ai-memory-hook.ps1"
for key in subagentType subagent_type agent_type agent_id parentSessionId; do
    if grep -q "\"$key\"" "$PS_LIB"; then
        PASS=$((PASS + 1))
    else
        FAIL=$((FAIL + 1))
        printf '  FAIL grok ps: child key %s missing from the subagent gate\n' "$key"
    fi
done
if grep -q 'grok-post-\$PID' "$PS_LIB"; then
    FAIL=$((FAIL + 1)); printf '  FAIL grok ps: per-process $PID shown-key fallback is back\n'
else
    PASS=$((PASS + 1)); printf '  ok  grok ps: shown-key fallback is stable, not per-process\n'
fi

# Behavioral probe: pure functions only, so a pwsh run adds real evidence
# where pwsh exists (Windows CI / dev boxes) and skips elsewhere (same
# posture as the Node-required runtime evidence in render_shared.rs).
if command -v pwsh >/dev/null 2>&1; then
    PS_OUT=$(pwsh -NoProfile -File "$(dirname "$0")/test_grok_ps.ps1" "$PS_LIB" 2>&1) \
        && PASS=$((PASS + $(printf '%s\n' "$PS_OUT" | sed -n 's/.*checks=\([0-9]*\).*/\1/p') )) \
        || { FAIL=$((FAIL + 1)); printf '  FAIL grok ps behavioral probe\n%s\n' "$PS_OUT"; }
    PS_OUT=$(pwsh -NoProfile -File "$(dirname "$0")/test_cwd_ps.ps1" "$PS_LIB" 2>&1) \
        && PASS=$((PASS + $(printf '%s\n' "$PS_OUT" | sed -n 's/.*checks=\([0-9]*\).*/\1/p') )) \
        || { FAIL=$((FAIL + 1)); printf '  FAIL cwd ps behavioral probe\n%s\n' "$PS_OUT"; }
else
    printf '  skip grok ps behavioral probe (pwsh unavailable)\n'
fi

# --- server profiles (#992) --------------------------------------------
# Script hooks cannot route a `server` profile, so a routed repository must
# reach neither the install-default server nor the spool.
mkdir -p "$TMP/routed/sub" "$TMP/routed-bom" "$TMP/server-only/inner"
printf 'workspace = "team-b"\nserver = "team-b"\n' >"$TMP/routed/.ai-memory.toml"
printf 'workspace = "sub"\n' >"$TMP/routed/sub/.ai-memory.toml"
printf '\357\273\277server = team-b\n' >"$TMP/routed-bom/.ai-memory.toml"
printf 'workspace = "outer"\n' >"$TMP/server-only/.ai-memory.toml"
printf 'server = "team-b"\n' >"$TMP/server-only/inner/.ai-memory.toml"

assert_eq "routed marker: marker_qs carries only the routed flag" \
    "&server_routed=1" "$(ai_memory_marker_qs "$TMP/routed")"
assert_eq "routed marker is inherited past a nested workspace-only marker" \
    "&server_routed=1" "$(ai_memory_marker_qs "$TMP/routed/sub")"
assert_eq "a BOM cannot hide the server key" \
    "&server_routed=1" "$(ai_memory_marker_qs "$TMP/routed-bom")"
assert_eq "a server-only marker is a settings boundary" \
    "$TMP/server-only/inner/.ai-memory.toml" \
    "$(ai_memory_find_settings_marker "$TMP/server-only/inner")"
assert_eq "an unrouted repository is unchanged" \
    "&cwd=$(ai_memory_url_encode "$TMP/scope/inner")&profile_contribute=1&profile_consume=1&extra_scopes=" \
    "$(ai_memory_marker_qs "$TMP/scope/inner")"

AI_MEMORY_DATA_DIR="$TMP/routed-data"
export AI_MEMORY_DATA_DIR
CURL_CALLED="$TMP/curl-called"
rm -f "$CURL_CALLED"
curl() {
    : >"$CURL_CALLED"
    cat >/dev/null
    return 7
}
printf '%s' '{"e":"routed"}' \
    | ai_memory_post_hook "http://127.0.0.1:1/hook?event=user-prompt&agent=cursor$(ai_memory_marker_qs "$TMP/routed")" \
    >/dev/null 2>&1
ROUTED_HANDOFF=$(ai_memory_get_handoff "http://127.0.0.1:1/handoff?agent=cursor$(ai_memory_marker_qs "$TMP/routed")")
unset -f curl
assert_eq "a routed post and handoff never call curl" "no" \
    "$([ -e "$CURL_CALLED" ] && echo yes || echo no)"
assert_eq "a routed post is not spooled" "0" \
    "$(ls "$TMP/routed-data/hook-spool/"*.json 2>/dev/null | wc -l | tr -d ' ')"
assert_eq "a routed handoff fetch prints nothing" "" "$ROUTED_HANDOFF"
unset AI_MEMORY_DATA_DIR

# --- session-start bundles forward the [briefing] opt-in -----------------
# docs/marker-file.md: when the marker opts in, the handoff GET carries
# `briefing` and `briefing_budget`, as the native hook's does. The bundles are
# discovered from their scripts, so a new bundle that fetches the handoff at
# session start is held to the same contract without editing this test.
BRIEF_REPO="$TMP/brief-on"
PLAIN_REPO="$TMP/brief-off"
mkdir -p "$BRIEF_REPO" "$PLAIN_REPO"
printf '[briefing]\ninject_on_session_start = true\nmax_chars = 6000\n' >"$BRIEF_REPO/.ai-memory.toml"
printf '[briefing]\ninject_on_session_start = false\nmax_chars = 6000\n' >"$PLAIN_REPO/.ai-memory.toml"

# Runs script "$1" from repository "$2" with a fresh state dir and prints the
# handoff GET it sent. The payload carries every cwd and session field the
# bundles read, plus Antigravity's first-invocation marker.
briefing_handoff_get() {
    rm -rf "$TMP/brief-data" "$FAKE_CURL_LOG"
    printf '{"cwd":"%s","workspacePaths":["%s"],"invocationNum":0,"session_id":"brief-s","conversationId":"brief-s","prompt":"continue","tool_name":"read_file","tool_input":{}}' "$2" "$2" \
        | PATH="$FAKE_CURL_BIN:$PATH" AI_MEMORY_CURL_LOG="$FAKE_CURL_LOG" \
            AI_MEMORY_DATA_DIR="$TMP/brief-data" AI_MEMORY_HOOK_URL='http://memory.test' \
            sh "$1" >/dev/null 2>&1
    grep '/handoff?' "$FAKE_CURL_LOG" 2>/dev/null || true
}

BRIEF_SCRIPTS=0
for script in "$(dirname "$0")"/../../hooks/*/*.sh; do
    grep -Eq 'ai_memory_get_(start_)?handoff "' "$script" || continue
    name="$(basename "$(dirname "$script")")/$(basename "$script")"
    BRIEF_SCRIPTS=$((BRIEF_SCRIPTS + 1))
    GET=$(briefing_handoff_get "$script" "$BRIEF_REPO")
    case "$GET" in
        *'&briefing=true&briefing_budget=6000'*)
            PASS=$((PASS + 1)); printf '  ok  %s\n' "$name: opted-in handoff GET carries the briefing keys" ;;
        *) FAIL=$((FAIL + 1)); printf '  FAIL %s: opted-in handoff GET carries the briefing keys\n    got =%s\n' "$name" "$GET" ;;
    esac
    GET=$(briefing_handoff_get "$script" "$PLAIN_REPO")
    case "$GET" in
        *'/handoff?'*briefing*)
            FAIL=$((FAIL + 1)); printf '  FAIL %s: opted-out handoff GET omits the briefing keys\n    got =%s\n' "$name" "$GET" ;;
        *'/handoff?'*)
            PASS=$((PASS + 1)); printf '  ok  %s\n' "$name: opted-out handoff GET omits the briefing keys" ;;
        *) FAIL=$((FAIL + 1)); printf '  FAIL %s: opted-out session start still fetches the handoff\n    got =%s\n' "$name" "$GET" ;;
    esac
done
# Guards the discovery itself: an empty glob or a renamed helper would
# otherwise pass with nothing checked.
assert_eq "all handoff-fetching scripts were checked for briefing" "13" "$BRIEF_SCRIPTS"

# --- the subagent-start bundle hands the subagent its brief --------------
# `[briefing] inject_on_subagent_start` gives each subagent the
# project brief from the read-only `/brief` route, as the native hook does,
# and never asks `/handoff`, whose fetch claims the parent session's baton.
# Without that opt-in (the session-start one alone included) the bundle
# replies `{}` as it always did.
SUB_CURL_BIN="$TMP/fake-brief-curl-bin"
mkdir -p "$SUB_CURL_BIN"
cat >"$SUB_CURL_BIN/curl" <<'EOF'
#!/bin/sh
printf '%s\n' "$*" >>"$AI_MEMORY_CURL_LOG"
case "$*" in
    *'/brief?'*) printf 'subagent-brief-context' ;;
    *'/handoff?'*) printf 'parent-handoff' ;;
esac
case "$*" in *'\n%{http_code}'*) printf '\n200' ;; esac
EOF
chmod +x "$SUB_CURL_BIN/curl"
SUB_REPO="$TMP/subagent-brief-on"
mkdir -p "$SUB_REPO"
printf '[briefing]\ninject_on_subagent_start = true\nmax_chars = 6000\n' >"$SUB_REPO/.ai-memory.toml"

# Runs the subagent-start.sh bundle from repository "$1" and prints its stdout.
subagent_start_output() {
    rm -rf "$TMP/subagent-data" "$FAKE_CURL_LOG"
    printf '{"cwd":"%s","session_id":"parent-s","hook_event_name":"SubagentStart","agent_id":"agent-1","agent_type":"Explore"}' "$1" \
        | PATH="$SUB_CURL_BIN:$PATH" AI_MEMORY_CURL_LOG="$FAKE_CURL_LOG" \
            AI_MEMORY_DATA_DIR="$TMP/subagent-data" AI_MEMORY_HOOK_URL='http://memory.test' \
            sh "$(dirname "$0")/../../hooks/claude-code/subagent-start.sh" 2>/dev/null
}

assert_eq "the subagent-start bundle injects the opted-in brief" \
    '{"hookSpecificOutput":{"hookEventName":"SubagentStart","additionalContext":"subagent-brief-context"}}' \
    "$(subagent_start_output "$SUB_REPO")"
assert_eq "the subagent brief GET carries the opt-in and the budget" "yes" \
    "$(grep -q '/brief?agent=claude-code&cwd=.*&briefing=true&briefing_budget=6000' "$FAKE_CURL_LOG" && printf 'yes' || printf 'no')"
assert_eq "a subagent start never fetches the handoff" "no" \
    "$(grep -q '/handoff?' "$FAKE_CURL_LOG" && printf 'yes' || printf 'no')"
assert_eq "a subagent start without the subagent opt-in replies {}" "{}" \
    "$(subagent_start_output "$BRIEF_REPO")"
assert_eq "a subagent start without the subagent opt-in asks for no brief" "no" \
    "$(grep -q '/brief?' "$FAKE_CURL_LOG" 2>/dev/null && printf 'yes' || printf 'no')"
# Hook scripts run without `set -e`; this suite's would end the substitution at
# the auth-header lookup's non-zero status.
rm -f "$FAKE_CURL_LOG"
assert_eq "get_brief refuses a URL without cwd" "" \
    "$(set +e; export PATH="$SUB_CURL_BIN:$PATH" AI_MEMORY_CURL_LOG="$FAKE_CURL_LOG"
        ai_memory_get_brief 'http://memory.test/brief?agent=claude-code&briefing=true')"
assert_eq "get_brief fetches a URL with cwd" "subagent-brief-context" \
    "$(set +e; export PATH="$SUB_CURL_BIN:$PATH" AI_MEMORY_CURL_LOG="$FAKE_CURL_LOG"
        ai_memory_get_brief 'http://memory.test/brief?agent=claude-code&cwd=%2Frepo&briefing=true')"

# --- a handoff is never claimed without a project directory -------------
# `GET /handoff` claims the newest open handoff in whatever project the server
# resolves. A payload that names no directory sent no `cwd`, so the server fell
# back to its default or last active project and the hook consumed another
# repository's handoff. Every script that fetches a handoff (session start,
# Kimi's user prompt, Grok's first tool call) is discovered and run twice
# from an unrelated directory: with no directory it must not claim; the
# control, with a directory, claims once and names it. Devin is the one
# bundle with a fallback (DEVIN_PROJECT_DIR, then the hook's own directory),
# so it still claims, naming that directory.
HOOKS_ABS=$(cd "$(dirname "$0")/../../hooks" && pwd)
SCOPE_REPO="$TMP/scope-repo"
SCOPE_ELSEWHERE="$TMP/scope-elsewhere"
mkdir -p "$SCOPE_REPO" "$SCOPE_ELSEWHERE"
SCOPE_RUN=0
# Runs script "$1" with a payload that names directory "$2" (none when empty)
# and prints the handoff GETs it sent. It runs in a command substitution, so
# the caller advances SCOPE_RUN to give every run its own session and state.
scope_handoff_gets() {
    rm -f "$FAKE_CURL_LOG"
    if [ -n "$2" ]; then
        dir_fields=$(printf '"cwd":"%s","workspacePaths":["%s"],' "$2" "$2")
    else
        dir_fields=""
    fi
    printf '{%s"invocationNum":0,"session_id":"scope-%s","conversationId":"scope-%s","prompt":"continue","tool_name":"read_file","tool_input":{}}' \
        "$dir_fields" "$SCOPE_RUN" "$SCOPE_RUN" \
        | (cd "$SCOPE_ELSEWHERE" && unset DEVIN_PROJECT_DIR \
            && PATH="$FAKE_CURL_BIN:$PATH" AI_MEMORY_CURL_LOG="$FAKE_CURL_LOG" \
                AI_MEMORY_DATA_DIR="$TMP/scope-data-$SCOPE_RUN" AI_MEMORY_HOOK_URL='http://memory.test' \
                sh "$1") >/dev/null 2>&1 || true
    grep '/handoff?' "$FAKE_CURL_LOG" 2>/dev/null || true
}
SCOPE_SCRIPTS=0
for script in "$HOOKS_ABS"/*/*.sh; do
    grep -Eq 'ai_memory_get_(start_)?handoff "' "$script" || continue
    name="$(basename "$(dirname "$script")")/$(basename "$script")"
    SCOPE_SCRIPTS=$((SCOPE_SCRIPTS + 1))
    SCOPE_RUN=$((SCOPE_RUN + 1))
    GETS=$(scope_handoff_gets "$script" "")
    case "$name" in
        devin/*)
            case "$GETS" in
                *"cwd=$(ai_memory_url_encode "$SCOPE_ELSEWHERE")"*)
                    PASS=$((PASS + 1)); printf '  ok  %s\n' "$name: no payload directory claims for the hook's own directory" ;;
                *) FAIL=$((FAIL + 1)); printf '  FAIL %s: no payload directory claims for the hook'"'"'s own directory\n    got =%s\n' "$name" "$GETS" ;;
            esac
            ;;
        *)
            assert_eq "$name: no project directory claims no handoff" "" "$GETS"
            ;;
    esac
    SCOPE_RUN=$((SCOPE_RUN + 1))
    GETS=$(scope_handoff_gets "$script" "$SCOPE_REPO")
    case "$GETS" in
        *"cwd=$(ai_memory_url_encode "$SCOPE_REPO")"*)
            PASS=$((PASS + 1)); printf '  ok  %s\n' "$name: a project directory claims, naming it" ;;
        *) FAIL=$((FAIL + 1)); printf '  FAIL %s: a project directory claims, naming it\n    got =%s\n' "$name" "$GETS" ;;
    esac
done
assert_eq "scripts that fetch the handoff were found" "yes" \
    "$([ "$SCOPE_SCRIPTS" -ge 12 ] && printf 'yes' || printf 'no (%s)' "$SCOPE_SCRIPTS")"
assert_eq "get_handoff refuses a URL without cwd" "" \
    "$(PATH="$FAKE_CURL_BIN:$PATH" AI_MEMORY_CURL_LOG="$FAKE_CURL_LOG" \
        ai_memory_get_handoff 'http://memory.test/handoff?agent=cursor&session_id=s')"

# PowerShell: the same rule in Invoke-AiMemoryHook. Run it with
# Invoke-WebRequest shadowed where a PowerShell exists; otherwise pin the guard.
PS_SCOPE_STATIC=$(grep -Fq 'if ($FetchHandoff -and $Cwd) {' hooks/lib/ai-memory-hook.ps1 \
    && printf 'ok' || printf 'missing')
assert_eq "powershell handoff fetch requires a directory (static)" "ok" "$PS_SCOPE_STATIC"
PSH=""
if command -v pwsh >/dev/null 2>&1; then
    PSH=$(command -v pwsh)
elif command -v powershell >/dev/null 2>&1; then
    PSH=$(command -v powershell)
fi
if [ -n "$PSH" ]; then
    PS_LIB=$(host_path "$PWD/hooks/lib/ai-memory-hook.ps1")
    PS_REPO=$(host_path "$SCOPE_REPO")
    ps_scope_gets() {
        rm -f "$TMP/ps-scope.log"
        printf '%s' "$1" | (cd "$SCOPE_ELSEWHERE" && HOME="$TMP" AI_MEMORY_DATA_DIR="$TMP/ps-scope-data-$2" \
            AI_MEMORY_TEST_LOG="$(host_path "$TMP/ps-scope.log")" "$PSH" -NoProfile -ExecutionPolicy Bypass -Command \
            ". '$PS_LIB'; function Invoke-WebRequest { param([switch] \$UseBasicParsing, [switch] \$NoProxy, [int] \$TimeoutSec, [int] \$MaximumRedirection, [string] \$Method = 'Get', [string] \$Uri, \$Headers, [string] \$ContentType, \$Body) Add-Content -LiteralPath \$env:AI_MEMORY_TEST_LOG -Value ('{0} {1}' -f \$Method.ToUpperInvariant(), \$Uri); if (\$Method -eq 'Post') { return \$null }; return [pscustomobject]@{ Content = 'HANDOFF'; StatusCode = 200 } }; Invoke-AiMemoryHook -Event 'session-start' -Agent 'claude-code' -FetchHandoff") >/dev/null 2>&1 || true
        grep '/handoff?' "$TMP/ps-scope.log" 2>/dev/null || true
    }
    assert_eq "powershell: no project directory claims no handoff" "" \
        "$(ps_scope_gets '{"session_id":"ps-scope-1"}' 1)"
    case "$(ps_scope_gets "{\"session_id\":\"ps-scope-2\",\"cwd\":\"$(printf '%s' "$PS_REPO" | sed 's/\\/\\\\/g')\"}" 2)" in
        *'/handoff?'*cwd=*) PASS=$((PASS + 1)); printf '  ok  %s\n' "powershell: a project directory claims" ;;
        *) FAIL=$((FAIL + 1)); printf '  FAIL %s\n' "powershell: a project directory claims" ;;
    esac
fi

# The PowerShell bundle builds every session-start handoff GET in one place.
PS_BRIEF_STATIC=$(grep -Fq 'if ($Event -eq "session-start" -and -not $BriefingOncePerSession) {' hooks/lib/ai-memory-hook.ps1 \
    && awk '/if \(\$Event -eq "session-start" -and -not \$BriefingOncePerSession\)/ {f=1; next}
            f && /Get-AiMemoryBriefingQuery -Cwd \$Cwd/ {ok=1}
            f && /^[[:space:]]*}/ {exit}
            END {exit !ok}' hooks/lib/ai-memory-hook.ps1 \
    && printf 'ok' || printf 'missing')
assert_eq "powershell session-start handoff GET carries the briefing keys" "ok" "$PS_BRIEF_STATIC"

# The PowerShell subagent-start brief, with Invoke-WebRequest shadowed: the
# subagent opt-in reads `/brief`, never `/handoff`, and prints the
# SubagentStart envelope; the session-start opt-in alone asks for nothing.
if [ -n "$PSH" ]; then
    ps_subagent_start() {
        rm -f "$TMP/ps-subagent.log"
        printf '{"session_id":"ps-sub","cwd":"%s","hook_event_name":"SubagentStart","agent_id":"a-1","agent_type":"Explore"}' \
            "$(host_path "$1" | sed 's/\\/\\\\/g')" \
            | (HOME="$TMP" AI_MEMORY_DATA_DIR="$TMP/ps-subagent-data" \
                AI_MEMORY_TEST_LOG="$(host_path "$TMP/ps-subagent.log")" "$PSH" -NoProfile -ExecutionPolicy Bypass -Command \
                ". '$PS_LIB'; function Invoke-WebRequest { param([switch] \$UseBasicParsing, [switch] \$NoProxy, [int] \$TimeoutSec, [int] \$MaximumRedirection, [string] \$Method = 'Get', [string] \$Uri, \$Headers, [string] \$ContentType, \$Body) Add-Content -LiteralPath \$env:AI_MEMORY_TEST_LOG -Value ('{0} {1}' -f \$Method.ToUpperInvariant(), \$Uri); if (\$Method -eq 'Post') { return \$null }; return [pscustomobject]@{ Content = 'SUBAGENT-BRIEF'; StatusCode = 200 } }; Invoke-AiMemoryHook -Event 'subagent-start' -Agent 'claude-code' -SubagentStartBrief") 2>/dev/null
    }
    PS_SUB_OUT=$(ps_subagent_start "$SUB_REPO")
    case "$PS_SUB_OUT" in
        *'"hookEventName":"SubagentStart"'*) case "$PS_SUB_OUT" in
            *'"additionalContext":"SUBAGENT-BRIEF"'*) PS_SUB_ENVELOPE=ok ;;
            *) PS_SUB_ENVELOPE="got: $PS_SUB_OUT" ;;
        esac ;;
        *) PS_SUB_ENVELOPE="got: $PS_SUB_OUT" ;;
    esac
    assert_eq "powershell: a subagent start injects the opted-in brief" "ok" "$PS_SUB_ENVELOPE"
    assert_eq "powershell: the subagent brief GET carries the opt-in" "yes" \
        "$(grep -q 'GET .*/brief?agent=claude-code&cwd=.*&briefing=true&briefing_budget=6000' "$TMP/ps-subagent.log" && printf 'yes' || printf 'no')"
    assert_eq "powershell: a subagent start never fetches the handoff" "no" \
        "$(grep -q '/handoff?' "$TMP/ps-subagent.log" && printf 'yes' || printf 'no')"
    assert_eq "powershell: a subagent start without the subagent opt-in prints nothing" "" \
        "$(ps_subagent_start "$BRIEF_REPO")"
    assert_eq "powershell: a subagent start without the subagent opt-in asks for no brief" "no" \
        "$(grep -q '/brief?' "$TMP/ps-subagent.log" 2>/dev/null && printf 'yes' || printf 'no')"
fi

# --- client marker header on every request ------------------------------
# An unauthenticated server reached through a non-loopback host name refuses
# a handoff fetch without `X-AI-Memory-Client`, which a web page cannot add.
# Every curl branch (env token, header file, no auth) of the GET, the event
# POST and the spool drain must send it. The stub logs one line per request:
# "marked" or "UNMARKED".
curl() {
    _tmk=UNMARKED
    _tdata=""
    while [ "$#" -gt 0 ]; do
        case "$1" in
            -H) shift; [ "$#" -gt 0 ] || break
                [ "$1" = "X-AI-Memory-Client: hook-sh" ] && _tmk=marked ;;
            -X) shift ;;
            --data-binary) shift; [ "$#" -gt 0 ] || break; _tdata="$1" ;;
        esac
        shift
    done
    [ "$_tdata" = "@-" ] && cat >/dev/null
    printf '%s\n' "$_tmk" >>"$MARKER_LOG"
    printf '200'
    return 0
}
AI_MEMORY_DATA_DIR="$TMP/client-marker"
export AI_MEMORY_DATA_DIR
mkdir -p "$AI_MEMORY_DATA_DIR"
MARKER_LOG="$AI_MEMORY_DATA_DIR/marker.log"
: >"$MARKER_LOG"
marker_round() {
    # The hooks call it under `|| true`; without that, `set -e` stops at the
    # missing auth-header file lookup inside it.
    ai_memory_get_handoff "http://127.0.0.1:49374/handoff?agent=cursor&cwd=%2Fwork" >/dev/null 2>&1 || true
    printf '%s' '{"e":"marker"}' \
        | ai_memory_post_hook "http://127.0.0.1:49374/hook?event=stop&agent=cursor" >/dev/null 2>&1
}
marker_round                                   # no auth
(umask 077; printf 'Authorization: Bearer file-token\n' >"$AI_MEMORY_DATA_DIR/auth-header")
marker_round                                   # header file
rm -f "$AI_MEMORY_DATA_DIR/auth-header"
ai_memory_spool_event "http://127.0.0.1:49374/hook?event=stop&agent=cursor" '{"e":"m1"}'
ai_memory_drain_spool 64 >/dev/null 2>&1       # drain without a token
AI_MEMORY_AUTH_TOKEN=env-token
export AI_MEMORY_AUTH_TOKEN
marker_round                                   # env token
ai_memory_spool_event "http://127.0.0.1:49374/hook?event=stop&agent=cursor" '{"e":"m2"}'
unset AI_MEMORY_AUTH_TOKEN
ai_memory_drain_spool 64 >/dev/null 2>&1       # drain with the spooled token
unset -f curl
assert_eq "client marker: every curl branch was exercised" "yes" \
    "$([ "$(awk 'END { print NR + 0 }' "$MARKER_LOG")" -ge 8 ] && printf 'yes' || printf 'no')"
assert_eq "client marker: no request went out without it" "0" \
    "$(grep -c UNMARKED "$MARKER_LOG")"
unset AI_MEMORY_DATA_DIR

# --- no environment proxy on any request --------------------------------
# A sandbox that exports a proxy with an empty NO_PROXY (ai-jail) otherwise
# sends the loopback POST and the handoff GET to that proxy, which answers
# 4xx. `ai_memory_post_hook` treats a 4xx as a permanent rejection, so the
# observation is dropped outright rather than spooled. The native client
# (`hook_capture::build_client`) and the MCP bridge both build with
# `no_proxy()`; every curl branch in the shell bundle must match them.
curl() {
    _tnp=PROXYABLE
    _tdata=""
    while [ "$#" -gt 0 ]; do
        case "$1" in
            --noproxy) shift; [ "$#" -gt 0 ] || break
                [ "$1" = '*' ] && _tnp=noproxy ;;
            -H|-X|-w|-o) shift ;;
            --data-binary) shift; [ "$#" -gt 0 ] || break; _tdata="$1" ;;
        esac
        shift
    done
    [ "$_tdata" = "@-" ] && cat >/dev/null
    printf '%s\n' "$_tnp" >>"$NOPROXY_LOG"
    printf '200'
    return 0
}
AI_MEMORY_DATA_DIR="$TMP/noproxy"
export AI_MEMORY_DATA_DIR
mkdir -p "$AI_MEMORY_DATA_DIR"
NOPROXY_LOG="$AI_MEMORY_DATA_DIR/noproxy.log"
: >"$NOPROXY_LOG"
noproxy_round() {
    ai_memory_get_handoff "http://127.0.0.1:49374/handoff?agent=cursor&cwd=%2Fwork" >/dev/null 2>&1 || true
    printf '%s' '{"e":"noproxy"}' \
        | ai_memory_post_hook "http://127.0.0.1:49374/hook?event=stop&agent=cursor" >/dev/null 2>&1
}
noproxy_round                                  # no auth
(umask 077; printf 'Authorization: Bearer file-token\n' >"$AI_MEMORY_DATA_DIR/auth-header")
noproxy_round                                  # header file
rm -f "$AI_MEMORY_DATA_DIR/auth-header"
ai_memory_spool_event "http://127.0.0.1:49374/hook?event=stop&agent=cursor" '{"e":"n1"}'
ai_memory_drain_spool 64 >/dev/null 2>&1       # drain without a token
AI_MEMORY_AUTH_TOKEN=env-token
export AI_MEMORY_AUTH_TOKEN
noproxy_round                                  # env token
ai_memory_spool_event "http://127.0.0.1:49374/hook?event=stop&agent=cursor" '{"e":"n2"}'
unset AI_MEMORY_AUTH_TOKEN
ai_memory_drain_spool 64 >/dev/null 2>&1       # drain with the spooled token
unset -f curl
assert_eq "no proxy: every curl branch was exercised" "yes" \
    "$([ "$(awk 'END { print NR + 0 }' "$NOPROXY_LOG")" -ge 8 ] && printf 'yes' || printf 'no')"
assert_eq "no proxy: no request could reach an environment proxy" "0" \
    "$(grep -c PROXYABLE "$NOPROXY_LOG")"

# A non-loopback server (Tailscale, LAN, public HTTPS) must stay able to reach
# ai-jail's filtered HTTP proxy, so curl must NOT pass `--noproxy '*'` for
# remote URLs while loopback (above) keeps bypassing it.
REMOTE_NOPROXY_LOG="$AI_MEMORY_DATA_DIR/remote-noproxy.log"
: >"$REMOTE_NOPROXY_LOG"
curl() {
    _tnp=PROXYABLE
    _tdata=""
    while [ "$#" -gt 0 ]; do
        case "$1" in
            --noproxy) shift; [ "$#" -gt 0 ] || break
                [ "$1" = '*' ] && _tnp=noproxy ;;
            -H|-X|-w|-o) shift ;;
            --data-binary) shift; [ "$#" -gt 0 ] || break; _tdata="$1" ;;
        esac
        shift
    done
    [ "$_tdata" = "@-" ] && cat >/dev/null
    printf '%s\n' "$_tnp" >>"$REMOTE_NOPROXY_LOG"
    printf '200'
    return 0
}
ai_memory_get_handoff "https://memory.tail00000.ts.net:49374/handoff?agent=cursor&cwd=%2Fwork" >/dev/null 2>&1 || true
printf '%s' '{"e":"remote"}' \
    | ai_memory_post_hook "http://192.168.0.90:49374/hook?event=stop&agent=cursor" >/dev/null 2>&1
ai_memory_spool_event "https://memory.tail00000.ts.net:49374/hook?event=stop&agent=cursor" '{"e":"r1"}'
ai_memory_drain_spool 64 >/dev/null 2>&1
# Spoofed loopback-prefix hostname and userinfo must NOT be treated as loopback.
printf '%s' '{"e":"spoof-host"}' \
    | ai_memory_post_hook "http://127.0.0.1.evil.example/hook?event=stop&agent=cursor" >/dev/null 2>&1
printf '%s' '{"e":"spoof-userinfo"}' \
    | ai_memory_post_hook "http://127.0.0.1@evil.example/hook?event=stop&agent=cursor" >/dev/null 2>&1
unset -f curl
assert_eq "remote proxy: every remote curl call stays proxyable" "5" \
    "$(grep -c PROXYABLE "$REMOTE_NOPROXY_LOG")"
assert_eq "remote proxy: no remote request forces --noproxy '*'" "0" \
    "$(grep -c noproxy "$REMOTE_NOPROXY_LOG")"
unset AI_MEMORY_DATA_DIR

# The PowerShell helper builds its request headers in one hashtable per call
# site; each must carry the marker, and every Invoke-WebRequest must pass one.
PS_HELPER=hooks/lib/ai-memory-hook.ps1
PS_HEADER_TABLES=$(grep -Ec '^[[:space:]]*\$[Hh]eaders = @\{\}' "$PS_HELPER")
PS_MARKED_TABLES=$(grep -Ec '^[[:space:]]*\$[Hh]eaders\["X-AI-Memory-Client"\] = "hook-ps"' "$PS_HELPER")
PS_REQUESTS=$(grep -Ec '^[^#]*Invoke-WebRequest( @NoProxy)? `$' "$PS_HELPER")
PS_REQUESTS_WITH_HEADERS=$(grep -E -A6 '^[^#]*Invoke-WebRequest( @NoProxy)? `$' "$PS_HELPER" | grep -Ec -- '-Headers \$[Hh]eaders')
PS_REQUESTS_NO_PROXY=$(grep -Ec '^[^#]*Invoke-WebRequest @NoProxy `$' "$PS_HELPER")
assert_eq "powershell: header tables found" "yes" \
    "$([ "$PS_HEADER_TABLES" -ge 2 ] && printf 'yes' || printf 'no (%s)' "$PS_HEADER_TABLES")"
assert_eq "powershell: every header table carries the client marker" "$PS_HEADER_TABLES" "$PS_MARKED_TABLES"
assert_eq "powershell: every request passes the header table" "$PS_REQUESTS" "$PS_REQUESTS_WITH_HEADERS"
assert_eq "powershell: every request call site found" "yes" \
    "$([ "$PS_REQUESTS" -ge 3 ] && [ "$PS_REQUESTS" -eq "$(grep -Ec '^[^#]*Invoke-WebRequest' "$PS_HELPER")" ] && printf 'yes' || printf 'no (%s)' "$PS_REQUESTS")"
# PowerShell 7 reads HTTP_PROXY/HTTPS_PROXY/ALL_PROXY for Invoke-WebRequest;
# `Get-AiMemoryNoProxy` supplies -NoProxy there, like the curl branches above.
assert_eq "powershell: every request skips environment proxies" "$PS_REQUESTS" "$PS_REQUESTS_NO_PROXY"
# MaximumRedirection 0 matches the native hook: Invoke-WebRequest follows
# five hops by default, so a 302 login page counted as delivery.
assert_eq "powershell: the request splat refuses redirects" "ok" \
    "$(grep -Fq 'MaximumRedirection = 0' "$PS_HELPER" && grep -Fq 'function Get-AiMemoryResponseStatus' "$PS_HELPER" && printf ok || printf missing)"

# A spooled fixture event names this run's temp tree or targets the fake
# `memory.test` host. Live sessions share the spool and may mention that host
# in their own payloads, where it is JSON-escaped, so match only the URL field.
assert_eq "no fixture event was spooled into the caller's data dir" "" \
    "$(grep -rlF -e "$TMP" -e '{"url":"http://memory.test' "$CALLER_SPOOL" 2>/dev/null | head -n 1)"

# Antigravity: invocationNum restarts per turn, so the first turn of a
# conversation records a start marker and the next turn exits before any
# request. A closed port proves no request is attempted on the second turn.
AGY_DATA="$TMP/agy-gate"
AGY_TURN='{"invocationNum":0,"conversationId":"agy/conv-1","workspacePaths":["/tmp"]}'
printf '%s' "$AGY_TURN" | AI_MEMORY_DATA_DIR="$AGY_DATA" AI_MEMORY_HOOK_URL="http://127.0.0.1:9" \
    sh hooks/antigravity-cli/session-start.sh >/dev/null 2>&1
assert_eq "antigravity first turn records the conversation start marker" "yes" \
    "$([ -e "$AGY_DATA/briefed/agy-start-agy_conv-1" ] && printf yes || printf no)"
assert_eq "antigravity later turn of the same conversation prints an empty reply" "{}" \
    "$(printf '%s' "$AGY_TURN" | AI_MEMORY_DATA_DIR="$AGY_DATA" AI_MEMORY_HOOK_URL="http://127.0.0.1:9" \
        sh -x hooks/antigravity-cli/session-start.sh 2>"$TMP/agy-trace")"
assert_eq "antigravity later turn sends no request" "" \
    "$(grep -E 'ai_memory_(post_hook|get_(start_)?handoff)' "$TMP/agy-trace" | head -n 1)"

# --- a compaction's SessionStart claims nothing (#1983) ----------------
# `"source": "compact"` is mid-session: every session-start script that
# fetches a handoff must skip the claim, like the native hook. Control: the
# same payload with `"source": "startup"` still claims.
COMPACT_SCRIPTS=0
for script in "$(dirname "$0")"/../../hooks/*/session-start.sh; do
    grep -q 'ai_memory_get_start_handoff "' "$script" || continue
    name="$(basename "$(dirname "$script")")/$(basename "$script")"
    COMPACT_SCRIPTS=$((COMPACT_SCRIPTS + 1))
    for source in compact startup; do
        rm -f "$FAKE_CURL_LOG"
        printf '{"session_id":"compact-s","cwd":"%s","source":"%s"}' "$TMP" "$source" \
            | PATH="$FAKE_CURL_BIN:$PATH" AI_MEMORY_CURL_LOG="$FAKE_CURL_LOG" \
                AI_MEMORY_DATA_DIR="$TMP/compact-data-$source" AI_MEMORY_HOOK_URL='http://memory.test' \
                sh "$script" >/dev/null 2>&1 || true
        GETS=$(grep -c '/handoff?' "$FAKE_CURL_LOG" 2>/dev/null || true)
        case "$source" in
            compact) assert_eq "$name: a compaction start claims no handoff" "0" "${GETS:-0}" ;;
            *) assert_eq "$name: a $source start claims the handoff" "1" "${GETS:-0}" ;;
        esac
    done
done
assert_eq "every handoff-fetching session-start script was checked for compaction" "10" "$COMPACT_SCRIPTS"
# PowerShell parity, pinned statically (no pwsh needed).
assert_eq "powershell: a compaction start claims no handoff" "yes" \
    "$(grep -Fq '$Event -eq "session-start" -and $ParsedPayload -and [string]$ParsedPayload.source -eq "compact"' \
        "$(dirname "$0")/../../hooks/lib/ai-memory-hook.ps1" && printf yes || printf no)"
assert_eq "a compact source is a compaction start" "yes" \
    "$(ai_memory_is_compaction_start '{"source": "compact"}' && printf yes || printf no)"
assert_eq "a resume source is not a compaction start" "no" \
    "$(ai_memory_is_compaction_start '{"source":"resume","x":"compact"}' && printf yes || printf no)"
assert_eq "a payload without a source is not a compaction start" "no" \
    "$(ai_memory_is_compaction_start '{"session_id":"s"}' && printf yes || printf no)"

# --- Devin session-id pin and native session-id parity (#2256) --------
devin_has_sid() {
    if ai_memory_payload_has_session_id "$1"; then printf 'yes'; else printf 'no'; fi
}
for _am_key in session_id sessionId sessionID session conversationId taskId; do
    _am_sample="{\"$_am_key\":\"sid-$_am_key\"}"
    assert_eq "top-level $_am_key counts as native session id" "yes" "$(devin_has_sid "$_am_sample")"
    assert_eq "top-level $_am_key extracts value" "sid-$_am_key" \
        "$(ai_memory_payload_session_id "$_am_sample" || true)"
done
assert_eq "whitespace native session id is ignored" "no" \
    "$(devin_has_sid '{"session_id":"  \t "}')"
assert_eq "escaped backslash-t native session id counts as present" "yes" \
    "$(devin_has_sid '{"session_id":"\\t"}')"
assert_eq "whitespace primary key falls through to taskId" "t-1" \
    "$(ai_memory_payload_session_id '{"session_id":"  \n\r\t ","taskId":"t-1"}' || true)"
assert_eq "nested session_id inside tool_input does not count as native" "no" \
    "$(devin_has_sid '{"tool_input":{"session_id":"nested"},"cwd":"/work"}')"
assert_eq "quoted taskId inside tool_response does not count as native" "no" \
    "$(devin_has_sid '{"tool_response":"{\"taskId\":\"quoted\"}","cwd":"/work"}')"
assert_eq "top-level session_id wins after nested session_id" "real-top" \
    "$(ai_memory_payload_session_id '{"tool_input":{"session_id":"nested"},"session_id":"real-top"}' || true)"

DEVIN_REPO="$TMP/devin-repo"
DEVIN_DATA="$TMP/devin-data"
DEVIN_SLOT="$DEVIN_DATA/hook-state/devin-session-id"
mkdir -p "$DEVIN_REPO" "$DEVIN_DATA/hook-state"
DEVIN_BARE="{\"cwd\":\"$DEVIN_REPO\"}"
DEVIN_NATIVE="{\"cwd\":\"$DEVIN_REPO\",\"session_id\":\"devin-native-1\"}"
DEVIN_TASK="{\"cwd\":\"$DEVIN_REPO\",\"taskId\":\"devin-task-1\"}"
DEVIN_NESTED="{\"cwd\":\"$DEVIN_REPO\",\"tool_input\":{\"session_id\":\"nested\"}}"

run_devin_hook() {
    _rdh_script="$1"
    _rdh_payload="$2"
    _rdh_pin="${3-}"
    _rdh_pin_set="${4-unset}"
    _rdh_owner="${5-}"
    rm -f "$FAKE_CURL_LOG"
    printf '%s' "$_rdh_payload" | (
        unset AI_MEMORY_SESSION_ID AI_MEMORY_CAPTURE_OWNER DEVIN_PROJECT_DIR
        if [ "$_rdh_pin_set" = "set" ]; then
            AI_MEMORY_SESSION_ID="$_rdh_pin"
            export AI_MEMORY_SESSION_ID
        fi
        if [ -n "$_rdh_owner" ]; then
            AI_MEMORY_CAPTURE_OWNER="$_rdh_owner"
            export AI_MEMORY_CAPTURE_OWNER
        fi
        PATH="$FAKE_CURL_BIN:$PATH"
        AI_MEMORY_CURL_LOG="$FAKE_CURL_LOG"
        AI_MEMORY_DATA_DIR="$DEVIN_DATA"
        AI_MEMORY_HOOK_URL='http://memory.test'
        export PATH AI_MEMORY_CURL_LOG AI_MEMORY_DATA_DIR AI_MEMORY_HOOK_URL
        sh "$_rdh_script"
    ) >/dev/null
}

curl_hook_lines() { grep '/hook?' "$FAKE_CURL_LOG" 2>/dev/null || true; }
curl_handoff_lines() { grep '/handoff?' "$FAKE_CURL_LOG" 2>/dev/null || true; }

# 1. Pinned AI_MEMORY_SESSION_ID + bare payload preserves slot across session-end.
printf 'stale-slot' >"$DEVIN_SLOT"
run_devin_hook hooks/devin/session-start.sh "$DEVIN_BARE" "devin-pin-1" set ""
assert_eq "devin sh pinned start POSTs pinned session_id" "yes" \
    "$(curl_hook_lines | grep -Fq '&session_id=devin-pin-1' && printf yes || printf no)"
assert_eq "devin sh pinned start handoff GET sends pinned session_id" "yes" \
    "$(curl_handoff_lines | grep -Fq '&session_id=devin-pin-1' && printf yes || printf no)"
run_devin_hook hooks/devin/session-end.sh "$DEVIN_BARE" "devin-pin-1" set ""
assert_eq "devin sh pinned end preserves devin-session-id" "stale-slot" \
    "$([ -f "$DEVIN_SLOT" ] && cat "$DEVIN_SLOT" || printf missing)"
run_devin_hook hooks/devin/session-end.sh "$DEVIN_BARE" "devin-pin-1" set external
assert_eq "devin sh pinned owned end makes no HTTP call" "0" \
    "$([ -f "$FAKE_CURL_LOG" ] && wc -l <"$FAKE_CURL_LOG" | tr -d ' ' || printf '0')"
assert_eq "devin sh pinned owned end preserves devin-session-id" "stale-slot" \
    "$([ -f "$DEVIN_SLOT" ] && cat "$DEVIN_SLOT" || printf missing)"

# 2. Pinned + native payload clears slot on session-end (unowned and external).
run_devin_hook hooks/devin/session-start.sh "$DEVIN_NATIVE" "devin-pin-1" set ""
assert_eq "devin sh native payload suppresses pin on /hook" "no" \
    "$(curl_hook_lines | grep -Fq 'session_id=' && printf yes || printf no)"
assert_eq "devin sh native payload sends native id on /handoff" "yes" \
    "$(curl_handoff_lines | grep -Fq '&session_id=devin-native-1' && printf yes || printf no)"
run_devin_hook hooks/devin/session-end.sh "$DEVIN_NATIVE" "devin-pin-1" set external
assert_eq "devin sh native owned end clears devin-session-id" "missing" \
    "$([ -e "$DEVIN_SLOT" ] && printf present || printf missing)"
printf 'stale-slot' >"$DEVIN_SLOT"
run_devin_hook hooks/devin/session-end.sh "$DEVIN_NATIVE" "devin-pin-1" set ""
assert_eq "devin sh native unowned end suppresses pin on /hook" "no" \
    "$(curl_hook_lines | grep -Fq 'session_id=' && printf yes || printf no)"
assert_eq "devin sh native unowned end clears devin-session-id" "missing" \
    "$([ -e "$DEVIN_SLOT" ] && printf present || printf missing)"

# 3. taskId and nested fake session_id handling.
printf 'stale-slot' >"$DEVIN_SLOT"
run_devin_hook hooks/devin/session-start.sh "$DEVIN_TASK" "devin-pin-1" set ""
assert_eq "devin sh taskId suppresses pin on /hook" "no" \
    "$(curl_hook_lines | grep -Fq 'session_id=' && printf yes || printf no)"
assert_eq "devin sh taskId sends taskId on /handoff" "yes" \
    "$(curl_handoff_lines | grep -Fq '&session_id=devin-task-1' && printf yes || printf no)"
run_devin_hook hooks/devin/session-end.sh "$DEVIN_TASK" "devin-pin-1" set ""
assert_eq "devin sh taskId end clears devin-session-id" "missing" \
    "$([ -e "$DEVIN_SLOT" ] && printf present || printf missing)"

printf 'stale-slot' >"$DEVIN_SLOT"
run_devin_hook hooks/devin/session-start.sh "$DEVIN_NESTED" "devin-pin-1" set ""
assert_eq "devin sh nested session_id keeps pin on /hook" "yes" \
    "$(curl_hook_lines | grep -Fq '&session_id=devin-pin-1' && printf yes || printf no)"
run_devin_hook hooks/devin/session-end.sh "$DEVIN_NESTED" "devin-pin-1" set ""
assert_eq "devin sh nested session_id preserves slot on end" "stale-slot" \
    "$([ -f "$DEVIN_SLOT" ] && cat "$DEVIN_SLOT" || printf missing)"

# 4. Whitespace pin does not pin or preserve the slot.
printf 'stale-slot' >"$DEVIN_SLOT"
run_devin_hook hooks/devin/session-start.sh "$DEVIN_BARE" "   	" set ""
_am_ws_minted=$(cat "$DEVIN_SLOT" 2>/dev/null || true)
_am_ws_fresh=no
case "$_am_ws_minted" in
    devin-*) [ "$_am_ws_minted" != "stale-slot" ] && _am_ws_fresh=yes ;;
esac
assert_eq "devin sh whitespace pin mints fresh fallback session id" "yes" "$_am_ws_fresh"
assert_eq "devin sh whitespace pin sends minted id on /hook" "yes" \
    "$(curl_hook_lines | grep -Fq "&session_id=$_am_ws_minted" && printf yes || printf no)"
assert_eq "devin sh whitespace pin sends minted id on /handoff" "yes" \
    "$(curl_handoff_lines | grep -Fq "&session_id=$_am_ws_minted" && printf yes || printf no)"
run_devin_hook hooks/devin/post-tool-use.sh "$DEVIN_BARE" "   	" set ""
assert_eq "devin sh whitespace pin reuses fallback id mid-session" "yes" \
    "$(curl_hook_lines | grep -Fq "&session_id=$_am_ws_minted" && printf yes || printf no)"
run_devin_hook hooks/devin/session-end.sh "$DEVIN_BARE" "   	" set ""
assert_eq "devin sh whitespace pin clears slot on session-end" "missing" \
    "$([ -e "$DEVIN_SLOT" ] && printf present || printf missing)"

printf '  new-slot \r\n' >"$DEVIN_SLOT"
printf ' old-slot\r\n' >"$DEVIN_SLOT.retired"
run_devin_hook hooks/devin/post-tool-use.sh "$DEVIN_BARE"
assert_eq "devin sh keeps a fallback after a different ID is retired" "yes" \
    "$(curl_hook_lines | grep -Fq '&session_id=new-slot' && printf yes || printf no)"
printf '  new-slot \r\n' >"$DEVIN_SLOT.retired"
run_devin_hook hooks/devin/post-tool-use.sh "$DEVIN_BARE"
_am_after_retirement=$(ai_memory_read_session_id "$DEVIN_SLOT")
assert_eq "devin sh replaces a retired fallback" "yes" \
    "$([ "${_am_after_retirement#devin-}" != "$_am_after_retirement" ] && printf yes || printf no)"
assert_eq "devin sh atomic fallback leaves no temp file" "none" \
    "$(find "$(dirname "$DEVIN_SLOT")" -name 'devin-session-id.tmp.*' | head -n 1 | grep -q . && printf leftover || printf none)"
rm -f "$DEVIN_SLOT.retired"

# 5. Every Devin POSIX script forwards payloads consistently.
DEVIN_SCRIPT_COUNT=0
for _am_devin_script in hooks/devin/*.sh; do
    DEVIN_SCRIPT_COUNT=$((DEVIN_SCRIPT_COUNT + 1))
    _am_dname=$(basename "$_am_devin_script")
    run_devin_hook "$_am_devin_script" "$DEVIN_BARE" "devin-pin-all" set ""
    assert_eq "devin/$_am_dname sends pin when bare" "yes" \
        "$(curl_hook_lines | grep -Fq '&session_id=devin-pin-all' && printf yes || printf no)"
    run_devin_hook "$_am_devin_script" "$DEVIN_NATIVE" "devin-pin-all" set ""
    assert_eq "devin/$_am_dname suppresses pin when native" "no" \
        "$(curl_hook_lines | grep -Fq 'session_id=' && printf yes || printf no)"
done
assert_eq "all 7 Devin shell scripts covered" "7" "$DEVIN_SCRIPT_COUNT"

# 6. PowerShell Devin parity, under Invoke-WebRequest shadow where PowerShell exists.
if [ -n "$PSH" ]; then
    PS_DEVIN_DATA="$TMP/ps-devin-data"
    PS_DEVIN_SLOT="$PS_DEVIN_DATA/hook-state/devin-session-id"
    PS_DEVIN_LOG="$TMP/ps-devin.log"
    PS_DEVIN_REPO=$(host_path "$DEVIN_REPO")
    PS_DEVIN_REPO_ESC=$(printf '%s' "$PS_DEVIN_REPO" | sed 's/\\/\\\\/g')
    mkdir -p "$PS_DEVIN_DATA/hook-state"
    ps_devin_hook() {
        _pd_event="$1"; _pd_payload="$2"; _pd_pin="${3-}"; _pd_pin_set="${4-unset}"; _pd_owner="${5-}"
        _pd_extra=""
        [ "$_pd_event" = "session-start" ] && _pd_extra=" -FetchHandoff -SessionStartEnvelope"
        rm -f "$PS_DEVIN_LOG"
        printf '%s' "$_pd_payload" | (
            unset AI_MEMORY_SESSION_ID AI_MEMORY_CAPTURE_OWNER
            if [ "$_pd_pin_set" = "set" ]; then
                AI_MEMORY_SESSION_ID="$_pd_pin"
                export AI_MEMORY_SESSION_ID
            fi
            if [ -n "$_pd_owner" ]; then
                AI_MEMORY_CAPTURE_OWNER="$_pd_owner"
                export AI_MEMORY_CAPTURE_OWNER
            fi
            HOME="$TMP"
            USERPROFILE="$TMP"
            AI_MEMORY_DATA_DIR="$(host_path "$PS_DEVIN_DATA")"
            AI_MEMORY_TEST_LOG="$(host_path "$PS_DEVIN_LOG")"
            export HOME USERPROFILE AI_MEMORY_DATA_DIR AI_MEMORY_TEST_LOG
            "$PSH" -NoProfile -ExecutionPolicy Bypass -Command \
                ". '$PS_LIB'; function Invoke-WebRequest { param([switch] \$UseBasicParsing, [switch] \$NoProxy, [int] \$TimeoutSec, [int] \$MaximumRedirection, [string] \$Method = 'Get', [string] \$Uri, \$Headers, [string] \$ContentType, \$Body) Add-Content -LiteralPath \$env:AI_MEMORY_TEST_LOG -Value ('{0} {1}' -f \$Method.ToUpperInvariant(), \$Uri); if (\$Method -eq 'Post') { return \$null }; return [pscustomobject]@{ Content = 'HANDOFF'; StatusCode = 200 } }; Invoke-AiMemoryHook -Event '$_pd_event' -Agent 'devin'$_pd_extra"
        ) >/dev/null 2>&1 || true
    }
    PS_BARE="{\"cwd\":\"$PS_DEVIN_REPO_ESC\"}"
    PS_NATIVE="{\"cwd\":\"$PS_DEVIN_REPO_ESC\",\"session_id\":\"ps-native-1\"}"

    printf 'stale-slot' >"$PS_DEVIN_SLOT"
    ps_devin_hook session-start "$PS_BARE" "ps-pin-1" set ""
    assert_eq "powershell devin pinned bare sends pin on /hook" "yes" \
        "$(grep -Fq 'POST ' "$PS_DEVIN_LOG" && grep 'POST ' "$PS_DEVIN_LOG" | grep -Fq '&session_id=ps-pin-1' && printf yes || printf no)"
    assert_eq "powershell devin pinned bare sends pin on /handoff" "yes" \
        "$(grep -Fq 'GET ' "$PS_DEVIN_LOG" && grep 'GET ' "$PS_DEVIN_LOG" | grep -Fq '&session_id=ps-pin-1' && printf yes || printf no)"
    ps_devin_hook session-end "$PS_BARE" "ps-pin-1" set ""
    assert_eq "powershell devin pinned bare preserves slot on end" "stale-slot" \
        "$([ -f "$PS_DEVIN_SLOT" ] && cat "$PS_DEVIN_SLOT" || printf missing)"

    ps_devin_hook session-start "$PS_NATIVE" "ps-pin-1" set ""
    assert_eq "powershell devin pinned native suppresses pin on /hook" "no" \
        "$(grep 'POST ' "$PS_DEVIN_LOG" 2>/dev/null | grep -Fq 'session_id=' && printf yes || printf no)"
    assert_eq "powershell devin pinned native sends native id on /handoff" "yes" \
        "$(grep 'GET ' "$PS_DEVIN_LOG" 2>/dev/null | grep -Fq '&session_id=ps-native-1' && printf yes || printf no)"
    ps_devin_hook session-end "$PS_NATIVE" "ps-pin-1" set external
    assert_eq "powershell devin pinned native owned end clears slot" "missing" \
        "$([ -e "$PS_DEVIN_SLOT" ] && printf present || printf missing)"

    PS_ORIGIN_LOG="$TMP/ps-session-origin.log"
    ps_origin_hook() {
        _po_set="$1"; _po_val="${2-}"
        rm -f "$PS_ORIGIN_LOG"
        printf '%s' "$PS_NATIVE" | (
            unset AI_MEMORY_SESSION_ID AI_MEMORY_CAPTURE_OWNER AI_MEMORY_SESSION_ORIGIN
            if [ "$_po_set" = "set" ]; then
                AI_MEMORY_SESSION_ORIGIN="$_po_val"
                export AI_MEMORY_SESSION_ORIGIN
            fi
            HOME="$TMP"
            USERPROFILE="$TMP"
            AI_MEMORY_DATA_DIR="$(host_path "$TMP/ps-origin-data")"
            AI_MEMORY_TEST_LOG="$(host_path "$PS_ORIGIN_LOG")"
            export HOME USERPROFILE AI_MEMORY_DATA_DIR AI_MEMORY_TEST_LOG
            "$PSH" -NoProfile -ExecutionPolicy Bypass -Command \
                ". '$PS_LIB'; function Invoke-WebRequest { param([switch] \$UseBasicParsing, [switch] \$NoProxy, [int] \$TimeoutSec, [int] \$MaximumRedirection, [string] \$Method = 'Get', [string] \$Uri, \$Headers, [string] \$ContentType, \$Body) Add-Content -LiteralPath \$env:AI_MEMORY_TEST_LOG -Value ('{0} {1}' -f \$Method.ToUpperInvariant(), \$Uri); return \$null }; Invoke-AiMemoryHook -Event 'user-prompt' -Agent 'codex'"
        ) >/dev/null 2>&1 || true
    }
    ps_origin_hook set "automation"
    assert_eq "powershell forwards AI_MEMORY_SESSION_ORIGIN=automation" "yes" \
        "$(grep 'POST ' "$PS_ORIGIN_LOG" 2>/dev/null | grep -Fq '&session_origin=automation' && printf yes || printf no)"
    ps_origin_hook set " automation "
    assert_eq "powershell trims outer whitespace on AI_MEMORY_SESSION_ORIGIN" "yes" \
        "$(grep 'POST ' "$PS_ORIGIN_LOG" 2>/dev/null | grep -Fq '&session_origin=automation' && printf yes || printf no)"
    for _po_neg in "Automation" "auto mation" "interactive"; do
        ps_origin_hook set "$_po_neg"
        assert_eq "powershell rejects AI_MEMORY_SESSION_ORIGIN=$_po_neg" "no" \
            "$(grep 'POST ' "$PS_ORIGIN_LOG" 2>/dev/null | grep -Fq 'session_origin=' && printf yes || printf no)"
    done
    ps_origin_hook unset
    assert_eq "powershell omits session_origin when AI_MEMORY_SESSION_ORIGIN is unset" "no" \
        "$(grep 'POST ' "$PS_ORIGIN_LOG" 2>/dev/null | grep -Fq 'session_origin=' && printf yes || printf no)"

    # Issue #2617: forcing CP850 on [Console]::OutputEncoding before dot-sourcing
    # hooks/lib/ai-memory-hook.ps1 must still emit valid BOM-less UTF-8 JSON on
    # stdout with zero 0x1A bytes for non-ASCII arrows/em-dashes/emoji/CJK.
    PS_CP850_OUT="$TMP/ps-cp850-stdout.bin"
    PS_CP850_PAYLOAD="{\"session_id\":\"ps-cp850\",\"cwd\":\"$PS_DEVIN_REPO_ESC\"}"
    PS_CP850_HANDOFF='a → b — decisões 🧠 中文'
    (
        HOME="$TMP"
        USERPROFILE="$TMP"
        AI_MEMORY_DATA_DIR="$(host_path "$TMP/ps-cp850-data")"
        AI_MEMORY_TEST_PAYLOAD="$PS_CP850_PAYLOAD"
        AI_MEMORY_TEST_HANDOFF="$PS_CP850_HANDOFF"
        export HOME USERPROFILE AI_MEMORY_DATA_DIR AI_MEMORY_TEST_PAYLOAD AI_MEMORY_TEST_HANDOFF
        "$PSH" -NoLogo -NoProfile -NonInteractive -ExecutionPolicy Bypass -Command \
            "try { [System.Text.Encoding]::RegisterProvider([System.Text.CodePagesEncodingProvider]::Instance) } catch { }; [Console]::OutputEncoding = [System.Text.Encoding]::GetEncoding(850); . '$PS_LIB'; function Read-AiMemoryStdin { \$env:AI_MEMORY_TEST_PAYLOAD }; function Invoke-WebRequest { param([switch] \$UseBasicParsing, [switch] \$NoProxy, [int] \$TimeoutSec, [int] \$MaximumRedirection, [string] \$Method = 'Get', [string] \$Uri, \$Headers, [string] \$ContentType, \$Body) if (\$Method -eq 'Post') { return [pscustomobject]@{ StatusCode = 202; Content = '' } }; return [pscustomobject]@{ StatusCode = 200; Content = \$env:AI_MEMORY_TEST_HANDOFF } }; Invoke-AiMemoryHook -Event 'session-start' -Agent 'claude-code' -FetchHandoff -SessionStartEnvelope" \
            >"$PS_CP850_OUT"
    )
    PS_CP850_CHECK=$("$HTTP_PYTHON" - "$(host_path "$PS_CP850_OUT")" "$PS_CP850_HANDOFF" <<'PY'
import json, sys
raw = open(sys.argv[1], "rb").read()
expected = sys.argv[2]
if raw.startswith(b"\xef\xbb\xbf"):
    print("has-bom")
elif b"\x1a" in raw:
    print("has-0x1a")
else:
    data = json.loads(raw.decode("utf-8"))
    actual = data.get("hookSpecificOutput", {}).get("additionalContext")
    print("ok" if actual == expected else f"mismatch:{actual!r}")
PY
    )
    assert_eq "powershell CP850 stdout round-trips UTF-8 JSON without BOM or 0x1A" "ok" "$PS_CP850_CHECK"
fi

# Static UTF-8 stdout & BOM/CRLF contract for PowerShell hook scripts (#2617).
PS_UTF8_STATIC=$("$HTTP_PYTHON" - <<'PY'
import glob, sys

lib_bytes = open("hooks/lib/ai-memory-hook.ps1", "rb").read()
if lib_bytes.startswith(b"\xef\xbb\xbf") or b"\xef\xbb\xbf" in lib_bytes or b"\r" in lib_bytes:
    print("bad-lib-bytes"); sys.exit(0)
lib = lib_bytes.decode("utf-8")
if "try { [Console]::OutputEncoding = New-Object System.Text.UTF8Encoding($false) } catch { }" not in lib:
    print("missing-output-encoding"); sys.exit(0)
if "function Write-AiMemoryStdout {" not in lib:
    print("missing-helper"); sys.exit(0)
if lib.count('-ContentType "application/json; charset=utf-8"') != 2:
    print("missing-charset-utf8"); sys.exit(0)
if lib.count(r"(?m)^[\s\uFEFF]*server\s*=") != 2:
    print("missing-escaped-bom-regex"); sys.exit(0)

outside = []
in_helper = False
for line in lib.splitlines():
    if line.startswith("function Write-AiMemoryStdout {"):
        in_helper = True
        continue
    if in_helper:
        if line == "}":
            in_helper = False
        continue
    outside.append(line)
outside_text = "\n".join(outside)
if "[Console]::Out.Write" in outside_text:
    print("raw-console-out-in-lib"); sys.exit(0)

for p in sorted(glob.glob("hooks/**/*.ps1", recursive=True)):
    p = p.replace("\\", "/")  # glob yields OS separators; normalize for the lib exclusion on Windows
    b = open(p, "rb").read()
    if b.startswith(b"\xef\xbb\xbf") or b"\r" in b:
        print(f"bom-or-crlf:{p}"); sys.exit(0)
    if p != "hooks/lib/ai-memory-hook.ps1" and b"[Console]::Out.Write" in b:
        print(f"raw-console-out:{p}"); sys.exit(0)

print("ok")
PY
)
assert_eq "powershell hooks use Write-AiMemoryStdout without raw Console::Out.Write, BOM, or CRLF" "ok" "$PS_UTF8_STATIC"

# --- invariant #5: the capture deadlines the boundary inventory cites ------
# `docs/security-boundaries.md` row 11c cites these exact budgets and recorded
# "none" in its test column, so nothing failed when one of them moved. The
# POSIX capture path is 0.2s; the 1.0s context fetch and the 2.0s detached
# drain are the separate, larger-budget paths the row names. The PowerShell
# bundle is the recorded Windows-only exception at 3s (capture POST, spool
# drain) and 2s (briefing, handoff).
count_in() {
    # `-c` counts lines, and `|| true` keeps a budget that disappeared a
    # reported failure under `set -e` instead of a silent exit.
    grep -c -F -- "$2" "$1" 2>/dev/null || true
}
LIB_SH="$(dirname "$0")/../../hooks/_lib.sh"
LIB_PS="$(dirname "$0")/../../hooks/lib/ai-memory-hook.ps1"
assert_eq "posix capture POST budget stays 0.2s" "2" "$(count_in "$LIB_SH" '--max-time 0.2')"
assert_eq "posix context-fetch budget stays 1.0s" "2" "$(count_in "$LIB_SH" '--max-time 1.0')"
assert_eq "posix detached drain budget stays 2.0s" "2" "$(count_in "$LIB_SH" '--max-time 2.0')"
assert_eq "powershell capture and spool-drain budget stays 3s" "2" "$(count_in "$LIB_PS" '-TimeoutSec 3')"
assert_eq "powershell briefing and handoff budget stays 2s" "2" "$(count_in "$LIB_PS" '-TimeoutSec 2')"

# --- invariant: the env-token bearer never becomes a curl argv ------------
# `AI_MEMORY_AUTH_TOKEN` used to be interpolated into an inline
# `-H "Authorization: Bearer ..."`, which `ps` shows for the life of the POST.
# Both capture sites stage the bearer in a 0600 file that the `-H @file`
# branch reads (#552); there is no inline fallback for a read-only data dir.
assert_eq "no capture call passes an inline bearer" "0" "$(count_in "$LIB_SH" '-H "Authorization: Bearer')"
assert_eq "both capture sites stage a bearer header" "2" "$(count_in "$LIB_SH" 'Authorization: Bearer %s')"
# A read-only data dir used to fall back to an inline `-H` header, which puts
# the bearer in curl's argv; the fallback is gone, so the file branch is the
# only way the env-token bearer travels.
assert_eq "no capture site keeps an inline bearer fallback" "0" "$(count_in "$LIB_SH" '_aminline="Authorization: Bearer $AI_MEMORY_AUTH_TOKEN"')"
assert_eq "no capture site carries an inline header variable" "0" "$(count_in "$LIB_SH" '_aminline')"

ENVTOK_DIR="$TMP/env-token"
mkdir -p "$ENVTOK_DIR"
AI_MEMORY_DATA_DIR="$ENVTOK_DIR"
export AI_MEMORY_DATA_DIR
AI_MEMORY_AUTH_TOKEN="argv-fixture"
export AI_MEMORY_AUTH_TOKEN
ENVTOK_STAGED=$(ai_memory_env_token_header_file)
assert_eq "the env token stages a header path" "1" "$([ -n "$ENVTOK_STAGED" ] && printf 1 || printf 0)"
assert_eq "the staged header carries the bearer" "Authorization: Bearer argv-fixture" "$(cat "$ENVTOK_STAGED" 2>/dev/null || printf missing)"
# Git Bash maps NTFS ACLs onto a synthetic mode, so `ls -l` cannot show 0600.
case "$(command uname -s)" in
    MINGW*|MSYS*|CYGWIN*) ;;
    *) assert_eq "the staged header is owner-only" "-rw-------" "$(ls -l "$ENVTOK_STAGED" 2>/dev/null | cut -c1-10)" ;;
esac
rm -f "$ENVTOK_STAGED"

# A data dir the hook cannot create or write used to put the bearer on
# curl's argv; it now stages the header through mktemp under TMPDIR (#2933).
ENVTOK_TMPDIR="$TMP/env-token-tmpdir"
mkdir -p "$ENVTOK_TMPDIR"
# A path under a regular file can never be created, so neither capture site
# nor the spool can make the data dir appear mid-test.
: >"$TMP/env-token-not-a-dir"
AI_MEMORY_DATA_DIR="$TMP/env-token-not-a-dir/data"
ENVTOK_FALLBACK=$(TMPDIR="$ENVTOK_TMPDIR" ai_memory_env_token_header_file)
assert_eq "an unwritable data dir stages the header under TMPDIR" "$ENVTOK_TMPDIR" "$(dirname "${ENVTOK_FALLBACK:-/none/x}")"
assert_eq "the TMPDIR header carries the bearer" "Authorization: Bearer argv-fixture" "$(cat "$ENVTOK_FALLBACK" 2>/dev/null || printf missing)"
case "$(command uname -s)" in
    MINGW*|MSYS*|CYGWIN*) ;;
    *) assert_eq "the TMPDIR header is owner-only" "-rw-------" "$(ls -l "$ENVTOK_FALLBACK" 2>/dev/null | cut -c1-10)" ;;
esac
rm -f "$ENVTOK_FALLBACK"

# End to end: both capture sites send the env bearer through `-H @file` with
# no data dir, never as an argv header, and clean the staged file up.
rm -f "$FAKE_CURL_LOG"
printf '{}' | TMPDIR="$ENVTOK_TMPDIR" PATH="$FAKE_CURL_BIN:$PATH" AI_MEMORY_CURL_LOG="$FAKE_CURL_LOG" \
    ai_memory_post_hook 'http://memory.test/hook?event=post-tool-use&agent=claude-code'
TMPDIR="$ENVTOK_TMPDIR" PATH="$FAKE_CURL_BIN:$PATH" AI_MEMORY_CURL_LOG="$FAKE_CURL_LOG" \
    ai_memory_get_handoff 'http://memory.test/handoff?session_id=s&cwd=/work' >/dev/null || true
assert_eq "both capture sites ran without a writable data dir" "2" "$(wc -l <"$FAKE_CURL_LOG" | tr -d ' ')"
assert_eq "no capture site put the env bearer on argv" "0" "$(grep -c 'argv-fixture' "$FAKE_CURL_LOG")"
assert_eq "both capture sites read a staged header file" "2" "$(grep -c -- "-H @$ENVTOK_TMPDIR/ai-memory-auth\." "$FAKE_CURL_LOG")"
assert_eq "the staged TMPDIR headers were removed" "0" "$(find "$ENVTOK_TMPDIR" -type f | wc -l | tr -d ' ')"

# A data dir that passes `-w` and still refuses the write, as a sandbox or a
# full disk does, must reach the TMPDIR file too: the POST used to go out
# with no credential. A directory in the header file's place fails the open,
# and `/dev/full` fails the write after it. The control is the plain writable
# data dir, which keeps using its own file.
ENVTOK_DENIED="$TMP/env-token-denied"
mkdir -p "$ENVTOK_DENIED"
AI_MEMORY_DATA_DIR="$ENVTOK_DENIED"
export AI_MEMORY_DATA_DIR
for ENVTOK_CASE in open write none; do
    ENVTOK_WANT="$ENVTOK_TMPDIR/ai-memory-auth."
    case "$ENVTOK_CASE" in
        open) mkdir "$ENVTOK_DENIED/auth-header.$$" ;;
        write)
            [ -c /dev/full ] || continue
            ln -s /dev/full "$ENVTOK_DENIED/auth-header.$$"
            ;;
        none) ENVTOK_WANT="$ENVTOK_DENIED/auth-header." ;;
    esac
    rm -f "$FAKE_CURL_LOG"
    printf '{}' | TMPDIR="$ENVTOK_TMPDIR" PATH="$FAKE_CURL_BIN:$PATH" AI_MEMORY_CURL_LOG="$FAKE_CURL_LOG" \
        ai_memory_post_hook 'http://memory.test/hook?event=post-tool-use&agent=claude-code'
    assert_eq "header write refused at $ENVTOK_CASE: the POST is authenticated" "1" \
        "$(grep -c -- "-H @$ENVTOK_WANT" "$FAKE_CURL_LOG")"
    assert_eq "header write refused at $ENVTOK_CASE: the bearer stays off argv" "0" "$(grep -c 'argv-fixture' "$FAKE_CURL_LOG")"
    [ "$ENVTOK_CASE" != open ] || rmdir "$ENVTOK_DENIED/auth-header.$$"
    assert_eq "header write refused at $ENVTOK_CASE: no header file is left" "" \
        "$(find "$ENVTOK_TMPDIR" "$ENVTOK_DENIED" -name '*auth*' ! -type d)"
done

# A fetch curl cannot complete returns early; it must still remove the header.
mkdir -p "$TMP/failing-curl"
printf '#!/bin/sh\nexit 7\n' >"$TMP/failing-curl/curl"
chmod +x "$TMP/failing-curl/curl"
PATH="$TMP/failing-curl:$PATH" ai_memory_get_handoff 'http://memory.test/handoff?session_id=s&cwd=/work' >/dev/null && ENVTOK_RC=0 || ENVTOK_RC=$?
assert_eq "a failed handoff fetch keeps curl's exit code" "7" "$ENVTOK_RC"
assert_eq "a failed handoff fetch leaves no header file" "" "$(find "$ENVTOK_DENIED" -name 'auth-header.*')"
unset AI_MEMORY_DATA_DIR AI_MEMORY_AUTH_TOKEN

# --- summary ----------------------------------------------------------
printf '\n%d passed, %d failed\n' "$PASS" "$FAIL"
[ "$FAIL" -eq 0 ]
