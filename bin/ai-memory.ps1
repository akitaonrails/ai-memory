# ai-memory.ps1 - Windows PowerShell wrapper for the Docker image.
#
# This mirrors bin/ai-memory for Windows users who run Docker Desktop.
# It forwards CLI commands into the Linux container with the user's home
# directory mounted at /host-home and the current project mounted at /work.
#
# The wrapper tells the Linux container to render Windows PowerShell hook
# commands that point at the host's staged .ps1 scripts.
#
# Managed launch commands (run, show, continue, resume, workstreams,
# rename-workstream) never enter the container: they run through the
# native Windows client instead, mirroring the intercept bin/ai-memory
# does (see the native-host branch below).
[CmdletBinding()]
param(
    [Parameter(ValueFromRemainingArguments = $true)]
    [string[]]$CommandArgs
)

$ErrorActionPreference = "Stop"

function Get-EnvOrDefault {
    param(
        [Parameter(Mandatory = $true)][string]$Name,
        [Parameter(Mandatory = $true)][string]$Default
    )
    $value = [Environment]::GetEnvironmentVariable($Name)
    if ([string]::IsNullOrWhiteSpace($value)) {
        return $Default
    }
    return $value
}

# Resolve the real subcommand, skipping the global options that may precede
# it. Skip separate values too so they are not mistaken for subcommands.
function Get-WrapperSubcommandIndex {
    param([string[]]$WrapperArgs)

    $Index = 0
    $WrapperLanguage = $null
    while ($Index -lt $WrapperArgs.Count) {
        $Arg = $WrapperArgs[$Index]
        if ($Arg -ceq "--language" -or $Arg -clike "--language=*") {
            if ($null -ne $WrapperLanguage) {
                return -1
            }
            if ($Arg -ceq "--language") {
                $Index += 1
                if ($Index -ge $WrapperArgs.Count) {
                    return -1
                }
                $WrapperLanguage = $WrapperArgs[$Index]
            } else {
                $WrapperLanguage = $Arg.Substring("--language=".Length)
            }
            if ([string]::IsNullOrEmpty($WrapperLanguage) -or $WrapperLanguage.StartsWith("-")) {
                return -1
            }
            $Index += 1
        } elseif ($Arg -ceq "--config" -or $Arg -ceq "--data-dir") {
            if ($Index + 1 -ge $WrapperArgs.Count -or
                [string]::IsNullOrEmpty($WrapperArgs[$Index + 1]) -or
                ($WrapperArgs[$Index + 1].Length -gt 1 -and
                    $WrapperArgs[$Index + 1].StartsWith("-"))) {
                return -1
            }
            $Index += 2
        } elseif ($Arg -clike "--config=*" -or $Arg -clike "--data-dir=*") {
            if ($Arg.EndsWith("=")) {
                return -1
            }
            $Index += 1
        } elseif ($Arg.StartsWith("-")) {
            # Leave unknown and malformed options to the CLI parser.
            return -1
        } else {
            # Only upgrade bypasses the CLI parser. Match Language::from_str
            # so an unsupported locale cannot trigger an image pull.
            if ($Arg -ceq "upgrade" -and $WrapperLanguage -and
                $WrapperLanguage.Trim() -notmatch '^(c|posix|(en|pt|es|tr)([-_].*)?)([.@].*)?$') {
                return -1
            }
            return $Index
        }
    }
    return -1
}

function Get-WrapperSubcommand {
    param([string[]]$WrapperArgs)

    $SubIndex = Get-WrapperSubcommandIndex $WrapperArgs
    if ($SubIndex -ge 0) {
        return $WrapperArgs[$SubIndex]
    }
    return ""
}

$Image = Get-EnvOrDefault "AI_MEMORY_IMAGE" "akitaonrails/ai-memory:latest"
$Docker = Get-EnvOrDefault "AI_MEMORY_DOCKER" "docker"
$DataVolume = Get-EnvOrDefault "AI_MEMORY_DATA_VOLUME" "ai-memory-data"

# Managed launch/discovery commands execute on the host: checkouts, harness
# CLIs and native transcript stores are host resources the Linux helper
# container cannot see (it has no claude/codex). Mirror the intercept in
# bin/ai-memory (the same six subcommands, kept in sync by tests) and run
# them through the native Windows client. These commands never touch the
# container engine, so this branch sits above the engine check below.
$NativeHostCommands = @(
    "run",
    "show",
    "continue",
    "resume",
    "workstreams",
    "rename-workstream"
)

