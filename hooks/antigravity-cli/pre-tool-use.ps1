. "$PSScriptRoot\..\lib\ai-memory-hook.ps1"
Invoke-AiMemoryHook -Event "pre-tool-use" -Agent "antigravity-cli"
Write-AiMemoryStdout ('{ "decision": "allow" }' + "`n")
exit 0
