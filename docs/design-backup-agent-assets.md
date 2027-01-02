# Backup and Restore of AI Agent Assets (Skills, MCP, Plugins)

**Status: implemented.** The shipped commands are `ai-memory backup-agents`
and `ai-memory restore-agents`; the README is the current operator guide. This
document retains the design and threat-model rationale.

## 1. Context and Motivation

`ai-memory` coordinates memory and context across AI coding agents (Claude Code, OpenAI Codex, Antigravity CLI, Gemini CLI, Cursor, OpenCode, Devin, Grok, Kiro, etc.).

Before these commands were added:
- **Server Backup:** `ai-memory backup` takes a snapshot of the server's SQLite database (`memory.sqlite`), git wiki (`wiki/`), and `config.toml` via `POST /admin/backup`.
- **Client Configuration Knowledge:** `ai-memory` installers (`install_mcp.rs`, `install_skills.rs`, `install_hooks.rs`, `uninstall.rs`) already have detailed definitions of where each supported AI harness stores MCP servers, skills, plugins, and project instructions.
- **Gap:** There was no command to snapshot, export, backup, or restore host
  agent configurations (MCP servers, agent skills, plugins, instructions).
  Moving to a new machine required reconfiguring every agent manually.

---

## 2. Target Matrix by Agent Harness

| Harness | Configuration | Skills (Global / Project) | Plugins / Extensions | Instructions / Rules |
| :--- | :--- | :--- | :--- | :--- |
| **Claude Code / Desktop** | `~/.claude.json`<br>`~/.claude/settings.json`<br>`claude_desktop_config.json` | `~/.claude/skills/`<br>`.claude/skills/` | `~/.claude/plugins/`<br>`Claude Extensions/` | `CLAUDE.md` |
| **OpenAI Codex CLI** | `~/.codex/config.toml`<br>`~/.codex/mcp.json`<br>`~/.codex/hooks.json` | `~/.agents/skills/`<br>`.agents/skills/`<br>`~/.codex/skills/` | `~/.codex/plugins/` | `AGENTS.md` |
| **Antigravity CLI (`agy`) / Gemini** | `~/.gemini/settings.json`<br>`~/.gemini/config/mcp_config.json`<br>`antigravity-cli/mcp_config.json` | Antigravity: `~/.gemini/config/skills/`, `~/.gemini/antigravity-cli/skills/`, `.agents/skills/`<br>Gemini: `~/.gemini/skills/`, `.gemini/skills/` | `antigravity-cli/plugins/`<br>`~/.gemini/plugins/` | `GEMINI.md`<br>`AGENTS.md`<br>`rules/` |
| **Qwen Code** | `~/.qwen/settings.json` | `~/.qwen/skills/`<br>`~/.agents/skills/` | — | `QWEN.md`<br>`AGENTS.md` |
| **Qoder** | `~/.qoder/settings.json` | `~/.agents/skills/` | — | `AGENTS.md` |
| **MiniMax Code (`mcode`)** | `$MINIMAX_DATA_DIR/mcp.json` (default `~/.minimax/mcp.json`) | `~/.agents/skills/`<br>`.agents/skills/` | `$MINIMAX_DATA_DIR/plugins/` (default `~/.minimax/plugins/`) | `CLAUDE.md`<br>`AGENTS.md` |
| **Junie CLI** | `$JUNIE_HOME/config.json`<br>`$JUNIE_HOME/mcp/mcp.json` | `$JUNIE_HOME/skills/`<br>`.junie/skills/` | `.junie/rules/` | `$JUNIE_HOME/AGENTS.md`<br>`AGENTS.md`<br>`.junie/AGENTS.md` |
| **Cursor IDE** | `~/.cursor/mcp.json`<br>`.cursor/mcp.json` | — | VS Code / Cursor extensions | `.cursorrules`<br>`.cursor/rules/` |
| **OpenCode (v1 / v2)** | `opencode.json`<br>`opencode.jsonc`<br>`~/.config/opencode/opencode.json` | `~/.config/opencode/skills/` | `~/.config/opencode/plugins/` | `AGENTS.md` |
| **Devin CLI** | `~/.config/devin/config.json`<br>`~/.config/devin/mcp_config.json` | `~/.config/devin/skills/`<br>`.devin/skills/` | — | Devin instructions |
| **Grok Build CLI** | `~/.grok/config.toml` | `~/.grok/skills/` | — | Grok instructions |
| **Kimi Code** | `~/.kimi-code/mcp.json`<br>`~/.kimi-code/config.toml` | `~/.kimi-code/skills/` | — | — |
| **Kiro CLI (AWS)** | `~/.kiro/settings/mcp.json` | `~/.kiro/agents/*.json` | — | — |
| **OpenClaw** | `~/.openclaw/config.json` | — | `~/.openclaw/extensions/` | — |
| **GitHub Copilot CLI** | — (MCP and hooks are not archived) | `$COPILOT_HOME/skills/` (default `~/.copilot/skills/`)<br>`.github/skills/` | — | — |
| **Hermes** | — | `$HERMES_HOME/skills/` (platform default below)<br>`.hermes/skills/` | — | — |
| **WorkBuddy** | — | `~/.workbuddy/skills/`<br>`.workbuddy/skills/` | — | — |
| **VS Code Copilot** | `.vscode/mcp.json` | — | Extensions | Copilot instructions |