# Resolve the native client: AI_MEMORY_NATIVE_BIN wins when it exists,
# otherwise the documented install location: install.ps1 (docs/windows.md,
# Scenario C) unpacks the release zip to %LOCALAPPDATA%\Programs\ai-memory.
function Get-NativeHostBin {
    $Explicit = [Environment]::GetEnvironmentVariable("AI_MEMORY_NATIVE_BIN")
    if (-not [string]::IsNullOrWhiteSpace($Explicit)) {
        if (-not (Test-Path -LiteralPath $Explicit -PathType Leaf)) {
            Write-Error "ai-memory: AI_MEMORY_NATIVE_BIN does not point at an existing ai-memory.exe: $Explicit"
            exit 127
        }
        $Resolved = [IO.Path]::GetFullPath($Explicit)
        # Handing the wrapper itself back as the client would recurse through
        # this same intercept forever (bin/ai-memory refuses its own path too).
        foreach ($SelfPath in @($PSCommandPath, (Join-Path $PSScriptRoot "ai-memory.cmd"))) {
            if ($SelfPath -and (Test-Path -LiteralPath $SelfPath -PathType Leaf) -and
                ([IO.Path]::GetFullPath($SelfPath) -ieq $Resolved)) {
                Write-Error "ai-memory: AI_MEMORY_NATIVE_BIN points at the container wrapper itself; point it at the native release ai-memory.exe"
                exit 127
            }
        }
        return $Resolved
    }
    if ($env:LOCALAPPDATA) {
        $DefaultBin = Join-Path (Join-Path $env:LOCALAPPDATA "Programs") "ai-memory\ai-memory.exe"
        if (Test-Path -LiteralPath $DefaultBin -PathType Leaf) {
            return $DefaultBin
        }
        $Expected = $DefaultBin
    } else {
        $Expected = "%LOCALAPPDATA%\Programs\ai-memory\ai-memory.exe"
    }
    Write-Error "ai-memory: the native host client was not found (expected at $Expected). Managed launch commands (run, show, continue, resume, workstreams, rename-workstream) execute host harnesses through the native Windows client, not the Linux helper container. Install it with: irm https://github.com/akitaonrails/ai-memory/releases/latest/download/install.ps1 | iex (docs/windows.md), or point AI_MEMORY_NATIVE_BIN at an existing ai-memory.exe."
    exit 127
}

$VolumeTokenFile = if ($env:LOCALAPPDATA) {
    Join-Path (Join-Path $env:LOCALAPPDATA "ai-memory") "server-token"
} else {
    Join-Path (Join-Path (Join-Path $HOME ".local") "share") (Join-Path "ai-memory" "server-token")
}

function Test-AiMemoryWindows {
    return ([Environment]::OSVersion.Platform -eq [PlatformID]::Win32NT)
}

# Windows has no mode bits for 0600, so a new file takes the access list of the
# folder it is created in. A read grant above %LOCALAPPDATA% (a sandbox group,
# say) would then reach the bearer this wrapper copies there, and a spooled or
# configured hook entry carries that bearer. The POSIX wrapper writes the same
# copy under `umask 077`; mirror the native writer
# (`path_util::restrict_to_owner`) and the hook bundle's
# `New-AiMemoryPrivateDirectory` here, so the copy is owner-only on both
# platforms (docs/security-boundaries.md row 10m). The account is named by SID,
# so the grant does not depend on the display language. Fail closed: the caller
# removes a token it cannot restrict rather than leave it readable.
function Set-AiMemoryOwnerOnlyAcl {
    param(
        [Parameter(Mandatory = $true)][string]$Path,
        [Parameter(Mandatory = $true)][bool]$Directory
    )
    if (-not (Test-AiMemoryWindows)) {
        $Mode = if ($Directory) { "700" } else { "600" }
        if (-not (Get-Command chmod -ErrorAction SilentlyContinue)) {
            throw "ai-memory: chmod not found; could not restrict $Path to the current account"
        }
        & chmod $Mode $Path 2>$null
        if ($LASTEXITCODE -ne 0) {
            throw "ai-memory: could not restrict $Path to the current account"
        }
        return
    }
    $Sid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
    if ($Sid -notmatch '^S-1-\d+(-\d+)+$') { throw "unexpected account SID" }
    $Grant = if ($Directory) { "*${Sid}:(OI)(CI)F" } else { "*${Sid}:F" }
    # System32 explicitly, so a Git for Windows or MSYS2 tool earlier on PATH
    # cannot shadow icacls.
    $Icacls = if ($env:SystemRoot) {
        Join-Path $env:SystemRoot "System32\icacls.exe"
    } else {
        "icacls.exe"
    }
    & $Icacls $Path /inheritance:r /grant:r $Grant /q | Out-Null
    if ($LASTEXITCODE -ne 0) {
        throw "ai-memory: could not restrict $Path to the current account"
    }
}

function Test-VolumeTokenApplies {
    if (-not [string]::IsNullOrEmpty([Environment]::GetEnvironmentVariable("AI_MEMORY_AUTH_TOKEN")) -or
        -not [string]::IsNullOrEmpty([Environment]::GetEnvironmentVariable("AI_MEMORY_AUTH__BEARER_TOKEN_FILE"))) {
        return $false
    }
    return -not ($env:AI_MEMORY_DATA_DIR -and
        (Test-Path -LiteralPath $env:AI_MEMORY_DATA_DIR -PathType Container))
}

function Use-VolumeToken {
    if ((Test-VolumeTokenApplies) -and
        (Test-Path -LiteralPath $VolumeTokenFile -PathType Leaf) -and
        (Get-Item -LiteralPath $VolumeTokenFile).Length -gt 0) {
        $env:AI_MEMORY_AUTH__BEARER_TOKEN_FILE = $VolumeTokenFile
    }
}

