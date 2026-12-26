# Behavioral evidence that the Windows wrapper's volume-token hand-off keeps
# boundary 10m: the host copy of the volume's root bearer is owner-only, so an
# access list inherited from above the data dir does not reach it. The fixture
# grants the built-in Users group (S-1-5-32-545) inherited read on a temp root,
# the way a sandbox group's grant on %LOCALAPPDATA% reaches the file. Mirrors
# tests/hooks/test_spool_ps.ps1 section 10 for the script-side surface that
# writes the hook bearer. Invoked by tests/hooks/test_lib.sh when pwsh is
# available; exits non-zero on any failed assertion.
#
# On non-Windows hosts with pwsh installed, exercises the Unix chmod branch of
# Set-AiMemoryOwnerOnlyAcl: created token directories land 0700, token files
# land 0600, existing directories keep their mode, and failed restriction rolls
# back staging paths without exposing or overwriting the token.
#
# Bite check: with Set-AiMemoryOwnerOnlyAcl reduced to a no-op, both token
# files inherit the Users grant (or wide umask) and the assertions below fail.

param([Parameter(Mandatory = $true)] [string] $Wrapper)

$ErrorActionPreference = "Stop"

function Assert-True($value, $label) {
    if (-not $value) { throw "wrapper token ps probe failed: $label" }
}