`backup-agents --agents opencode --scope project` includes the project's
`AGENTS.md`. Selecting `--agents junie` includes both `AGENTS.md` and
`.junie/AGENTS.md` when present. Mixed backups store the root file once.
Codex takes precedence, followed by Qwen Code, Qoder, MiniMax Code,
OpenCode and Junie.
Use that agent when filtering a restore. To include `.vscode/mcp.json` in
a filtered backup, select VS Code (for example, `--agents opencode,vscode`).

If both scopes find the same file at the same relative path, the default
`--scope both` archives it once as global. For example, running the backup
from your home directory stores each Codex skill in `.agents/skills` once.
To restore that skill into another project, back it up with `--scope project`.
Separate files in the two roots still get separate entries. Restore those
archives from a directory distinct from your home so the targets stay separate.

Hermes and WorkBuddy backups include skills only. Global Hermes skills
follow `HERMES_HOME` on each machine. When unset, the Hermes home defaults
to `~/.hermes` or `%LOCALAPPDATA%\hermes` on Windows, with
`HERMES_DATA_DIR_SUFFIX` appended. The archive keeps the portable
`.hermes/skills/` prefix. Project skills always use the project directory.

Codex files listed under `~/.codex` use `CODEX_HOME` when set. Archives keep
portable `.codex/` paths so the files restore into the receiving machine's
Codex home. Shared skills under `~/.agents/skills` stay under the user home.
`hooks.json` uses the same default redaction as other configuration files.

Copilot CLI also reads `~/.agents/skills`, `.agents/skills` and
`.claude/skills`; those roots are archived once, under Codex and Claude Code.
`restore-agents` resolves `.copilot/` destinations against `COPILOT_HOME`
when it is set, as it resolves `.claude/` against `CLAUDE_CONFIG_DIR`.

When `CLAUDE_CONFIG_DIR` is set, Claude Code backups read
`$CLAUDE_CONFIG_DIR/.claude.json` alongside `settings.json`, matching
`install-mcp`. Archives keep the portable `.claude.json` entry. Restores
of new and older archives use the receiving machine's `CLAUDE_CONFIG_DIR`
or default to `~/.claude.json`.