# Refresh once during native hook setup. Managed launches stay independent of
# the container engine and reuse this host copy, matching the POSIX wrapper.
function Update-VolumeToken {
    if (-not (Test-VolumeTokenApplies)) {
        return
    }
    if (-not (Get-Command $Docker -ErrorAction SilentlyContinue)) {
        Use-VolumeToken
        return
    }
    # The image has no shell (#3124), so the files are read with `cp` from a
    # created, never-started helper container instead of `cat` inside one. The
    # staging folder is restricted before anything is copied into it.
    $Stage = Join-Path ([IO.Path]::GetTempPath()) ("ai-memory-token-" + [Guid]::NewGuid().ToString("N"))
    # A folder it cannot restrict fails closed, like the copy below.
    [IO.Directory]::CreateDirectory($Stage) | Out-Null
    try {
        Set-AiMemoryOwnerOnlyAcl -Path $Stage -Directory $true
    } catch {
        Remove-Item -LiteralPath $Stage -Recurse -Force -ErrorAction SilentlyContinue
        throw
    }
    $Container = $null
    $Token = ""
    $Succeeded = $false
    $PreviousErrorAction = $ErrorActionPreference
    $ErrorActionPreference = "SilentlyContinue"
    try {
        $Container = [string](@(& $Docker create -v "${DataVolume}:/data:ro" $Image 2>$null) |
            Where-Object { -not [string]::IsNullOrWhiteSpace([string]$_) } | Select-Object -Last 1)
        $Container = $Container.Trim()
        $Succeeded = ($LASTEXITCODE -eq 0) -and $Container
        if ($Succeeded) {
            $ConfigCopy = Join-Path $Stage "config.toml"
            $TokenCopy = Join-Path $Stage "token"
            & $Docker cp "${Container}:/data/config.toml" $ConfigCopy 2>$null | Out-Null
            if (($LASTEXITCODE -eq 0) -and (Test-Path -LiteralPath $ConfigCopy -PathType Leaf) -and
                (Select-String -LiteralPath $ConfigCopy -Quiet -Pattern '^[ \t]*bearer_token_file[ \t]*=[ \t]*"auth-tokens/default"')) {
                & $Docker cp "${Container}:/data/auth-tokens/default" $TokenCopy 2>$null | Out-Null
                if (($LASTEXITCODE -eq 0) -and (Test-Path -LiteralPath $TokenCopy -PathType Leaf)) {
                    $Token = [IO.File]::ReadAllText($TokenCopy)
                }
            }
        }
    } catch {
        $Succeeded = $false
    } finally {
        if ($Container) {
            & $Docker rm -f $Container 2>$null | Out-Null
        }
        Remove-Item -LiteralPath $Stage -Recurse -Force -ErrorAction SilentlyContinue
        $ErrorActionPreference = $PreviousErrorAction
    }
    if (-not $Succeeded) {
        Use-VolumeToken
        return
    }
    $Token = ([string]$Token).Trim()
    if ([string]::IsNullOrEmpty($Token)) {
        Remove-Item -LiteralPath $VolumeTokenFile -Force -ErrorAction SilentlyContinue
        return
    }
    $TokenDir = Split-Path -Parent $VolumeTokenFile
    if (-not (Test-Path -LiteralPath $TokenDir -PathType Container)) {
        $TokenParent = Split-Path -Parent $TokenDir
        if ($TokenParent -and -not (Test-Path -LiteralPath $TokenParent -PathType Container)) {
            [IO.Directory]::CreateDirectory($TokenParent) | Out-Null
        }
        $StageDir = "$TokenDir.tmp.$PID.$([Guid]::NewGuid().ToString('N'))"
        [IO.Directory]::CreateDirectory($StageDir) | Out-Null
        try {
            Set-AiMemoryOwnerOnlyAcl -Path $StageDir -Directory $true
            try {
                [IO.Directory]::Move($StageDir, $TokenDir)
            } catch {
                if (-not (Test-Path -LiteralPath $TokenDir -PathType Container)) {
                    throw
                }
                [IO.Directory]::Delete($StageDir)
            }
        } catch {
            if (Test-Path -LiteralPath $StageDir) {
                Remove-Item -LiteralPath $StageDir -Recurse -Force -ErrorAction SilentlyContinue
            }
            throw
        }
    }
    $Temporary = "$VolumeTokenFile.tmp.$PID.$([Guid]::NewGuid().ToString('N'))"
    # Open exclusively, restrict, then write: FileShare::None blocks concurrent
    # data readers before inheritance is stripped (icacls uses READ_CONTROL |
    # WRITE_DAC, which works while the stream is open), and chmod 600 restricts
    # the open inode on Unix before any token byte is written. An existing copy
    # is replaced by the move, so one written before this fix loses its
    # inherited grant too. A restriction failure removes the staging file.
    $Stream = $null
    try {
        $Stream = [IO.FileStream]::new(
            $Temporary,
            [IO.FileMode]::CreateNew,
            [IO.FileAccess]::Write,
            [IO.FileShare]::None
        )
        Set-AiMemoryOwnerOnlyAcl -Path $Temporary -Directory $false
        $Bytes = [Text.UTF8Encoding]::new($false).GetBytes("$Token`n")
        $Stream.Write($Bytes, 0, $Bytes.Length)
        $Stream.Flush($true)
        $Stream.Dispose()
        $Stream = $null
        Move-Item -Force -LiteralPath $Temporary -Destination $VolumeTokenFile
    } catch {
        if ($null -ne $Stream) {
            $Stream.Dispose()
        }
        Remove-Item -LiteralPath $Temporary -Force -ErrorAction SilentlyContinue
        throw
    }
    Use-VolumeToken
}

if ((Get-WrapperSubcommand $CommandArgs) -in $NativeHostCommands) {
    $NativeBin = Get-NativeHostBin
    Use-VolumeToken
    # The intercepted commands run on the host, so AI_MEMORY_SERVER_URL is
    # inherited untouched: the client's own default (http://127.0.0.1:49374)
    # already reaches the port Docker Desktop publishes there; an explicit
    # value wins, the same precedence bin/ai-memory gives its native host
    # commands. The host.docker.internal alias is only for the helper
    # container path below.
    #
    # Hooks and MCP keep the wiring install-hooks/install-mcp rendered through
    # the container (windows-platform entries). A native-side autowire would
    # re-render them around this separately installed client, and could not
    # read the named volume's auth token from the host either, so run must
    # not rewire harness config unless the operator opted in (#1545).
    if ($null -eq [Environment]::GetEnvironmentVariable("AI_MEMORY_RUN_AUTOWIRE")) {
        $env:AI_MEMORY_RUN_AUTOWIRE = "false"
    }
    & $NativeBin @CommandArgs
    exit $LASTEXITCODE
}

