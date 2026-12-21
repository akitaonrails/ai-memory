# Behavioral evidence for the PowerShell hook cwd extractor (pure function,
# no HTTP). Invoked by tests/hooks/test_lib.sh when pwsh is available; exits
# non-zero on any failed assertion.

param([Parameter(Mandatory = $true)] [string] $PsLib)

$ErrorActionPreference = "Stop"
. $PsLib

$script:Checks = 0
function Assert-Cwd($payload, $agent, $expected, $label) {
    $actual = Get-AiMemoryCwd -Payload $payload -Agent $agent
    if ($actual -ne $expected) { throw "cwd ps probe failed: $label (got '$actual', want '$expected')" }
    $script:Checks++
}

# Antigravity: `workspacePaths[0]` wins over a tool call's moved `cwd` (#2888),
# both through ConvertFrom-Json and through the regex fallback a payload that
# does not parse takes.
$outside = '{"conversationId":"x","cwd":"/home/u/.gemini/antigravity-cli/brain/x/.system_generated/steps/102","workspacePaths":["/home/u/agy"]}'
Assert-Cwd $outside "antigravity-cli" "/home/u/agy" "workspacePaths over tool cwd"
Assert-Cwd ($outside + "{") "antigravity-cli" "/home/u/agy" "workspacePaths over tool cwd (regex fallback)"
Assert-Cwd '{"conversationId":"x","cwd":"/home/u/agy","workspacePaths":[]}' "antigravity-cli" "/home/u/agy" "empty workspacePaths falls back to cwd"
Assert-Cwd '{"conversationId":"x","cwd":"/home/u/agy","workspacePaths":[""]}' "antigravity-cli" "/home/u/agy" "blank workspacePaths entry falls back to cwd"
Assert-Cwd '{"conversationId":"x","cwd":"/home/u/agy","workspacePaths":[7,"/home/u/second"]}' "antigravity-cli" "/home/u/second" "non-string entry skipped"

# Only the payload's own key outranks `cwd`: the same name inside a tool
# argument or result, or quoted in a string, must not move the event to
# another project. The control has both, and the top-level one wins.
$nested = '{"cwd":"/home/u/proj-a","tool_input":{"workspacePaths":["/home/u/proj-b"]},"tool_response":[{"workspacePaths":["/home/u/proj-b"]}]}'
$quoted = '{"cwd":"/home/u/proj-a","prompt":"say \"workspacePaths\": [\"/home/u/proj-b\"] }"}'
$both = '{"tool_input":{"workspacePaths":["/home/u/proj-b"]},"cwd":"/home/u/moved","note":"} \" {","workspacePaths" : [ "/home/u/proj-a"]}'
foreach ($suffix in @("", "{")) {
    $path = if ($suffix) { "regex fallback" } else { "parsed" }
    Assert-Cwd ($nested + $suffix) "antigravity-cli" "/home/u/proj-a" "nested workspacePaths does not outrank cwd ($path)"
    Assert-Cwd ($quoted + $suffix) "antigravity-cli" "/home/u/proj-a" "quoted workspacePaths does not outrank cwd ($path)"
    Assert-Cwd ($both + $suffix) "antigravity-cli" "/home/u/proj-a" "top-level workspacePaths still wins ($path)"
}
Assert-Cwd '{"cursor_version":"1","cwd":"/home/u/proj-a","tool_input":{"workspace_roots":["/home/u/proj-b"]}}{' "cursor" "/home/u/proj-a" "nested workspace_roots does not outrank cwd (regex fallback)"

# Cursor keeps its #2546 precedence.
Assert-Cwd '{"cursor_version":"2026.11.01","cwd":"/home/u/.config/foo","workspace_roots":["/checkouts/repo-a"]}' "cursor" "/checkouts/repo-a" "cursor workspace_roots over cwd"
Assert-Cwd '{"session_id":"s","cwd":"/home/u/foo"}' "claude-code" "/home/u/foo" "plain cwd"

Write-Output "cwd ps behavioral probe: ok checks=$script:Checks"
exit 0