Claude Desktop config paths use the same platform-aware resolver as
`install-mcp`, including packaged Windows installs and
`$XDG_CONFIG_HOME/Claude` on Linux. OpenCode uses
`%USERPROFILE%\.config\opencode` on Windows too, as its
[official troubleshooting guide](https://dev.opencode.ai/docs/troubleshooting/)
documents.

Kimi Code backups honor `KIMI_CODE_HOME` as described in the
[Kimi Code CLI data layout](https://moonshotai.github.io/kimi-code/en/configuration/data-locations.html).
On restore, entries recorded under `.kimi-code/` follow the destination machine's
`KIMI_CODE_HOME` or default to `~/.kimi-code/`. Legacy `.kimi/` entries
keep their recorded destination under the user's home.
The active `config.toml` includes hook definitions and provider settings.
The default redaction scrubs recognized credentials while preserving valid
TOML. The separate Kimi Code `credentials/` directory stays outside the archive.

Grok files listed under `~/.grok` use `GROK_HOME` when set, Kiro CLI
files listed under `~/.kiro` use `KIRO_HOME`, and Qwen Code files listed
under `~/.qwen` use `QWEN_HOME`, the same homes `install-mcp`,
`install-skills` and `install-hooks` write to. Archives keep portable
`.grok/`, `.kiro/` and `.qwen/` paths, so global entries restore into the
receiving machine's Grok, Kiro or Qwen Code home. Project-scoped `.grok/`
entries stay under the project.

Devin files listed under `~/.config/devin` live in `%APPDATA%\devin` on
Windows, as
[Devin's configuration guide](https://docs.devin.ai/cli/reference/configuration/global-vs-local)
documents and `install-mcp`, `install-hooks` and `install-skills` write them.
Archives keep portable `.config/devin/` paths, so global entries restore into
the receiving machine's Devin config root. Legacy `.devin/` entries keep their
recorded destination under the user's home, and project `.devin/skills` stays
under the project.

---

## 3. Architecture & CLI Design

### Dedicated Host CLI Subcommands: `backup-agents` and `restore-agents`

Host configurations live on the client filesystem, independent of whether the `ai-memory serve` daemon is running. Therefore, backup and restore of agent assets execute as client-side commands.

#### CLI Command Specification

```bash
# Backup all detected agents into an archive
ai-memory backup-agents -o agent-assets.tar.gz

# Filter specific agents or scopes
ai-memory backup-agents --agents claude,codex,antigravity --scope both -o backup.tar.gz

# Include raw MCP-config secrets (warns loudly; every archive is 0600 on Unix)
ai-memory backup-agents -o backup.tar.gz --include-secrets

# Dry-run inspection of an archive before restoring
ai-memory restore-agents -i backup.tar.gz

# Apply the reviewed restoration plan
ai-memory restore-agents -i backup.tar.gz --apply
```

---

## 4. Archive Manifest Schema (`manifest.json`)

Stored in the root of the generated tarball:

```json
{
  "$schema": "https://ai-memory.dev/schemas/agent-backup-v1.json",
  "version": 1,
  "created_at": "2026-09-28T14:30:00Z",
  "host": {
    "os": "macos",
    "arch": "aarch64",
    "home_dir": null
  },
  "sanitized": true,
  "entries": [
    {
      "agent": "claude-code",
      "asset_kind": "mcp-config",
      "scope": "global",
      "archive_path": "agents/claude-code/settings.json",
      "target_relative": ".claude/settings.json"
    },
    {
      "agent": "claude-code",
      "asset_kind": "skill",
      "scope": "global",
      "archive_path": "agents/claude-code/skills/custom-skill/SKILL.md",
      "target_relative": ".claude/skills/custom-skill/SKILL.md"
    },
    {
      "agent": "codex",
      "asset_kind": "mcp-config",
      "scope": "global",
      "archive_path": "agents/codex/config.toml",
      "target_relative": ".codex/config.toml"
    }
  ]
}
```

---

## 5. Security & Invariants

1. **Secret Redaction:**
   - By default, known tokens, bearer headers, and environment keys (`*_TOKEN`, `*_KEY`, `*_SECRET`) in UTF-8 MCP config files are sanitized using `ai-memory-hooks::sanitizer`.
   - Skills, plugins, and instruction files are copied verbatim and may contain secrets.
   - Passing `--include-secrets` bypasses MCP redaction. Every archive is set
     to mode `0600` on Unix because verbatim instructions and plugins may also
     contain credentials. Other platforms rely on their native ACLs.
2. **Symlink Safety:**
   - Archives do not traverse or include external symlinks (`follow_symlinks(false)`).
   - Restore rejects a symlink at the target or in any archive-controlled
     descendant below the approved home/project/config root.
3. **Path Traversal Protection:**
   - Restoring rejects traversal and permits only allowlisted agent destinations. Claude Desktop uses the same platform-specific path resolver as `install-mcp`.
   - Archive paths use UTF-8 and forward slashes. If a file or directory name
     contains a literal backslash or is not valid UTF-8, `backup-agents` stops
     and leaves any previous archive intact. Rename the reported item and retry.
     File contents can still be binary.
   - Restore accepts only regular files. It limits the entry count, manifest
     size, individual file sizes, and total expanded size before staging content.
   - Restore checks the gzip checksum and size trailer before applying any
     assets. It accepts up to 1 MiB of padding after the tar end marker.
   - Every manifest entry must have exactly one body and a well-formed SHA-256;
     duplicate paths/destinations, missing bodies, unmanifested bodies, and
     checksum mismatches are refused. Checksums detect corruption or internal
     inconsistency; they do not authenticate an archive's author.
4. **Atomic Restores:**
   - The output archive is completed and synced in a private sibling tempfile
     before it replaces the requested destination.
   - Target files use temporary file + rename + sync
     (`ai_memory_wiki::write_atomic`). If a later write fails, earlier writes
     are rolled back; timestamped copies of overwritten files remain available.
   - Non-managed custom files are never overwritten without explicit `--force`.
   - Portable Unix execute/read/write bits are restored; set-id and sticky bits
     are never accepted from a manifest. A file with matching content but
     different recorded permissions still needs `--apply --force` to restore
     its mode. Without a recorded mode, or on platforms without portable Unix
     permissions, matching content remains a no-op.
5. **Active Content:**
   - Skills, plugins, and instruction files can contain executable code or
     model-visible instructions. Restore is dry-run by default and prints this
     warning; only use `--apply` for an archive whose source and listed paths
     you trust. SHA-256 consistency is not a signature.

---

## 6. Implementation Map

1. **`crates/ai-memory-core`**:
   - Add `agent_backup` module containing `AgentAssetKind`, `AgentAssetScope`, `AgentBackupEntry`, and `AgentBackupManifest`.
2. **`crates/ai-memory-cli`**:
   - `src/cli.rs`: Register `BackupAgents(BackupAgentsArgs)` and `RestoreAgents(RestoreAgentsArgs)`.
   - `src/commands/backup_agents.rs`: Scan host configs, package archive.
   - `src/commands/restore_agents.rs`: Validate manifest, present diffs, write files.
3. **Tests**:
   - Roundtrip tests: archive -> verify manifest -> extract into temporary directory -> assert equality.
   - Sanitization tests: ensure keys are redacted unless requested otherwise.
   - Security tests: reject path traversal payloads (`../../etc/passwd`).