if ((Get-WrapperSubcommand $CommandArgs) -eq "install-hooks" -and
    [string]::IsNullOrEmpty([Environment]::GetEnvironmentVariable("AI_MEMORY_HOOK_PLATFORM"))) {
    $NativeBin = Get-NativeHostBin
    Update-VolumeToken
    & $NativeBin @CommandArgs
    exit $LASTEXITCODE
}

if (-not (Get-Command $Docker -ErrorAction SilentlyContinue)) {
    Write-Error "Could not find Docker command '$Docker'. Install Docker Desktop or set AI_MEMORY_DOCKER."
    exit 127
}

if ((Get-WrapperSubcommand $CommandArgs) -ceq "upgrade") {
    & $Docker pull $Image
    if ($LASTEXITCODE -ne 0) {
        exit $LASTEXITCODE
    }
    # Pulling the image refreshes only one of three pieces. The wrapper
    # scripts are refreshed by re-running the Scenario B install snippet in
    # docs/windows.md, and the native client used by run/show/... upgrades
    # itself with its own subcommand (docs/windows.md, Scenario C).
    Write-Output "Refreshed the container image only."
    Write-Output "  wrapper scripts: re-run the install snippet in docs/windows.md (Scenario B)"
    Write-Output "  native client:   ai-memory.exe upgrade (docs/windows.md, Scenario C)"
    exit 0
}

# Windows PowerShell can leave an 8.3 prefix in place if the agent has
# not created its directory yet. Expand the nearest parent that resolves
# and keep the missing suffix. This does not create directories.
function Get-ExpandedAgentPath([string]$Path) {
    $FullPath = [IO.Path]::GetFullPath($Path)
    if ([IO.Path]::DirectorySeparatorChar -eq '\' -and $FullPath.Contains('~')) {
        $Parent = [IO.Path]::GetDirectoryName($FullPath)
        while ($Parent -and $Parent.Contains('~')) {
            $Expanded = [IO.Path]::GetFullPath($Parent)
            if ($Expanded -cne $Parent) {
                return $Expanded + $FullPath.Substring($Parent.Length)
            }
            $Parent = [IO.Path]::GetDirectoryName($Parent)
        }
    }
    return $FullPath
}

# Resolve-Path keeps an 8.3 short name (C:\Users\RUNNER~1) that the paths
# compared with home below have already expanded; GetFullPath expands it too.
$HomePath = [IO.Path]::GetFullPath((Resolve-Path -LiteralPath $HOME).Path)
# Compare the working directory in the same spelling as home. Leave
# provider-qualified locations alone.
$WorkPath = (Get-Location).Path
if ([IO.Path]::IsPathRooted($WorkPath)) {
    try { $WorkPath = [IO.Path]::GetFullPath($WorkPath) } catch { }
}
$HookHostRoot = ($HomePath -replace '\\', '/') + "/.local/share/ai-memory/hooks"

