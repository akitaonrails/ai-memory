# Behavioral evidence that the Windows wrapper's volume-token hand-off keeps
# boundary 10m: the host copy of the volume's root bearer is owner-only, so an
# access list inherited from above the data dir does not reach it. The fixture
# grants the built-in Users group (S-1-5-32-545) inherited read on a temp root,
# the way a sandbox group's grant on %LOCALAPPDATA% reaches the file. Mirrors
# tests/hooks/test_spool_ps.ps1 section 10 for the script-side surface that
# writes the hook bearer. Invoked by tests/hooks/test_lib.sh when pwsh is
# available; exits non-zero on any failed assertion.
#
# Two cases: a fresh token dir (created and restricted by the wrapper), and a
# copy that already exists with the inherited grant (replaced, not narrowed:
# the directory keeps its list, as the native writers do for an existing one).
#
# Bite check: with Set-AiMemoryOwnerOnlyAcl reduced to a no-op, both token
# files inherit the Users grant and the assertions below fail.

param([Parameter(Mandatory = $true)] [string] $Wrapper)

$ErrorActionPreference = "Stop"

function Assert-True($value, $label) {
    if (-not $value) { throw "wrapper token ps probe failed: $label" }
}

if (-not ([Environment]::OSVersion.Platform -eq [PlatformID]::Win32NT)) {
    Write-Output "wrapper token ps probe: ok checks=0 (not Windows)"
    exit 0
}

$usersSid = "S-1-5-32-545"
$mySid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value

function Get-ProbeSids([string] $Path) {
    return @((Get-Acl -LiteralPath $Path).Access | ForEach-Object {
        $_.IdentityReference.Translate([Security.Principal.SecurityIdentifier]).Value
    })
}

$root = Join-Path ([IO.Path]::GetTempPath()) ("am-wrapper-" + [Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Force -Path $root | Out-Null
& icacls.exe $root /grant "*${usersSid}:(OI)(CI)R" | Out-Null
Assert-True ($LASTEXITCODE -eq 0) "fixture grant applied"

# Control: an ordinary file under the root does receive the grant, so the
# assertions on the token file below are not vacuous.
$control = Join-Path $root "control.txt"
[IO.File]::WriteAllText($control, "x")
Assert-True ((Get-ProbeSids $control) -contains $usersSid) "control file inherits the Users grant"

# A script rather than a .cmd, so the wrapper's sh -c argument needs no
# cmd.exe quote round-trip: it prints the volume's bearer whatever it is given.
$fakeDocker = Join-Path $root "fake-docker.ps1"
[IO.File]::WriteAllText($fakeDocker, "Write-Output 'VOLUME-ROOT-TOKEN'`nexit 0`n")
# The forwarded command must run somewhere; this stand-in accepts and exits 0.
$fakeNative = Join-Path $root "ai-memory-native.cmd"
[IO.File]::WriteAllText($fakeNative, "@exit /b 0`r`n")

$saved = @{}
foreach ($name in @(
    "LOCALAPPDATA", "AI_MEMORY_DOCKER", "AI_MEMORY_NATIVE_BIN", "AI_MEMORY_AUTH_TOKEN",
    "AI_MEMORY_AUTH__BEARER_TOKEN_FILE", "AI_MEMORY_DATA_DIR", "AI_MEMORY_HOOK_PLATFORM")) {
    $saved[$name] = [Environment]::GetEnvironmentVariable($name)
}

# The wrapper resolves its token path from LOCALAPPDATA at load time, so each
# case points it under the granted root and drives the one path that refreshes
# the host copy.
function Invoke-WrapperInstallHooks([string] $LocalAppData) {
    $env:LOCALAPPDATA = $LocalAppData
    $env:AI_MEMORY_DOCKER = $fakeDocker
    $env:AI_MEMORY_NATIVE_BIN = $fakeNative
    Remove-Item Env:\AI_MEMORY_AUTH_TOKEN -ErrorAction SilentlyContinue
    Remove-Item Env:\AI_MEMORY_AUTH__BEARER_TOKEN_FILE -ErrorAction SilentlyContinue
    Remove-Item Env:\AI_MEMORY_DATA_DIR -ErrorAction SilentlyContinue
    Remove-Item Env:\AI_MEMORY_HOOK_PLATFORM -ErrorAction SilentlyContinue
    $pwsh = (Get-Process -Id $PID).Path
    & $pwsh -NoProfile -ExecutionPolicy Bypass -File $Wrapper install-hooks 2>&1 | Out-Null
    Assert-True ($LASTEXITCODE -eq 0) "wrapper install-hooks exited 0"
}

try {
    # Case 1: a fresh token dir. Both the dir and the file are the wrapper's,
    # so both list only the current account.
    $fresh = Join-Path $root "fresh"
    New-Item -ItemType Directory -Force -Path $fresh | Out-Null
    Invoke-WrapperInstallHooks $fresh

    $tokenDir = Join-Path $fresh "ai-memory"
    $tokenFile = Join-Path $tokenDir "server-token"
    Assert-True (Test-Path -LiteralPath $tokenFile -PathType Leaf) "token file written"
    Assert-True (((Get-Content -LiteralPath $tokenFile -Raw).Trim()) -eq "VOLUME-ROOT-TOKEN") "token round-trips"
    foreach ($path in @($tokenDir, $tokenFile)) {
        $sids = Get-ProbeSids $path
        Assert-True (-not ($sids -contains $usersSid)) "fresh: no Users grant on $path"
        Assert-True ($sids -contains $mySid) "fresh: owner keeps access to $path"
    }
    Assert-True ((Get-Acl -LiteralPath $tokenFile).AreAccessRulesProtected) "fresh: token file does not inherit"
    Assert-True (@(Get-ChildItem -LiteralPath $tokenDir -Filter "*.tmp*" -Force).Count -eq 0) "fresh: no staging file left"

    # Case 2: a copy written before this fix. The file carries the inherited
    # grant until the wrapper replaces it; the existing directory keeps its
    # list, like an existing one on the native side.
    $existing = Join-Path $root "existing"
    New-Item -ItemType Directory -Force -Path $existing | Out-Null
    $existingDir = Join-Path $existing "ai-memory"
    New-Item -ItemType Directory -Force -Path $existingDir | Out-Null
    $existingFile = Join-Path $existingDir "server-token"
    [IO.File]::WriteAllText($existingFile, "stale-token`n")
    Assert-True ((Get-ProbeSids $existingFile) -contains $usersSid) "existing fixture carries the Users grant"

    Invoke-WrapperInstallHooks $existing
    Assert-True (((Get-Content -LiteralPath $existingFile -Raw).Trim()) -eq "VOLUME-ROOT-TOKEN") "existing: token replaced"
    $existingSids = Get-ProbeSids $existingFile
    Assert-True (-not ($existingSids -contains $usersSid)) "existing: no Users grant left on the file"
    Assert-True ($existingSids -contains $mySid) "existing: owner keeps access to the file"
    Assert-True ((Get-ProbeSids $existingDir) -contains $usersSid) "existing: dir is not narrowed"
} finally {
    foreach ($name in $saved.Keys) {
        if ($null -eq $saved[$name]) {
            Remove-Item "Env:\$name" -ErrorAction SilentlyContinue
        } else {
            Set-Item "Env:\$name" $saved[$name]
        }
    }
    Remove-Item -Recurse -Force $root -ErrorAction SilentlyContinue
}

Write-Output "wrapper token ps probe: ok checks=16"
exit 0