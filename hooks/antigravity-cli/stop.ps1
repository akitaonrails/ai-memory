. "$PSScriptRoot\..\lib\ai-memory-hook.ps1"
Invoke-AiMemoryHook -Event "stop" -Agent "antigravity-cli"
Write-AiMemoryStdout ('{"decision":""}' + "`n")
exit 0