$isWindowsHost = ([Environment]::OSVersion.Platform -eq [PlatformID]::Win32NT)
$root = Join-Path ([IO.Path]::GetTempPath()) ("am-wrapper-" + [Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Force -Path $root | Out-Null

# A script rather than a .cmd, so no argument needs a cmd.exe quote round-trip.
# The image has no shell (#3124): the wrapper creates a helper container, copies
# the volume's config and bearer out of it with `cp`, and removes it.
$fakeDocker = Join-Path $root "fake-docker.ps1"
[IO.File]::WriteAllText($fakeDocker, @'
switch ($args[0]) {
    "create" { Write-Output "helper-id"; exit 0 }
    "cp" {
        $body = switch ($args[1]) {
            "helper-id:/data/config.toml" { "[auth]`nbearer_token_file = `"auth-tokens/default`"`n" }
            "helper-id:/data/auth-tokens/default" { "VOLUME-ROOT-TOKEN`n" }
            default { exit 2 }
        }
        [IO.File]::WriteAllText($args[2], $body)
        exit 0
    }
    "rm" { exit 0 }
    default { exit 2 }
}
'@)

if ($isWindowsHost) {
    $fakeNative = Join-Path $root "ai-memory-native.cmd"
    [IO.File]::WriteAllText($fakeNative, "@exit /b 0`r`n")
} else {
    $fakeNative = Join-Path $root "ai-memory-native.sh"
    [IO.File]::WriteAllText($fakeNative, "#!/bin/sh`nexit 0`n")
    & chmod 755 $fakeNative
    Assert-True ($LASTEXITCODE -eq 0) "unix fake native chmod 755"
}

$saved = @{}
foreach ($name in @(
    "LOCALAPPDATA", "AI_MEMORY_DOCKER", "AI_MEMORY_NATIVE_BIN", "AI_MEMORY_AUTH_TOKEN",
    "AI_MEMORY_AUTH__BEARER_TOKEN_FILE", "AI_MEMORY_DATA_DIR", "AI_MEMORY_HOOK_PLATFORM",
    "SystemRoot", "PATH")) {
    $saved[$name] = [Environment]::GetEnvironmentVariable($name)
}

function Invoke-WrapperInstallHooksRaw([string] $LocalAppData) {
    $env:LOCALAPPDATA = $LocalAppData
    $env:AI_MEMORY_DOCKER = $fakeDocker
    $env:AI_MEMORY_NATIVE_BIN = $fakeNative
    Remove-Item Env:\AI_MEMORY_AUTH_TOKEN -ErrorAction SilentlyContinue
    Remove-Item Env:\AI_MEMORY_AUTH__BEARER_TOKEN_FILE -ErrorAction SilentlyContinue
    Remove-Item Env:\AI_MEMORY_DATA_DIR -ErrorAction SilentlyContinue
    Remove-Item Env:\AI_MEMORY_HOOK_PLATFORM -ErrorAction SilentlyContinue
    $pwsh = (Get-Process -Id $PID).Path
    & $pwsh -NoProfile -ExecutionPolicy Bypass -File $Wrapper install-hooks 2>&1 | Out-Null
    return $LASTEXITCODE
}

function Invoke-WrapperInstallHooks([string] $LocalAppData) {
    $code = Invoke-WrapperInstallHooksRaw $LocalAppData
    Assert-True ($code -eq 0) "wrapper install-hooks exited 0"
}

function Get-UnixOctalMode([string] $Path) {
    $method = [IO.File].GetMethod("GetUnixFileMode", [type[]]@([string]))
    if ($null -ne $method) {
        $bits = [int]$method.Invoke($null, @($Path)) -band 0x1FF
        return [Convert]::ToString($bits, 8).PadLeft(4, '0')
    }
    $out = (& stat -c '%a' $Path 2>$null)
    if ($LASTEXITCODE -ne 0 -or [string]::IsNullOrWhiteSpace($out)) {
        $out = (& stat -f '%Lp' $Path 2>$null)
    }
    return ([string]$out).Trim().PadLeft(4, '0')
}

try {
    if (-not $isWindowsHost) {
        & chmod 755 $root
        Assert-True ($LASTEXITCODE -eq 0) "unix root chmod 755"

        # Case 1: fresh token dir lands 0700 and token file lands 0600.
        $fresh = Join-Path $root "fresh"
        New-Item -ItemType Directory -Force -Path $fresh | Out-Null
        & chmod 755 $fresh
        Invoke-WrapperInstallHooks $fresh

        $tokenDir = Join-Path $fresh "ai-memory"
        $tokenFile = Join-Path $tokenDir "server-token"
        Assert-True (Test-Path -LiteralPath $tokenFile -PathType Leaf) "unix: token file written"
        Assert-True (((Get-Content -LiteralPath $tokenFile -Raw).Trim()) -eq "VOLUME-ROOT-TOKEN") "unix: token round-trips"
        Assert-True ((Get-UnixOctalMode $tokenDir) -eq "0700") "unix: fresh token dir is 0700"
        Assert-True ((Get-UnixOctalMode $tokenFile) -eq "0600") "unix: fresh token file is 0600"
        Assert-True (@(Get-ChildItem -LiteralPath $fresh -Filter "*.tmp*" -Force).Count -eq 0) "unix: no staging dir left"
        Assert-True (@(Get-ChildItem -LiteralPath $tokenDir -Filter "*.tmp*" -Force).Count -eq 0) "unix: no staging file left"

        # Case 2: existing directory keeps its mode while replaced file lands 0600.
        $existing = Join-Path $root "existing"
        $existingDir = Join-Path $existing "ai-memory"
        New-Item -ItemType Directory -Force -Path $existingDir | Out-Null
        & chmod 750 $existingDir
        $existingFile = Join-Path $existingDir "server-token"
        [IO.File]::WriteAllText($existingFile, "stale-token`n")
        & chmod 644 $existingFile
        Assert-True ((Get-UnixOctalMode $existingFile) -eq "0644") "unix: existing fixture starts 0644"

        Invoke-WrapperInstallHooks $existing
        Assert-True (((Get-Content -LiteralPath $existingFile -Raw).Trim()) -eq "VOLUME-ROOT-TOKEN") "unix: existing token replaced"
        Assert-True ((Get-UnixOctalMode $existingFile) -eq "0600") "unix: replaced token file is 0600"
        Assert-True ((Get-UnixOctalMode $existingDir) -eq "0750") "unix: existing dir mode preserved"

        # Case 3: failed restriction rolls back staging dir and staging file.
        $failBin = Join-Path $root "fail-bin"
        New-Item -ItemType Directory -Force -Path $failBin | Out-Null
        $fakeChmod = Join-Path $failBin "chmod"
        [IO.File]::WriteAllText($fakeChmod, "#!/bin/sh`nexit 1`n")
        & chmod 755 $fakeChmod
        $savedPath = $env:PATH
        try {
            $env:PATH = "${failBin}:$savedPath"

            $unrestrictable = Join-Path $root "unrestrictable"
            New-Item -ItemType Directory -Force -Path $unrestrictable | Out-Null
            $dirCode = Invoke-WrapperInstallHooksRaw $unrestrictable
            Assert-True ($dirCode -ne 0) "unix: failed dir restriction exits non-zero"
            Assert-True (-not (Test-Path -LiteralPath (Join-Path $unrestrictable "ai-memory"))) "unix: failed dir restriction leaves no token dir"
            Assert-True (@(Get-ChildItem -LiteralPath $unrestrictable -Filter "*.tmp*" -Force).Count -eq 0) "unix: failed dir restriction cleans staging dir"

            [IO.File]::WriteAllText($existingFile, "stale-token`n")
            $fileCode = Invoke-WrapperInstallHooksRaw $existing
            Assert-True ($fileCode -ne 0) "unix: failed file restriction exits non-zero"
            Assert-True (((Get-Content -LiteralPath $existingFile -Raw).Trim()) -eq "stale-token") "unix: failed file restriction leaves existing token untouched"
            Assert-True (@(Get-ChildItem -LiteralPath $existingDir -Filter "*.tmp*" -Force).Count -eq 0) "unix: failed file restriction cleans staging file"
        } finally {
            $env:PATH = $savedPath
        }

        Write-Output "wrapper token ps probe: ok checks=16 (unix)"
        exit 0
    }

    $usersSid = "S-1-5-32-545"
    $mySid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value

    function Get-ProbeSids([string] $Path) {
        return @((Get-Acl -LiteralPath $Path).Access | ForEach-Object {
            $_.IdentityReference.Translate([Security.Principal.SecurityIdentifier]).Value
        })
    }

    & icacls.exe $root /grant "*${usersSid}:(OI)(CI)R" | Out-Null
    Assert-True ($LASTEXITCODE -eq 0) "fixture grant applied"

    # Control: an ordinary file under the root does receive the grant, so the
    # assertions on the token file below are not vacuous.
    $control = Join-Path $root "control.txt"
    [IO.File]::WriteAllText($control, "x")
    Assert-True ((Get-ProbeSids $control) -contains $usersSid) "control file inherits the Users grant"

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
    Assert-True (@(Get-ChildItem -LiteralPath $fresh -Filter "*.tmp*" -Force).Count -eq 0) "fresh: no staging dir left"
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

    # Case 3: failed restriction leaves no wide token dir or staging file.
    $savedSystemRoot = $env:SystemRoot
    try {
        $env:SystemRoot = Join-Path $root "no-such-windows"
        $unrestrictable = Join-Path $root "unrestrictable"
        New-Item -ItemType Directory -Force -Path $unrestrictable | Out-Null
        $dirCode = Invoke-WrapperInstallHooksRaw $unrestrictable
        Assert-True ($dirCode -ne 0) "failed dir restriction exits non-zero"
        Assert-True (-not (Test-Path -LiteralPath (Join-Path $unrestrictable "ai-memory"))) "failed dir restriction leaves no token dir"
        Assert-True (@(Get-ChildItem -LiteralPath $unrestrictable -Filter "*.tmp*" -Force).Count -eq 0) "failed dir restriction cleans staging dir"

        [IO.File]::WriteAllText($existingFile, "stale-token`n")
        $fileCode = Invoke-WrapperInstallHooksRaw $existing
        Assert-True ($fileCode -ne 0) "failed file restriction exits non-zero"
        Assert-True (((Get-Content -LiteralPath $existingFile -Raw).Trim()) -eq "stale-token") "failed file restriction leaves existing token untouched"
        Assert-True (@(Get-ChildItem -LiteralPath $existingDir -Filter "*.tmp*" -Force).Count -eq 0) "failed file restriction cleans staging file"
    } finally {
        $env:SystemRoot = $savedSystemRoot
    }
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

Write-Output "wrapper token ps probe: ok checks=23"
exit 0