$HomeRoot = $HomePath.TrimEnd([char[]]@('/', '\'))
$HomePrefix = $HomeRoot + [IO.Path]::DirectorySeparatorChar
$InsideHome = $WorkPath.Equals($HomeRoot, [StringComparison]::OrdinalIgnoreCase) -or
    $WorkPath.StartsWith($HomePrefix, [StringComparison]::OrdinalIgnoreCase)
$ScopeMountArgs = @()
if ($InsideHome) {
    $ScopeSuffix = if ($WorkPath.Length -eq $HomeRoot.Length) {
        ""
    } else {
        $WorkPath.Substring($HomeRoot.Length) -replace '\\', '/'
    }
    $ScopeCwd = "/host-home$ScopeSuffix"
} else {
    $ScopeRoot = $WorkPath
    if (Get-Command git -ErrorAction SilentlyContinue) {
        # Probe for the repo root, but never let git's "not a git
        # repository" message abort the wrapper. Under this script's
        # $ErrorActionPreference = 'Stop', Windows PowerShell 5.1 turns a
        # REDIRECTED native stderr (the 2>$null below) into a *terminating*
        # error, so running `status` outside a repo crashed the wrapper
        # (#591). Suppress locally, gate on the exit code, and restore. The
        # unredirected `& $Docker` calls are unaffected, which is why only
        # this probe tripped it.
        $PrevErrorAction = $ErrorActionPreference
        $ErrorActionPreference = 'SilentlyContinue'
        try {
            $DetectedScopeRoot = (& git -C $WorkPath rev-parse --show-toplevel 2>$null)
            if ($LASTEXITCODE -eq 0 -and -not [string]::IsNullOrWhiteSpace($DetectedScopeRoot)) {
                $ScopeRoot = [IO.Path]::GetFullPath($DetectedScopeRoot.Trim())
            }
        } finally {
            $ErrorActionPreference = $PrevErrorAction
        }
    }
    $ScopeRoot = $ScopeRoot.TrimEnd([char[]]@('/', '\'))
    $ScopePrefix = $ScopeRoot + [IO.Path]::DirectorySeparatorChar
    if ($WorkPath.Equals($ScopeRoot, [StringComparison]::OrdinalIgnoreCase)) {
        $ScopeSuffix = ""
    } elseif ($WorkPath.StartsWith($ScopePrefix, [StringComparison]::OrdinalIgnoreCase)) {
        $ScopeSuffix = $WorkPath.Substring($ScopeRoot.Length) -replace '\\', '/'
    } else {
        $ScopeRoot = $WorkPath
        $ScopeSuffix = ""
    }
    $ScopeMountArgs = @("-v", "${ScopeRoot}:/scope:ro")
    $ScopeCwd = "/scope$ScopeSuffix"
}

$DockerArgs = @("run", "--rm", "-i")
# Keep stdin attached in every mode. `AI_MEMORY_NO_TTY` suppresses only the
# pseudo-terminal allocation.
if (-not $env:AI_MEMORY_NO_TTY -and -not [Console]::IsInputRedirected -and -not [Console]::IsOutputRedirected) {
    $DockerArgs += "-t"
}

$DockerArgs += @(
    "-v", "${HomePath}:/host-home",
    "-v", "${WorkPath}:/work",
    "-w", "/work",
    "-e", "HOME=/host-home",
    "-e", "AI_MEMORY_HOST_CWD=$WorkPath",
    "-e", "AI_MEMORY_SCOPE_CWD=$ScopeCwd",
    "-e", "AI_MEMORY_DATA_DIR=/data",
    "-e", "AI_MEMORY_HOOK_PLATFORM=windows",
    "-e", "AI_MEMORY_HOOKS_HOST_ROOT=$HookHostRoot"
)
$DockerArgs += $ScopeMountArgs

if ($env:AI_MEMORY_DATA_DIR -and (Test-Path -LiteralPath $env:AI_MEMORY_DATA_DIR -PathType Container)) {
    $DataPath = (Resolve-Path -LiteralPath $env:AI_MEMORY_DATA_DIR).Path
    $DockerArgs += @("-v", "${DataPath}:/data")
} else {
    $DockerArgs += @("-v", "${DataVolume}:/data")
}

# Path-valued agent relocation variables (and the two Vertex AI credential
# paths) whose host path lies under $HomeRoot
# must be rewritten to /host-home/... inside the Linux helper container (where
# $HomePath is mounted at /host-home, not at C:\Users\...). Name-only relocation
# variables (OMP_PROFILE, PI_PROFILE, PI_CONFIG_DIR, HERMES_DATA_DIR_SUFFIX) and
# already-slash-rooted container paths stay untouched.
$HomeMappedRelocationVars = @(
    "CLAUDE_CONFIG_DIR",
    "CODEX_HOME",
    "COPILOT_HOME",
    "GEMINI_CLI_HOME",
    "GROK_HOME",
    "JUNIE_HOME",
    "KIMI_CODE_HOME",
    "KIRO_HOME",
    "HERMES_HOME",
    "PRIME_AGENT_CODING_AGENT_DIR",
    "CLINE_MCP_SETTINGS_PATH",
    "MINIMAX_DATA_DIR",
    "ATOMCODE_HOME",
    "QWEN_HOME",
    "QWEN_RUNTIME_DIR",
    "PI_CODING_AGENT_DIR",
    "GOOGLE_APPLICATION_CREDENTIALS",
    "CLOUDSDK_CONFIG"
)

foreach ($Name in @(
    "AI_MEMORY_LANGUAGE",
    "AI_MEMORY_SERVER_URL",
    "AI_MEMORY_AUTH_TOKEN",
    "AI_MEMORY_LLM_PROVIDER",
    "AI_MEMORY_LLM_MODEL",
    "AI_MEMORY_LLM_BASE_URL",
    "AI_MEMORY_LLM_COMPAT_STREAM",
    "AI_MEMORY_LLM_API_KEY_FILE",
    "AI_MEMORY_COPILOT_CLIENT_ID",
    "AI_MEMORY_EMBEDDING_PROVIDER",
    "AI_MEMORY_EMBEDDING_MODEL",
    "AI_MEMORY_EMBEDDING_BASE_URL",
    "AI_MEMORY_EMBEDDING_DIM",
    "AI_MEMORY_ALLOWED_HOSTS",
    "AI_MEMORY_WORKSTREAM_ID",
    "AI_MEMORY_MESSAGING__ENVIRONMENT",
    "CLAUDE_CONFIG_DIR",
    "CODEX_HOME",
    "COPILOT_HOME",
    "GEMINI_CLI_HOME",
    "GROK_HOME",
    "JUNIE_HOME",
    "KIMI_CODE_HOME",
    "KIRO_HOME",
    "HERMES_HOME",
    "HERMES_DATA_DIR_SUFFIX",
    "PRIME_AGENT_CODING_AGENT_DIR",
    "CLINE_MCP_SETTINGS_PATH",
    "MINIMAX_DATA_DIR",
    "ATOMCODE_HOME",
    "QWEN_HOME",
    "QWEN_RUNTIME_DIR",
    "OMP_PROFILE",
    "PI_PROFILE",
    "PI_CODING_AGENT_DIR",
    "PI_CONFIG_DIR",
    "CLAUDE_CODE_SESSION_ID",
    "MUSE_SESSION_ID",
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_OAUTH_TOKEN",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "OPENAI_API_KEY",
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "GOOGLE_APPLICATION_CREDENTIALS",
    "GOOGLE_CLOUD_PROJECT",
    "GOOGLE_CLOUD_LOCATION",
    "CLOUDSDK_CONFIG",
    "COPILOT_GITHUB_TOKEN",
    "GITHUB_COPILOT_API_TOKEN",
    "COPILOT_API_URL",
    "VOYAGE_API_KEY",
    "LLM_API_KEY",
    "EMBEDDING_API_KEY",
    "OPENCODE_API_KEY",
    "AWS_BEARER_TOKEN_BEDROCK",
    "AWS_REGION",
    "AWS_DEFAULT_REGION",
    "RUST_LOG"
)) {
    $Value = [Environment]::GetEnvironmentVariable($Name)
    if (-not [string]::IsNullOrEmpty($Value)) {
        $TrimmedValue = $Value.Trim()
        if ($Name -in $HomeMappedRelocationVars -and
            -not [string]::IsNullOrEmpty($TrimmedValue) -and
            $TrimmedValue -cne "/host-home" -and
            -not $TrimmedValue.StartsWith("/host-home/") -and
            ($HomeRoot.StartsWith("/") -or -not $TrimmedValue.StartsWith("/"))) {
            $NormalizedReloc = if ([IO.Path]::DirectorySeparatorChar -eq '\') {
                $TrimmedValue -replace '/', '\'
            } else {
                $TrimmedValue
            }
            if ($NormalizedReloc -match '^[A-Za-z]:[\\/]' -or
                ($HomeRoot.StartsWith("/") -and $NormalizedReloc.StartsWith("/"))) {
                try {
                    $NormalizedReloc = Get-ExpandedAgentPath $NormalizedReloc
                } catch {
                    # Leave unparseable paths untouched.
                }
            }
            while ($NormalizedReloc.Length -gt $HomeRoot.Length -and
                ($NormalizedReloc.EndsWith("/") -or $NormalizedReloc.EndsWith("\"))) {
                $NormalizedReloc = $NormalizedReloc.Substring(0, $NormalizedReloc.Length - 1)
            }
            $RelocComparison = if ([IO.Path]::DirectorySeparatorChar -eq '\') {
                [StringComparison]::OrdinalIgnoreCase
            } else {
                [StringComparison]::Ordinal
            }
            if ($NormalizedReloc.Equals($HomeRoot, $RelocComparison)) {
                $DockerArgs += @("-e", "$Name=/host-home")
                continue
            }
            if ($NormalizedReloc.StartsWith($HomePrefix, $RelocComparison)) {
                $RelocSuffix = $NormalizedReloc.Substring($HomeRoot.Length) -replace '\\', '/'
                $DockerArgs += @("-e", "$Name=/host-home$RelocSuffix")
                continue
            }
        }
        $DockerArgs += @("-e", $Name)
    }
}

# Presence-based, not non-empty-based like the loop above: an operator sets
# one of these to the empty string to deliberately clear a
# config.toml-configured prefix without editing the file (see
# Config::load's figment overlay), and a present-but-empty value must reach
# the container for that to work -- `IsNullOrEmpty` above would drop it,
# making the wrapper indistinguishable from the variable never having been
# set at all. `GetEnvironmentVariable` returns `$null` only when the
# variable is truly unset, and `""` when it is set-but-empty, so a `-ne
# $null` check is exactly the presence test needed here.
#
# An operator's own `$env:NAME = ''` additionally needs PowerShell 7.5+
# (first built on .NET 9) to leave a set-but-empty variable rather than
# deleting it; not exercised on a real pwsh runtime.
# https://learn.microsoft.com/en-us/dotnet/api/system.environment.setenvironmentvariable
# https://learn.microsoft.com/en-us/powershell/scripting/whats-new/what-s-new-in-powershell-75
foreach ($Name in @(
    "AI_MEMORY_EMBEDDING_QUERY_PREFIX",
    "AI_MEMORY_EMBEDDING_DOCUMENT_PREFIX"
)) {
    if ($null -ne [Environment]::GetEnvironmentVariable($Name)) {
        $DockerArgs += @("-e", $Name)
    }
}

# Docker Desktop gives Windows no host networking for Linux containers, so a
# thin-client command (status, search, bootstrap, ...) reaches the loopback-
# published server from this helper container through Docker Desktop's host
# alias; 127.0.0.1 would mean the helper container itself and the call dies
# with "Connection refused". But install-mcp/install-hooks/setup-agent RENDER
# the URL into the *host* agent config, and host.docker.internal does NOT
# resolve on the Windows host: baking it in silently breaks MCP and every
# capture hook. So for those commands leave AI_MEMORY_SERVER_URL unset, letting
# the CLI render its host-reachable default (http://127.0.0.1:49374).
# (issue #107)
$RendersHostConfig = (Get-WrapperSubcommand $CommandArgs) -in @(
    "install-mcp",
    "install-hooks",
    "setup-agent"
)
if (-not $RendersHostConfig -and
    [string]::IsNullOrEmpty([Environment]::GetEnvironmentVariable("AI_MEMORY_SERVER_URL"))) {
    $DockerArgs += @("-e", "AI_MEMORY_SERVER_URL=http://host.docker.internal:49374")
}

$ForwardedArgs = @($CommandArgs)
$ArchiveMountArgs = @()
$ExpectedHostArchive = $null
$SubcommandIndex = Get-WrapperSubcommandIndex $ForwardedArgs
$ResolvedSubcommand = if ($SubcommandIndex -ge 0) { $ForwardedArgs[$SubcommandIndex] } else { "" }
$ArchiveMode = if ($ResolvedSubcommand -in @("backup", "backup-agents", "export-okf")) {
    "write"
} elseif ($ResolvedSubcommand -in @("restore", "restore-agents")) {
    "read"
} else {
    ""
}
if (-not [string]::IsNullOrEmpty($ArchiveMode)) {
    $ArchiveOptFound = $false
    $ArchiveArgIndex = -1
    $ArchiveRewritePrefix = ""
    $ArchiveRawPath = ""
    $ArchiveSkipRewrite = $false
    $ArchiveDryRun = $false
    $ScanIndex = $SubcommandIndex + 1
    while ($ScanIndex -lt $ForwardedArgs.Count) {
        $ScanArg = $ForwardedArgs[$ScanIndex]
        if ($ScanArg -ceq "--") {
            break
        }
        if ($ScanArg -ceq "-h" -or $ScanArg -ceq "--help" -or
            $ScanArg -ceq "-V" -or $ScanArg -ceq "--version") {
            $ArchiveSkipRewrite = $true
            $ScanIndex += 1
            continue
        }
        if ($ScanArg -ceq "--dry-run") {
            if ($ResolvedSubcommand -ceq "backup-agents") {
                $ArchiveDryRun = $true
            }
            $ScanIndex += 1
            continue
        }
        if ($ScanArg -in @("--language", "--data-dir", "--config", "--agents", "--scope", "--workspace", "--project")) {
            $ScanIndex += 2
            continue
        }
        if ($ArchiveMode -ceq "write" -and ($ScanArg -ceq "--to" -or $ScanArg -ceq "-o")) {
            if ($ScanIndex + 1 -lt $ForwardedArgs.Count) {
                $ArchiveOptFound = $true
                $ArchiveArgIndex = $ScanIndex + 1
                $ArchiveRewritePrefix = ""
                $ArchiveRawPath = $ForwardedArgs[$ScanIndex + 1]
                $ScanIndex += 2
                continue
            }
            $ArchiveOptFound = $false
            break
        }
        if ($ArchiveMode -ceq "write" -and $ScanArg -clike "--to=*") {
            $ArchiveOptFound = $true
            $ArchiveArgIndex = $ScanIndex
            $ArchiveRewritePrefix = "--to="
            $ArchiveRawPath = $ScanArg.Substring(5)
            $ScanIndex += 1
            continue
        }
        if ($ArchiveMode -ceq "write" -and $ScanArg -clike "-o=*") {
            $ArchiveOptFound = $true
            $ArchiveArgIndex = $ScanIndex
            $ArchiveRewritePrefix = "-o="
            $ArchiveRawPath = $ScanArg.Substring(3)
            $ScanIndex += 1
            continue
        }
        if ($ArchiveMode -ceq "read" -and ($ScanArg -ceq "--from" -or $ScanArg -ceq "-i")) {
            if ($ScanIndex + 1 -lt $ForwardedArgs.Count) {
                $ArchiveOptFound = $true
                $ArchiveArgIndex = $ScanIndex + 1
                $ArchiveRewritePrefix = ""
                $ArchiveRawPath = $ForwardedArgs[$ScanIndex + 1]
                $ScanIndex += 2
                continue
            }
            $ArchiveOptFound = $false
            break
        }
        if ($ArchiveMode -ceq "read" -and $ScanArg -clike "--from=*") {
            $ArchiveOptFound = $true
            $ArchiveArgIndex = $ScanIndex
            $ArchiveRewritePrefix = "--from="
            $ArchiveRawPath = $ScanArg.Substring(7)
            $ScanIndex += 1
            continue
        }
        if ($ArchiveMode -ceq "read" -and $ScanArg -clike "-i=*") {
            $ArchiveOptFound = $true
            $ArchiveArgIndex = $ScanIndex
            $ArchiveRewritePrefix = "-i="
            $ArchiveRawPath = $ScanArg.Substring(3)
            $ScanIndex += 1
            continue
        }
        if (-not $ScanArg.StartsWith("--")) {
            if ($ArchiveMode -ceq "write" -and $ScanArg.Length -gt 2 -and $ScanArg.StartsWith("-o")) {
                $ArchiveOptFound = $true
                $ArchiveArgIndex = $ScanIndex
                $ArchiveRewritePrefix = "-o"
                $ArchiveRawPath = $ScanArg.Substring(2)
                $ScanIndex += 1
                continue
            }
            if ($ArchiveMode -ceq "read" -and $ScanArg.Length -gt 2 -and $ScanArg.StartsWith("-i")) {
                $ArchiveOptFound = $true
                $ArchiveArgIndex = $ScanIndex
                $ArchiveRewritePrefix = "-i"
                $ArchiveRawPath = $ScanArg.Substring(2)
                $ScanIndex += 1
                continue
            }
        }
        $ScanIndex += 1
    }

    if ($ArchiveOptFound -and -not $ArchiveSkipRewrite) {
        if ([string]::IsNullOrEmpty($ArchiveRawPath)) {
            [Console]::Error.WriteLine("ai-memory: archive path must not be empty")
            exit 1
        }
        $IsDataContainerPath = ($ArchiveRawPath -ceq "/data" -or $ArchiveRawPath.StartsWith("/data/")) -and
            ("/$ArchiveRawPath/" -notlike "*/../*")
        if (-not $IsDataContainerPath) {
            if ($ArchiveRawPath.EndsWith("/") -or $ArchiveRawPath.EndsWith("\")) {
                [Console]::Error.WriteLine("ai-memory: archive target must be a file path, not a directory: $ArchiveRawPath")
                exit 1
            }
            $CombinedArchivePath = [IO.Path]::Combine($WorkPath, $ArchiveRawPath)
            try {
                $FullArchivePath = [IO.Path]::GetFullPath($CombinedArchivePath)
            } catch {
                [Console]::Error.WriteLine("ai-memory: invalid archive path: $ArchiveRawPath")
                exit 1
            }
            $ArchiveBasename = Split-Path -Leaf $FullArchivePath
            $ArchiveParent = Split-Path -Parent $FullArchivePath
            if ([string]::IsNullOrEmpty($ArchiveBasename) -or
                $ArchiveBasename -ceq "." -or
                $ArchiveBasename -ceq "..") {
                [Console]::Error.WriteLine("ai-memory: archive target must name a file, not '$ArchiveRawPath'")
                exit 1
            }
            if (Test-Path -LiteralPath $FullArchivePath -PathType Container) {
                [Console]::Error.WriteLine("ai-memory: archive target is an existing directory: $ArchiveRawPath")
                exit 1
            }
            $ArchiveParentExists = -not [string]::IsNullOrEmpty($ArchiveParent) -and
                (Test-Path -LiteralPath $ArchiveParent -PathType Container)
            if (-not $ArchiveParentExists -and -not $ArchiveDryRun) {
                [Console]::Error.WriteLine("ai-memory: archive parent directory does not exist on the host: $ArchiveParent")
                exit 1
            }
            if ($ArchiveParentExists) {
                $HostArchiveDir = (Resolve-Path -LiteralPath $ArchiveParent).Path
                $HostArchiveRoot = [IO.Path]::GetPathRoot($HostArchiveDir)
                if ($HostArchiveDir -ceq "/" -or
                    (-not [string]::IsNullOrEmpty($HostArchiveRoot) -and
                        $HostArchiveDir.Equals($HostArchiveRoot, [StringComparison]::OrdinalIgnoreCase))) {
                    [Console]::Error.WriteLine("ai-memory: refusing to bind-mount filesystem root '$HostArchiveDir' for archive path '$ArchiveRawPath'")
                    exit 1
                }
                # Reuse the existing /work or /host-home mount when possible.
                # Relative paths resolve from /work. Absolute home paths need the
                # container's /host-home prefix. A `..` segment mounts explicitly.
                $CanonWorkDir = (Resolve-Path -LiteralPath $WorkPath).Path.TrimEnd([char[]]@('/', '\'))
                $RawHomePrefix = $HOME.TrimEnd([char[]]@('/', '\')) + [IO.Path]::DirectorySeparatorChar
                $NeedsArchiveMount = $true
                if ("/$ArchiveRawPath/" -notlike "*/../*" -and "/$ArchiveRawPath/" -notlike "*\..\*") {
                    # The expanded path covers an argument in 8.3 or mixed spelling.
                    if ($ArchiveRawPath.StartsWith($RawHomePrefix, [StringComparison]::OrdinalIgnoreCase) -or
                        ([IO.Path]::IsPathRooted($ArchiveRawPath) -and
                            $FullArchivePath.StartsWith($HomePrefix, [StringComparison]::OrdinalIgnoreCase))) {
                        if ($HostArchiveDir.Equals($HomeRoot, [StringComparison]::OrdinalIgnoreCase) -or
                            $HostArchiveDir.StartsWith($HomePrefix, [StringComparison]::OrdinalIgnoreCase)) {
                            $NeedsArchiveMount = $false
                            $ArchiveHomeSuffix = $HostArchiveDir.Substring($HomeRoot.Length) -replace '\\', '/'
                            $ForwardedArgs[$ArchiveArgIndex] = "${ArchiveRewritePrefix}/host-home${ArchiveHomeSuffix}/${ArchiveBasename}"
                        }
                    } elseif (-not [IO.Path]::IsPathRooted($ArchiveRawPath)) {
                        $CanonWorkPrefix = $CanonWorkDir + [IO.Path]::DirectorySeparatorChar
                        if ($HostArchiveDir.Equals($CanonWorkDir, [StringComparison]::OrdinalIgnoreCase) -or
                            $HostArchiveDir.StartsWith($CanonWorkPrefix, [StringComparison]::OrdinalIgnoreCase)) {
                            $NeedsArchiveMount = $false
                        }
                    }
                }
                if ($NeedsArchiveMount) {
                    if ($ArchiveMode -ceq "read") {
                        $ArchiveMountArgs = @("-v", "${HostArchiveDir}:/host-archive:ro")
                    } else {
                        $ArchiveMountArgs = @("-v", "${HostArchiveDir}:/host-archive")
                    }
                    $ForwardedArgs[$ArchiveArgIndex] = "${ArchiveRewritePrefix}/host-archive/${ArchiveBasename}"
                }
                if ($ArchiveMode -ceq "write" -and -not $ArchiveDryRun) {
                    $ExpectedHostArchive = Join-Path $HostArchiveDir $ArchiveBasename
                }
            }
        }
    }
}

$DockerArgs += $ArchiveMountArgs
# Older images ignore this opt-in and still get the host file check.
$ReportEmptyBackup = $ResolvedSubcommand -ceq "backup-agents" -and
    -not [string]::IsNullOrEmpty($ExpectedHostArchive)
if ($ReportEmptyBackup) {
    $DockerArgs += @("-e", "AI_MEMORY_WRAPPER_EMPTY_BACKUP_STATUS=1")
}
$DockerArgs += $Image
$DockerArgs += $ForwardedArgs

& $Docker @DockerArgs
$DockerExitCode = $LASTEXITCODE
# See WRAPPER_EMPTY_BACKUP_STATUS in backup_agents.rs.
if ($ReportEmptyBackup -and $DockerExitCode -eq 42) {
    exit 0
}
if ($DockerExitCode -ne 0) {
    exit $DockerExitCode
}
if (-not [string]::IsNullOrEmpty($ExpectedHostArchive)) {
    if (-not (Test-Path -LiteralPath $ExpectedHostArchive -PathType Leaf) -or
        (Get-Item -LiteralPath $ExpectedHostArchive).Length -le 0) {
        [Console]::Error.WriteLine("ai-memory: container exited successfully, but host archive was not created or is empty: $ExpectedHostArchive (check Docker file-sharing settings or remote DOCKER_HOST)")
        exit 1
    }
}
exit 0
