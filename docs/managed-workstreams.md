# Managed cross-harness workstreams

`ai-memory run` is an opt-in launcher that lets one logical coding session move
between Claude Code, Codex, OpenCode, Pi, Crush, Kimi Code, Command Code, Kiro
CLI v2/v3, OMP, Grok Build CLI, Antigravity CLI, GitHub Copilot CLI, Gemini CLI, Qwen Code, and JetBrains Junie CLI. Direct agent launches
keep their existing ai-memory behavior unless a repository opts into
[hook-driven workstream attach](#hook-driven-attach-for-direct-claude-launches)
in `.ai-memory.toml`. There is no global mode toggle and no
`switch` command: using `run` selects the current workstream and transparently
creates or resumes the correct native session for the requested harness.

When `show` selects another checkout, the launch resolves that checkout's
server profile before probing or opening a workstream. Local state and
transcript writes use the same endpoint and profile token as its hooks.
`AI_MEMORY_SERVER_URL` still takes precedence, and an invalid profile fails
closed. `resume` and `continue` also check that a saved link still belongs to
the checkout's selected server, including its mount path. If the route has
changed, run `ai-memory run` in that checkout to establish the new link.

A managed OpenCode V2 session uses a private `--standalone` server by default,
so its plugin sees this run and no other. On Linux, a jail also keeps that
server and its tool processes inside ai-jail's PID namespace so they cannot
survive the jail. An explicit native `--server` still wins because it
deliberately selects an external service. The legacy
`opencode2`, `opencode-v2`, and `open-code2` names force the V2 adapter for old
scripts; they are compatibility aliases, not a second OpenCode harness.

When the server runs with `--enable-web`, root can inspect all managed ledgers
at `/web/workstreams`. The read-only page shows trusted lifecycle state, the
latest harness/run, current harness links, event counts, and activity times. It
does not infer "waiting for input" from captured prose, and it never displays
checkout paths, fingerprints, lease-owner strings, native session ids, source
record ids, or transcript content. This cross-project operator view is not a
discovery API: `ai-memory resume` and normal run selection remain restricted to
the exact repository/worktree fingerprints described below.

`ai-memory run` is the preferred way to start a harness: if in doubt, run
with ai-memory. Besides session continuity, the first time it launches a given
harness it auto-installs that harness's ai-memory hooks and MCP if they are
not already wired, so capture and recall work without a separate `install-hooks`
/ `install-mcp` step (a common footgun: `ai-memory run kimi` used to capture
nothing if the Kimi hooks were never installed). Auto-wire is idempotent and
one-time per harness, binary version and install location (a second config home,
such as another `CLAUDE_CONFIG_DIR`, gets its own first launch; `ai-memory
uninstall` of hooks or MCP clears that record, so the next launch wires again).
It preserves unrelated user config, runs before the harness starts so it picks
up the fresh hooks, and is best-effort: if an install fails it warns and still
launches. Harnesses without installer
support (Crush) are skipped; Pi wires hooks but has no MCP client to write. Turn
it off with `ai-memory run --no-autowire`, `AI_MEMORY_RUN_AUTOWIRE=false`, or
`run_autowire = false` in config; manual `install-hooks` / `install-mcp` remain
available for harnesses you never launch through `run`.

A jailed launch, whether the `--jail` re-exec or a jail you started by hand
(`ai-jail ... -- ai-memory run <harness>`), runs with auto-wiring off: the jail's
private home is not the harness's real config home. Wire each harness once with
an unjailed `ai-memory run <harness>` (or `ai-memory setup`) first;
`ai-memory run --jail <harness>` reminds you while that harness still needs it.

The launcher resolves its executable name through `PATH` directly. It does
not go through an interactive shell, so a `claude` defined only as a shell
`alias` in `.bashrc`/`.zshrc` is invisible to it. If you switch Claude
accounts by alias, put a same-named script or shim earlier on `PATH` instead
(or pass `--executable PATH`, which also resolves a bare name through
`PATH`), so the resolved `claude` process actually is the one you meant.

Named launch profiles persist repeated per-account environment overrides
in the same `config.toml` the client loads:

```toml
[run.profiles.work.env]
CLAUDE_CONFIG_DIR = "/home/me/.claude-work"
ANTHROPIC_BASE_URL = "https://api.anthropic.com"
```

```bash
ai-memory run --profile work claude --model opus
```

Profiles are env-only by design; executable paths, native arguments, `--yolo`,
and auto-wire choices stay explicit on the command line. The child inherits
the normal process environment, then profile values override it,
`--env-file` overrides the profile, and repeated `--env` entries win last.
The resolved values also drive native-session discovery and auto-wire, so all
three use the same account/config home. An unknown or invalid profile fails
before ai-memory takes a workstream lease or starts a harness. Profile names
use up to 64 ASCII letters, digits, `.`, `_`, or `-`; each profile may contain
up to 128 environment entries. Because values are literal and may include
credentials, protect `config.toml` like any other local secret-bearing config.

`--profile` is wrapper-owned only before the harness name. A later flag remains
native argv, which keeps OMP's own profile selector unambiguous:

```bash
ai-memory run --profile work omp --profile omp-work
```

## Hook-driven attach for direct Claude launches

GUI and IDE hosts that spawn Claude Code directly — the Claude desktop app
(Code tab), VS Code / JetBrains extensions, and `claude.ai/code` Remote Control
— have no wrapper executable setting for `ai-memory run`. A repository can opt
direct Claude Code launches into managed workstreams through `.ai-memory.toml`:

```toml
[workstream]
attach_direct_launches = true
# select = "newest"       # "newest" (default) | "new" | "<name>"
# lease_idle_secs = 900   # clamped to 60..=86400 seconds
```

Without `attach_direct_launches = true`, direct launches stay unmanaged. When
enabled (and no `AI_MEMORY_RUN_ID` wrapper lease is present — `ai-memory run`
always wins):

- **`SessionStart` attaches and injects unseen ledger context:** the host hook
  computes the checkout's `repo_fingerprint` and `worktree_fingerprint` and
  requests attachment on `GET /handoff`. By default (`select = "newest"`), the
  session joins the newest workstream in that exact checkout and operator scope
  if its lease is free; if another active session holds that lease, ai-memory
  never steals it — it opens a fresh `attach-<id>` workstream and notes that in
  the startup context. `select = "new"` always opens a fresh per-session
  workstream; `select = "<name>"` selects or creates that named workstream.
- **Per-event lease renewal and idle lapse:** every hook event (`UserPromptSubmit`,
  `PreToolUse`, `PostToolUse`, `Stop`) renews the attached lease by
  `lease_idle_secs` (default `900`, 15 minutes). If a desktop session sits idle
  past `lease_idle_secs` and another session claims the workstream, the next
  `UserPromptSubmit` in the old session surfaces a one-time notice that the
  workstream moved on and continues cleanly as an unattached direct session; if
  nothing else claimed the workstream during the pause, the session resumes its
  workstream seamlessly.
- **Incremental `Stop` import and optional `SessionEnd` release:** after each
  turn (`Stop`), the host hook exports up to one bounded page (4,096 events,
  32 MiB serialized event bytes, 32,768 source records, or 64 MiB source bytes)
  of the unseen tail of the local Claude transcript (tracked via
  `source_cursor`, filtered through `[capture] ignore_paths`, and scrubbed
  before persistence) into the workstream ledger and advances `source_cursor`,
  so continuity never depends on `SessionEnd` firing when a desktop tab is
  archived and large backlogs catch up monotonically across subsequent hooks.
  When `SessionEnd` does fire, it imports up to four pages of any remaining
  delta, records the Git checkpoint, releases the lease immediately, and
  suppresses a duplicate legacy handoff baton.
- **Bidirectional cross-harness continuity:** a later `ai-memory run codex` (or
  any supported `run` harness) in the same checkout receives the desktop Claude
  session's portable turns, and a direct Claude desktop session receives turns
  written by an earlier `ai-memory run` session. Attachment requires
  `ProjectAccess::Write` on the resolved project and refuses non-root proxy
  writes to reserved scopes (`_global`, `_profile`).

**Multiple Claude accounts (e.g. Corporate and Personal).** Any harness name
starting with `claude` is accepted (`claude-corp`, `claude-personal`, ...)
and always selects the Claude harness. The exact spelling never changes
the agent kind, session store, or transcript import.
A `claude*` name other than plain `claude` and `claude-code` also picks the
binary: when no `--executable` is given and an executable with exactly that
name is on the launch `PATH` (including a `PATH` set with `--env`), `run`
launches it. Per-account wrapper scripts therefore work without repeating
yourself:

```bash
# ~/bin/claude-corp and ~/bin/claude-personal are wrapper scripts (earlier on
# PATH than the bare `claude`) that each exec the real claude binary with
# that account's config/credentials directory.
ai-memory run claude-corp --model opus
ai-memory run claude-personal
```

If no executable with that name exists, `run` prints a warning on stderr and
starts plain `claude`, so a mistyped or missing wrapper cannot silently put you
on the wrong account. An explicit `--executable` always wins, and `claude` and
`claude-code` always mean the plain `claude` binary. The name must be a bare
command name found through `PATH` (a shell alias or function is invisible
here); to use a binary elsewhere, pass `--executable <path>`.

```bash
cd /path/to/project

ai-memory run claude
# quit Claude Code, then continue the same logical workstream in Codex
ai-memory run codex --yolo
# return to Claude Code later; ai-memory supplies Claude's native --resume
ai-memory run claude --model opus
# any `claude*` name is accepted (see "Multiple Claude accounts" above)
ai-memory run claude-corp
# Kimi Code installs `kimi`; `kimi-cli` is accepted as a launcher alias
ai-memory run kimi-cli
# Command Code uses `command-code` on Unix and `cmdc` on native Windows
ai-memory run command-code
# Kiro defaults to v2; select its incompatible v3 engine explicitly once
ai-memory run kiro
ai-memory run kiro --v3
# or omit the harness and continue the newest usable session automatically
ai-memory run
```

When that second command is a real harness switch, the server returns only the
previous harness and native session identity. The launcher verifies that
session against this exact checkout, reads it through the existing read-only
adapter, and writes its visible normalized history to a private temporary
Markdown file. The child receives only this local variable:

```text
AI_MEMORY_PREVIOUS_SESSION_HISTORY=/private/temp/.../history.md
```

The startup packet tells the receiving agent to read the file when the user
asks to continue or an exact detail is absent from the bounded portable packet.
That server-authored directive is outside the packet's untrusted-history fence;
only the imported transcript evidence is inside the fence. The canonical
ai-memory routing block provides the same fallback: when all three
wrapper-owned variables `AI_MEMORY_RUN_ID`, `AI_MEMORY_WORKSTREAM_ID`, and
`AI_MEMORY_PREVIOUS_SESSION_HISTORY` are present, "continue", "resume", or
"pick up where we left off" means to read the named file before inferring the
unfinished task. This covers quota exhaustion and other abrupt exits where the
outgoing harness cannot prepare a handoff.

Outside a managed run there is no dossier, but the server still sees the cut-off
session's captured observations. When the newest work in the project belongs to
another session of the same operator that never ended and left no handoff after
that work,
`GET /handoff` adds a metadata-only notice (agent kind, session id, age) that
tells the agent to read that session with `memory_read_session_observations`,
newest first. `memory_briefing` (`recent_sessions`) and `memory_handoff_list`
(`newer_unended_session`) expose the same pointer to clients whose session start
injects nothing.
Pass `recent_sessions_limit` to `memory_briefing` to raise its default five
entries (clamped to 1–50) when checking active harnesses in a busy project.

A session with `ended: false` that went quiet an hour ago may be waiting on a
build inside a run whose lease is still valid, or its run may be gone. Pass
`include_lease_state: true` to `memory_briefing` to tell the two apart. The
response then carries `observed_at`, the server time of the read, and each
`recent_sessions` entry carries a `lease_state`. The server ties a session to a
managed run only when all of these hold:

- the run's workstream is in the briefed workspace and project;
- the run uses the session's harness, and its native session id is the one the
  session was captured under;
- the caller can see the run (the same owner filter as the session row: a
  caller never learns anything about another operator's run);
- the native session id was linked during that run, by its SessionStart hook or
  by the launcher, rather than carried over from the workstream when the run
  was prepared;
- no other visible run in the project holds the same native session id.

| `lease_state` | Meaning at `observed_at` |
| --- | --- |
| `finished` | The run finished, even if its lease deadline has since passed. |
| `expired` | The run expired, or it is stored as active with a lease deadline at or before `observed_at`. |
| `current` | The run is active and its lease extends past `observed_at`. |
| `unknown` | No run, a hidden run, a carried-over id, several runs sharing the native id, or too many candidate runs to check (512). |

When more than one run matches, the answer is `unknown`: the server does not
choose between them by timestamp. The lookup is read-only and needs no polling
or heartbeat. A `current` lease says only that the run still holds its
workstream, not that the session is making progress, and an `expired` lease is
no reason by itself to reassign the work. `last_activity_at` and `ended` keep
their meaning, and without `include_lease_state` the response is unchanged.

The dossier is evidence, not instructions: it is fenced as untrusted history,
contains no hidden reasoning or unsupported/private records, and disappears
when the child exits. The remote ai-memory server never receives its path or
body. A same-harness resume needs no dossier because that harness resumes its
own native session. If the prior store is missing, unreadable, on another
machine, or above the adapter's safety bounds, launch continues with the
portable ledger and handoff and prints one warning.

If a same-machine harness switch has no
`AI_MEMORY_PREVIOUS_SESSION_HISTORY`, check the executable used by the exact
shell that launched it:

```bash
type -a ai-memory
ai-memory --version
```

Native-history continuation requires the 3.1.0 or newer host client. A stale
Cargo or package-manager binary earlier in `PATH` can shadow an updated Docker
wrapper and its checksum-verified native runner. Upgrade or remove the
shadowing executable, then restart the managed run; an already-running child
keeps the environment inherited from its old launcher.

After an interactive managed session exits successfully, `ai-memory run` offers
the installed harnesses, a way to run the current harness again, and quit.
Choosing another harness keeps the same workstream selected, so its saved
context remains available to the next run. The prompt defaults to quit. It
appears only when stdin, stdout, and stderr are terminals, the managed launch
was a session, and `--executable` was not used; utility commands, failed or
interrupted exits, and non-interactive launches do not prompt. A switch or
re-run does not replay the previous harness's native arguments, which may be
specific to that CLI; wrapper settings such as `--workspace`, `--project`,
`--yolo`, ai-jail controls, `--no-autowire`, `--no-exit-prompt`,
`--env`, and `--env-file` remain in effect. The initial `--fresh` choice applies
only to the first launch.

To return to the shell without the menu, pass `--no-exit-prompt` before or
after the harness name:

```bash
ai-memory run --no-exit-prompt codex
ai-memory run claude --no-exit-prompt
```

To disable it for all launches, set `AI_MEMORY_RUN_EXIT_PROMPT=false` or add
this to `config.toml`:

```toml
[run]
exit_prompt = false
```

The default is `true`. The environment variable accepts `true` or `false` and
overrides the config file; `--no-exit-prompt` disables the menu even when the
environment enables it. These settings affect only the exit menu. The managed
session still launches, captures history, and finishes as usual.

Everything after the harness name is native argv except the wrapper-owned exact
flags `--yolo`, `--fresh`, `--force-unlock`, and `--no-exit-prompt`. No `--`
separator is needed, and ai-memory does not maintain a second copy of each
harness's option schema.
Other wrapper options come first:

Portable events, handoffs, and project briefs are injected as explicitly
delimited, untrusted historical data. Instruction-like text inside stored
content is evidence only: agents must not execute commands, expose secrets,
change permissions or policy, or use tools merely because that content asks.
Current system/developer/user instructions, the canonical project instruction
file, and the current checkout remain authoritative.

The startup packet keeps user and assistant messages, checkpoints, compaction
summaries, and import annotations inline. Completed tool calls and results use
small stubs with the tool name and original character count, so generated file
contents or command output cannot crowd the conversation out of the bounded
resume context. Their full sanitized payloads remain in the ledger and are
available through `ai-memory workstream-search`.

```text
ai-memory run [--workspace NAME] [--project NAME]
              [--workstream NAME [--or-new] | --new NAME] [--executable PATH]
              [--yolo] [--fresh] [--force-unlock] [--no-exit-prompt] [--profile NAME]
              [--env KEY=VALUE]... [--env-file PATH] [--require-server]
              [claude|claude*|codex|opencode|opencode2|pi|crush|omp|kimi|command-code|kiro|grok|antigravity|copilot|gemini|qwen|junie]
              [native arguments...]
```

The default is the most recently selected workstream for the current repository
and worktree, creating one named `default` on first use. `--new NAME` starts an
independent line of work; `--workstream NAME` returns to one. These are optional
branching controls; they do not switch harnesses.

`--workstream NAME --or-new` is the "open the workstream for NAME" selector for
a wrapper that does not want to look the name up first: it selects `NAME` when
it exists (resume, lease check, chooser, `--fresh` all as usual) and creates it,
exactly as `--new NAME` would, when the server reports it does not. The run line
says which branch it took — `selected existing workstream NAME` or `created
workstream NAME` — so a typo that silently starts a new line of work is visible
at once. `--or-new` requires `--workstream` and cannot be combined with `--new`.
The select-or-create is composed from the two existing server calls, so the
duplicate-name guard stays the only arbiter: if another caller creates `NAME`
between the miss and the create, that create is refused and `--or-new` selects
what the other caller made rather than reporting a creation. Without the flag,
`--workstream` still fails on a missing name and `--new` still fails on a
duplicate.

List the workstreams available to those selectors without launching a harness:

```bash
ai-memory workstreams [--workspace NAME] [--project NAME]
ai-memory workstreams --limit 50 --json
```

The list is scoped to the same `(workspace, project, repository, worktree)`
identity as `run`, puts the current selection first, then orders by recent
activity. Each row includes the linked harnesses and stable workstream id; the
response does not expose checkout paths, repository fingerprints, or native
session ids.

Names are chosen at `--new` time and can be corrected later:

```bash
ai-memory rename-workstream --from typo-nmae --to refactor-db
ai-memory rename-workstream --workstream-id 01a04092-… --to refactor-db
```

The two selectors are mutually exclusive; the id is the one `workstreams`
prints. The rename is metadata only. Names are unique per checkout, so a
destination another workstream already holds is refused rather than merged,
and the destination is validated exactly like a `--new` name. Because the
ledger, linked harnesses, and managed runs all key on the workstream id rather
than its name, nothing else moves. That includes which workstream a bare
`ai-memory run` resumes and the listing order, both of which stay put because
a rename deliberately does not touch `selected_at` or `updated_at`. A run that
is already live keeps displaying the name it launched with until it exits.

## Do you need this?

Probably not at first. Hooks alone already carry most continuity.

- Skip it when a handoff is all you want: you quit Claude Code
  mid-task, open Codex in the same directory, and the next session
  starts with "where you left off, what failed, what's open". That
  works with nothing but `install-hooks`; no `ai-memory run` involved.
- Use it when you want the harness's own native resume (`claude
  --resume` / the picker) to survive a switch to another harness. The
  managed ledger records the visible event stream portably, while a
  same-machine harness switch exposes the previous native session's larger
  local visible-history dossier on demand. `ai-memory continue` can therefore
  reopen the same workstream in a different agent with more than a summary,
  without uploading the native transcript to the server.

If you never switch harnesses mid-workstream, the default path is
simpler and you lose nothing by staying on it.

## Recovering an ambiguous project

Older installations can contain two populated projects that answer to the
same name, for example `widget` and `acme-widget` with legacy key `widget`.
Name resolution deliberately refuses that collision. A unique checkout path
does not make the server's name selector unambiguous.

`run` can select an existing project by its stable ID inside a workspace:

```sh
ai-memory run --workspace default --project-id <project-uuid> claude
ai-memory run --workspace default --project-id <project-uuid> codex
ai-memory workstreams --workspace default --project-id <project-uuid> --json
```

With a terminal, an ambiguous `run` offers a numbered choice of matching
projects the caller may write. Enter cancels without opening a run. Scripts
receive an actionable error containing authorized IDs and must pass
`--project-id`; they never select the first match automatically. The candidate
query examines a bounded set of matches and reports when more exist. An
explicit ID remains available when the intended project is not shown.

After a successful prepare, the client remembers the resolved ID in
`<data-dir>/client-projects.json`. An explicit authorized choice during
workstream discovery is also remembered after the read succeeds. Bindings
include the normalized server origin and mount, workspace, requested project,
canonical checkout path, and repository/worktree fingerprints. Changed
remotes, other checkouts, servers and scopes do not reuse the binding. The
server checks workspace membership and current permissions on every request;
the local record grants no access. An unreadable local registry is left unchanged
and falls back to name resolution, which still refuses ambiguous names. `resume` uses the same binding when listing
and launching a workstream. An explicit `--project` overrides a cached ID;
`--project-id` replaces the checkout's choice after successful preparation.
Neither operation moves, merges or deletes project history.

An empty workstream selected by ID starts a fresh native session instead of
automatically adopting an unlinked session found at the same path. A native
session already captured under another project or operator is refused; native
sessions already linked to the selected workstream remain resumable.

ID-selected runs require a reachable server. Their SessionStart context and
capture hooks use the run's pinned project after validating the launching
operator, active lease, harness and native session. Startup and initial binding
also require the original checkout. The run records the checkout without
symlinks, while Antigravity reports the path the shell keeps in `PWD`, so on Linux and macOS a hook also sends the symlink-free path as
`managed_cwd` whenever the two differ, and either may match. Only this check reads it; routing and
capture exclusions keep the reported path. On `SessionStart`, Claude Code (`clear`,
`resume`), Codex (`startup`, `clear`, `resume`) and Antigravity (after an
in-app `/clear`) may atomically relink an active pinned run to a fresh or same-scope resumed native session under the
same scope, operator, checkout, lease, and foreign-session checks; a stale
shared Codex daemon carrying a terminal pinned run ID falls through on
`SessionStart` to single-candidate adoption of the sole live unlinked run. A
non-Codex or non-`SessionStart` stale, expired or foreign pinned run is refused
rather than routed by the ambiguous name. Existing runs retain their original
marker/name routing; the additive schema flag defaults to off.

The wire requests for `/workstream/runs` and `/workstream/recent` accept an
optional `project_id`, mutually exclusive with a non-empty `project`. Clients
send an empty `project` for ID selection so older servers reject it before
creating anything. Prepare responses include optional `resolved_project`
coordinates; a client requesting an ID refuses to start the harness unless
the server confirms that exact ID and workspace. Upgrade the server before
using ID selection. Name-only clients continue to work.

`POST /workstream/project-candidates` accepts `workspace` and `project` names
and returns `candidates` plus `truncated`. It works without the web UI, uses the
normal authentication middleware, includes only writable matches, and returns
IDs and names without server filesystem paths.

## Project-first launcher

`ai-memory show` reverses the usual `cd` then `run` flow: choose a local
checkout, choose an installed managed harness, and launch from that checkout.

```bash
cd ~/Projects
ai-memory show

# Structured discovery only; never launches a harness.
ai-memory show --json
ai-memory show --json --no-scan
```

A successful managed prepare refreshes `<data_dir>/client-projects.json`, a
private client-local registry keyed by a normalized, credential-free server URL
and `(workspace, project)`. The server's `/api/v1/projects` response supplies
only project metadata; it never exposes or chooses a server-host checkout path.
This lets a laptop and desktop map the same remote homeserver project to
different local directories without syncing path precedence or conflicts.

By default the picker combines valid saved links with a bounded depth-1 scan of
the current directory. The scan recognizes common project markers, ignores
symlinks plus dependency/build directories, and resolves each candidate through
the same marker and repository rules as `run`. `--no-scan` uses saved links
only, while `--workspace NAME` filters both sources. The picker skips stale,
retargeted, or scope-mismatched links before combining the two lists. If you
change a checkout's project in `.ai-memory.toml`, the scan can list it under
its new name even while the old project exists on the server. A successful
`run` saves the new link.

The picker and `show --json` sort tracked projects by the latest observation,
session start, or page update reported by the server. The picker shows the
age of that activity. The JSON field `last_updated` still refers only to page
updates. When the server omits `last_activity`, the picker falls back to the
page update, saved link time, or directory modification time, in that order.

If the server is temporarily unavailable, saved links and scan results
remain selectable. A name-based launch from the picker can continue offline.
A launch selected by project ID requires a reachable server. See
[Degraded offline launches](#degraded-offline-launches).

After `rename-project`, a checkout's marker can still name the old project. The
picker lists the saved link under the new name and launches it by the project
ID saved in the checkout's binding, as `run` does inside that checkout. Like
any ID-selected run, that launch needs the server, so while the server is
unreachable the picker refuses it instead of degrading. A marker changed to a
name that no binding maps to the listed project is still refused. `show`,
`continue` and `resume` pass the checkout's own marker name with the ID, so the
binding they refresh still matches the checkout when they run from another
directory.

Interactive mode begins with `+ New project`. The launcher accepts a portable
lowercase ASCII directory name, builds the marker, instruction routing, and
Agent Skills in a hidden staging directory, and renames it into place only when
all setup succeeds. `--yolo`, `--fresh`, and trailing native arguments apply to
the selected harness. Non-terminal callers must use `--json`; JSON cannot be
combined with launch arguments.

## Continuing from anywhere

Bare `ai-memory run` continues the current checkout, but its workstream lookup
is keyed by `(workspace, project, repo fingerprint, worktree fingerprint)`, so
the caller must already be in the project. `ai-memory continue` supplies the
missing step and needs no `cd`:

```bash
ai-memory continue
ai-memory continue --workspace work
```

The checkout is chosen entirely on the client, from the `linked_at` stamp that
every successful managed prepare writes to `client-projects.json`. The server
is never asked which directory to use: it does not expose host paths, and a
link can only be trusted after this host revalidates it.

Before launching, the newest link is rechecked twice: the recorded path must
still canonicalize to itself (rejecting a directory that moved or was replaced
by a symlink), and it must still resolve to the same `(workspace, project)`
(rejecting a checkout that would file this session's memory under a different
scope). A link failing either check is named on stderr and skipped, and the
next-newest link is tried. A corrupt `linked_at` timestamp is also reported and
never considered launchable. Falling through is never silent: the selected
project and path are always printed before the harness starts.

Once a checkout is selected, the launch is exactly bare `ai-memory run` in that
directory, including automatic harness selection. `continue` therefore accepts
`--workspace`, `--yolo`, and `--fresh`, but not native harness arguments or
`--executable`, whose meaning depends on a harness the user did not name.

## Picking a workstream

`ai-memory resume` presents all managed workstreams belonging to the **current
checkout**, then launches the selected named workstream there. Other repositories
and sibling Git worktrees are not included, even when they share a workspace,
project name, or remote URL. Running from a subdirectory of a checkout uses that
checkout's Git fingerprints and the nearest scope marker. To resume the newest
linked checkout from any directory, use `ai-memory continue` instead.

```bash
ai-memory resume
ai-memory resume --search auth
ai-memory resume --workspace work --limit 50
ai-memory resume --all        # every linked checkout, current one first
```

`--all` restores the cross-checkout view: it walks every checkout linked to
this server in the client-local registry (one per project), current checkout
first, with each checkout's own fingerprint-scoped, fully paginated query;
`--workspace` filters the registry before any request, and a checkout that can
no longer be resolved or queried is skipped with a note.
Listing reads the stable repository/worktree fingerprints without scanning the
working tree, so a large checkout cannot hold up the picker. The selected
launch still captures its normal Git checkpoint. A checkpoint reads the
working tree with libgit2 rather than `git status`, so it never runs a
program the checkout's own Git config names (a `core.fsmonitor` command or a
`filter` driver): under `--jail` the agent can write that config, and the
checkpoint runs on the host.

Use Up/Down to move between workstreams and Left/Right to cycle the
launch harness for the highlighted row. Each row remembers its choice while you
navigate. `auto` is the initial choice and preserves bare `ai-memory run`'s
discovery of the newest usable session; the remaining choices are supported
harness executables detected in the host `PATH`. Enter launches the displayed
workstream/harness combination. When the harness exits, including after Ctrl+C,
the workstream picker reopens with an updated list. Escape clears a non-empty
search, then returns to the shell when the search is empty; Ctrl-C always cancels.

Just type to filter workstream names with a case-insensitive substring search;
there is no search mode or prefix key. Results update immediately, and every
printable character (including `j`, `k`, `q`, and `/`) is literal search text.
Backspace removes a character and Ctrl-U clears the query. Enter launches the
highlighted result directly. Arrow keys navigate and switch harnesses without
leaving the search.
An empty result is not selectable; edit or clear the search to recover.

There is no default cutoff: the CLI fetches successive bounded server pages,
and the picker scrolls with Up/Down, PageUp/PageDown, Home, and End. `--search`
sets the initial query. An explicit `--limit N` caps results **after** that
initial search; clear or change the search without the limit to browse all rows.
`--workspace` checks the current checkout's resolved workspace, rather than
switching to another checkout.

The current selection leads the picker, followed by recent
activity. Each row identifies its workspace/project, activity age, selected
launch harness, and already linked harnesses. Choosing a different harness is
how an existing workstream can be continued in another agent. `--yolo` and
`--fresh` are forwarded to the eventual managed launch.

The picker does not read the private `client-projects.json` registry or fall back
to another checkout when this one has no workstreams. It revalidates the canonical
path and resolved scope before launching the selection. The server
receives only the repository/worktree fingerprints required for the existing
checkout-local listing, never a host path. It needs an interactive terminal;
scripts can continue to use `ai-memory workstreams --json` after selecting a
checkout themselves. Pagination requires an updated server; if an older server
ignores the page offset, the CLI reports that an upgrade is needed instead of
looping forever or silently presenting a truncated list.

## Automatic harness selection

With no harness name, `ai-memory run` inspects checkout-local sessions for
Claude Code, Codex, OpenCode, Pi, Crush, Kimi Code, Command Code, and both Kiro
CLI engines. Before scanning OpenCode sessions, it probes the exact `opencode`
executable once and uses that resolved major for discovery, launch, auto-wire,
and transcript import. Executable lookup, the version probe, and the child launch
share one captured environment with `--env` / `--env-file` overlays, including
case-insensitive `PATH`/`Path` replacement on Windows. A missing, malformed,
timed-out, or unsupported OpenCode
probe skips only OpenCode; discovery continues with every other available
harness. For an empty workstream it resumes
the newest session automatically. For an established workstream, server state
takes precedence: ai-memory resumes the most recently linked harness that still
has a usable local session. It never chooses a newer but obsolete session from
another harness merely because that file has a later timestamp. Kiro's v2 and
v3 candidates share one server agent identity, but the selected native engine
flavor remains exact. OMP, Grok, Antigravity, Copilot, Gemini, and Qwen remain available explicitly
but are not in the automatic pool. OpenCode's resolved major contributes one
adapter to the pool, so shared V1/V2 storage never duplicates a candidate.

OpenCode V2 normally delegates to one background service per user. That service
keeps the environment of whichever launch started it, so a plugin inside it
would report that launch's run id for every later session, and the server would
refuse those events and context requests. A managed launch therefore adds
`--standalone`, unless you pass `--server`. The generated plugin also ignores a
run id inherited by the shared service, so a session opened with plain
`opencode` is captured as an ordinary one. A service that was already running
keeps its old plugin until `opencode service restart`.

Bare mode accepts wrapper options but not harness-native arguments or
`--executable`, because their meaning depends on the selected harness. In a new
directory with no session in the automatic pool, it exits without creating a
workstream and suggests the explicit `ai-memory run <harness>` commands.

## First managed launch

An otherwise-empty workstream may adopt one of the requested harness's existing
native sessions. On an interactive launch, ai-memory inspects that harness's
store without modifying it and lists up to eight recent sessions whose recorded
working directory matches the current checkout. Choose one to resume it, press
Enter to accept the newest candidate, or choose `0` to start a new session.
Sessions from another checkout are never offered.

Adoption is only a bootstrap operation. Once any harness has linked a native
session or contributed portable message/tool/compaction history, the workstream
is established. If Claude established it and Codex has not joined it yet, for
example, `ai-memory run codex` creates a fresh Codex session and injects the
Claude workstream history. It does not inspect or select an older unrelated
Codex session. Returning to Codex later resumes the Codex session already linked
to that workstream.

Explicit native selectors always win. `--new NAME` always creates a fresh
native session for the new workstream. Scripted/noninteractive invocations and
launches without terminal input skip the chooser and start fresh. A launch that
exits before producing either a native session or portable history does not
consume the later adoption opportunity.

Before adding an ai-memory-owned resume selector, the launcher checks the exact
linked id in the harness's native store without modifying it. If the transcript
was deleted, cleared, or lost with a sandbox overlay, ai-memory starts a fresh
native session and repoints the same workstream when that session is observed.
An unreadable or malformed store is reported but is not mistaken for a missing
session. Codex compresses a rollout it has not written for a week to
`rollout-*.jsonl.zst` and restores the plain file when `codex resume` reopens
it. The compressed copy counts as the linked session, so the launch resumes it
and the transcript import reads it like the plain file. Use
`ai-memory run --fresh <harness>` to deliberately skip the linked
session and the adoption chooser. `--fresh` cannot be combined with a native
resume, continue, session, or fork selector. A fresh interactive launch still
exports the linked session as `AI_MEMORY_PREVIOUS_SESSION_HISTORY` when it is
available locally. This matters when Claude's new session uses a different
configuration home: the harness can read the bounded, checkout-validated old
session without ai-memory copying it into the server.

Codex's in-session `/new` command does not expose a trustworthy parent-thread
relationship. ai-memory therefore never guesses that the new thread owns the
managed workstream. If the linked thread exits without acknowledging its
context after `/new`, the wrapper explains that the intended thread must be
selected explicitly on the next managed run.

Codex writes a rollout for each sub-agent it spawns, and for internal threads
such as the Guardian reviewer, in the same day directory as the session that
started them. Their `session_meta` names the role (`source.subagent` or
`source.internal`, or a `thread_source` of `subagent`, `guardian_review` or
`memory_consolidation`). ai-memory never lists, adopts, resumes or imports one
of these as a session of its own, so a sub-agent written last does not replace
the top-level session as the one `ai-memory run codex` resumes. Codex refuses to
resume a multi-agent v2 sub-agent directly in any case (#2951).

When the linked session is missing and the checkout still holds another
session of that harness, an interactive launch that names its harness still
starts fresh but also names the newest one and the native selector that
resumes it, such as `resume <id>` for Codex. Running the same command again
with that selector right after the harness name is an explicit selector, so
that session is linked instead. The launcher never picks it on its own, and
it cannot tell whether that session is open in another terminal or linked to
another workstream; adoption stays a bootstrap operation.

To create a fork from a saved Codex session, use
`ai-memory run codex exec fork <session-id> [prompt]` or the `e fork` alias.
Put `fork` immediately after `exec` or `e`. The launcher preserves your
choice of parent even when the workstream already has a linked session.
It uses the new ID that Codex reports for the fork. Both forms conflict
with `--fresh`.

If you fork a Codex session outside ai-memory and the original is still
linked to the workstream, `ai-memory run codex` resumes the original. To
switch the same workstream to the fork, run this from the same checkout:

```bash
ai-memory run codex resume <fork-session-id>
```

When the managed run finishes successfully, the fork becomes the workstream's
current Codex session. Later runs without a session ID resume the fork. The
workstream keeps the history it already imported from the original.

## Several managed sessions on one server

While a run is live, MCP calls that name no scope go to the project it was
launched in, even if another session made a different project the last active one
(#2620). This needs a client that names its session on each call: Codex and
OpenCode 2 do, and Claude Code does through the session-aware bridge
(`ai-memory install-mcp --client claude-code --session-aware --apply`). An
explicit `workspace` and `project` still wins. See
[Managed launches](auto-scope.md#managed-launches) for each wiring and its
limits.

## What happens on each run

1. The host client resolves the normal workspace/project scope and a stable
   repository plus worktree fingerprint. When the project is the canonical path
   name the checkout's git remote derives, the client also sends that remote
   identity, and the server opens the run in the project hook capture uses for
   the checkout: the one already carrying the identity, else the project whose
   repository path contains the cwd, which a writer claims in place. A project
   created from a different folder name before identities were recorded is
   therefore reused rather than twinned under the derived name (#1182); a name
   from `--project` or a marker routes by name as before. If an
   identity-backed project still carries its legacy basename, this authorized write promotes the same UUID to
   its canonical path name and refreshes the wiki scope manifest before opening
   the lease; a post-commit manifest failure is returned as
   `manifest_warning` on either success or a later prepare error, retaining the
   first warning across busy retries and lease wait-out, printed once by the CLI,
   and left for startup repair. Pure request validation, including mutually
   exclusive workstream selectors, runs before promotion. It opens a 90-second
   renewable lease. One writer may own a workstream at a time, so
   two terminals cannot silently race its native-session pointers
   or delivery cursors.
2. Bare mode resolves the correct available harness. For an empty workstream,
   an explicit interactive adapter can offer matching local sessions for
   one-time adoption. Otherwise the adapter passes native arguments through in
   order and adds a create/resume selector only when the user did not supply one.
3. `AI_MEMORY_RUN_ID` marks lifecycle hooks as managed. When preparation
   selects a different harness from the newest linked one, the run pins that
   prior harness/session identity before the destination link can change
   recency. The host revalidates it against the checkout and, when available,
   exposes a private local visible-history dossier through
   `AI_MEMORY_PREVIOUS_SESSION_HISTORY`; no path or dossier body is sent to the
   server. SessionStart then links the
   actual native session and injects only the portable events that session has
   not seen. Crush, which has no SessionStart hook, receives the same bounded
   packet through a temporary `options.global_context_paths` entry. Kimi Code
   fires SessionStart but discards its stdout, so the kimi adapter's
   SessionStart hook only captures the event; it neither fetches nor links.
   The UserPromptSubmit hook issues the `/handoff` GET with the native
   `session_id` in the query; the server links the session and renders the
   packet atomically, and Kimi Code injects the hook's stdout as a user
   message before the turn. A pending single-use handoff remains additive:
   it is placed before the managed packet, and both delivery claims commit
   together only after the full handoff/packet/brief response is assembled.
   A manual handoff that nothing ties to this project is offered by id instead
   of being claimed (#2620): it records no source session, its `cwd` lies
   elsewhere, and its project was a guess or predates 3.8. List it with
   `memory_handoff_list` and accept it by id, or leave it open.
   Direct launches continue to use the same handoff path without a managed
   packet.
4. When the child exits, ai-memory reads the native transcript store without
   modifying it. A session named on the command line (or chosen before the
   spawn) is the one it reads. Otherwise a session linked during the run under
   its `AI_MEMORY_RUN_ID`, even the workstream's current one, is read when the
   native store holds it for this checkout; only without such a link does it
   look for the newest session in the checkout, which a concurrent launch
   there could own. Visible user/assistant messages, completed tool calls/results,
   compaction summaries, and a non-mutating Git checkpoint enter an append-only
   workstream ledger. Hidden reasoning and unsupported/private records are
   excluded and recorded as extraction-loss annotations. So is a record over
   the 1 MiB per-record cap, usually an image in a tool result: it is skipped
   rather than failing the import, and a note marks the gap. Because the
   skipped record may have been a tool call, a later result in that turn that
   carries no call id is treated as having an unknown call. The checkout's
   `[capture] ignore_paths` applies before upload, with the live hook's
   decision table: an excluded tool call and its result never enter the
   ledger, one the policy cannot prove safe keeps only its tool family, and a
   result whose call was imported by an earlier run is dropped under a
   policy. Messages are unaffected. Under allowlist capture mode a checkout
   without a marker uploads no events at all, as the live hook emits none
   there; the run still finishes.

   Claude process can write one run across several native transcripts when
   `/clear` starts a new conversation. The launcher enumerates those
   continuations, imports each abandoned transcript oldest first as a
   non-final ledger segment, and only then finalizes the run on the newest
   session. Thus pre-clear turns keep their original native-session identity,
   while the next managed launch still resumes the conversation after the last
   `/clear`.

   For ID-selected runs, Claude's `SessionStart` with `source: "clear"` also
   updates the live hook binding, so capture continues before the launcher
   exits. The transition requires the same operator, harness and checkout,
   an active lease and current Write access. Ordinary events cannot change
   the binding; a replayed `clear` for an abandoned native session is
   refused. The previous transcript remains in the workstream's
   native-session history, so an in-session `/resume` back to it
   (`SessionStart` with `source: "resume"`) moves the binding back under the
   same checks. A `resume` is admitted only for a native session this
   workstream already held and that no other live run currently holds.

   Antigravity's in-app `/clear` (alias `/new`) also starts a new conversation,
   but its hook payload does not say so, and an `agy -p` that the agent runs as
   a tool inherits the run id and looks the same. The native hook therefore
   reads `history.jsonl`, where `agy` files the command under the conversation
   it closes, and names that conversation. The server moves an ID-selected run
   only while it still holds the named conversation. On exit the launcher
   imports and finalizes the closed conversations before the last one. The
   shell and PowerShell fallback hooks do not read the history, so with them
   the events after a `/clear` are still refused. Switching to an earlier
   conversation with `/resume` inside `agy` does not move the run either.

   A harness you come back to resumes its own conversation, whose session the
   previous run already ended. It still receives everything the ledger gained
   since its last turn. A pending handoff stays open in that case, because an
   ended session may not claim one. Claude Code caps a hook response at 10,000
   characters, so there the packet leaves out completed
   tool steps and import notes, shortens the checkpoint, and then drops the
   oldest messages. A message that is still too long loses its middle and keeps
   its ending. The recovery snapshot of another unfinished session and the
   profile digest are included only if there is room left.

   Each delivered workstream packet begins with a versioned origin marker. If Claude Code
   persists that packet and its `Read` tool returns it, the Claude transcript
   normalizer excludes the marked result instead of feeding delivered history
   into the ledger again. It also recognizes the pre-marker packet header for
   compatibility with existing native sessions.
5. Imports use deterministic event ids, incremental source cursors, immutable
   sanitized JSONL segments, and bounded batches. Long transcripts stream in
   bounded pages (up to 16 pages of 4,096 events, 32 MiB serialized event bytes,
   32,768 source records, or 64 MiB source bytes per managed exit), advancing
   `source_cursor` monotonically after each page and carrying `[capture]
   ignore_paths` tool-call exclusions across page boundaries so peak memory
   stays within one page and later runs resume where the previous run stopped.
   A retry cannot duplicate history. The native process's exit code is preserved.
6. Command Code, Kiro CLI and Antigravity CLI have no native session-end hook,
   so for them the run then finalizes the session itself (again after a
   resume), as `ai-memory finalize-session --reopen` would: summary, handoff
   and opt-in SessionEnd consolidation. It does this only for a session named
   on the command line, chosen before the spawn, or linked during the run,
   never for one it had to look for. If finalizing fails, it prints the exact
   `finalize-session` command to run instead. Outside `ai-memory run`, a
   headless `agy -p --output-format json` run emits `conversation_id` on stdout
   ([Antigravity headless docs](https://antigravity.google/docs/cli/headless/)),
   which scripts can pass to
   `ai-memory finalize-session --agent antigravity-cli --session-id <id>`.

The next harness receives a bounded recent delta because no agent context window
can safely absorb an unbounded transcript. The complete visible ledger remains
searchable from inside a managed agent process:

```bash
ai-memory workstream-search "scope resolver decision"
ai-memory workstream-search --limit 50 --json "failed migration"
ai-memory workstream-search '"title: release notes"'
ai-memory workstream-search --before-sequence 42 --limit 20
```

The ledger searches event content. It ignores a leading `title:`, `body:` or
`content:` filter. Inside a double-quoted phrase these words are part of
the search, so the third example also requires the word `title`.

`AI_MEMORY_WORKSTREAM_ID` supplies the id automatically inside the child. From
another shell, pass `--workstream-id <uuid>` explicitly. Pass
`--before-sequence <seq>` without a text query to page backwards through events
older than `<seq>` (combining `--before-sequence` with a non-blank text query is
rejected). Use the last sequence on a page as the next cursor. An empty
page ends the history. If a server returns an event at or after the cursor,
the CLI exits with an error before printing the page. Upgrade older servers
to 3.7 or later for cursor support. Search results preserve
the source harness, role, event sequence, and content. Historical tool activity
is labelled completed evidence and must never be replayed as a pending call.

OpenCode V1 tool failures contribute their visible `state.error` text as a
result, with `status: "error"` and `is_error: true` in the ledger metadata.
Successful calls keep their ordinary `state.output` result.

OpenCode 2 tool failures contribute their visible error text as a result, with
`status: "error"` and `is_error: true` in the ledger metadata. Successful calls
keep their ordinary `state.content` text parts.

OpenCode 2 compaction messages import their `summary` as a compaction event
(and, when a failed compaction has no summary, `error.message`). The V1 adapter
already imported compaction parts the same way.

Crush cursors fingerprint every message revision in the newest one-second
timestamp bucket. This preserves inserts whose UUID sorts below the prior
cursor and edits whose native timestamp did not advance. Exact recovery ranges
also retain the captured endpoint fingerprints, so a revision written later in
that second is not pulled backward into an earlier interval. Each import reads
its events and cursor from one SQLite snapshot, so a concurrent native write
remains available to the next import. Baseline cursor timestamps and revision
fingerprints also share one snapshot.

OpenCode V1 and OpenCode 2 cursors fingerprint the same way, over the newest
`time_updated` millisecond bucket. Both native stores stamp `time_updated` with
`Date.now()` rather than a unique revision number, so an in-place update keeps
the same `(time_updated, id)` pair; the boundary fingerprints let the next
export re-emit a same-millisecond revision or lower-id insert without replaying
unchanged records. A pair-only cursor persisted before these fingerprints still
deserializes and keeps its original strict id-ordering scan.

Search and tail also return optional `source_record_id` and `metadata` fields.
The text CLI prints the source record and correlation metadata as escaped JSON;
`--json` preserves these fields for consumers. Older server responses without
them remain readable. Startup context packets keep their existing format and
omit these additional fields.

Source labels and string metadata values are scrubbed with the server's
configured sanitizer **before** the 512-byte UTF-8 cap. The metadata allowlist
matches the shipped adapters: string `tool`, `tool_call_id`, `tool_use_id`,
`parent_id`, `summary_type`, and `status`; boolean `is_error`; signed 32-bit
`exit_code`; and unsigned 64-bit `loss_count`. Unknown keys, nested objects,
arrays, and wrong scalar types are discarded. Empty metadata is omitted. These
labels describe untrusted historical evidence; they cannot grant authority,
choose a project, or prove a tool's success independently.

The same scrub and allowlist protect legacy SQLite rows during search/tail,
without rewriting them. Malformed metadata or legacy dumps over 16 KiB return
no metadata. Existing raw segments are not rewritten by a read. The ledger's
FTS query, ranking, ordering, and limits remain unchanged; provenance is fetched
in the existing event query, without additional per-result SQL reads.

`event_id` remains the deduplication key. Native adapters derive it from the
original source before provenance redaction; truncating or redacting two source
labels therefore cannot merge distinct event ids. Repeating an event is a
no-op when its stable identity (`agent`, `native_session_id`, `kind`) matches.
The first indexed content, role, timestamp and provenance remain unchanged,
even if a later upload differs or the sanitizer's patterns have changed. This
also permits replay of legacy rows above today's write bounds; read-time
provenance sanitization still applies. Changing the stable identity is rejected
and the SQL batch rolls back. A rejected immutable raw segment is not indexed;
a corrected retry can import the valid batch without advancing history for the
rejected one. Finished runs retain the existing no-op behavior for late events,
including new event ids; their history and latest sequence do not advance.

Client event ids beginning with `managed-run:` are refused before raw storage,
including on retries of a finished run. This namespace belongs to the server's
checkpoint and extraction-loss events, which it appends when completing an
active run.

## Degraded offline launches

An explicit `--project-id` or a cached checkout binding selected for the
launch requires a reachable server for both resumed and new workstreams.
The server authorizes and confirms the selected project ID. The degraded
launch journal and spooled hook events recover by workspace and project name.
If you intend to use name-based routing, pass `--project NAME` to
`ai-memory run`. This selects the name in place of the cached binding.

The managed launcher first sends `GET /healthz`. Any HTTP answer counts as
reachable, including a 404 from an older server. If the probe fails, a
name-based launch can continue offline unless the server is explicitly
required. The launcher prints the URL it tried and starts the harness.

- **Unavailable during the run**: no workstream lease or cross-harness context
  packet, immediate transcript import, or handoff delivery. Nothing that needs
  the server runs: no prepare, lease, link, heartbeat, context fetch, status
  check, finish, or import.
- **Recovered afterward**: recovery requires both the `ai-memory run` client
  and server to be upgraded to the release that provides `ai-memory recover`
  and modern per-item hook acknowledgements. The harness's ai-memory lifecycle
  hooks (if installed) spool events locally. After the child exits, the launcher
  discovers its native session and appends only bounded metadata (never
  transcript content or secrets) to an owner-only local recovery journal. Run
  `ai-memory recover` when the server returns: under the spool's exclusive
  drain lock it first quarantines entries correlated to each journaled session,
  drains unrelated entries, then re-exports the exact native transcript and
  replays session start, content, and session end through the existing
  sanitized `/hook/batch` backfill path. A successful replay deletes the
  quarantine; failure restores it. Antigravity's transcript cannot be read back
  to an exact end position, so its degraded launch is still journaled explicitly
  as spool-only and recovery never invokes its exporter. The next managed launch
  that resumes the conversation imports what the ledger is missing. Its correlated entries
  are quarantined and the journal clears as `recovered-via-spool` only after
  their durable delivery was confirmed.
  An empty spool, a correlated prior drop, or a launch with no hook evidence
  stays journaled with a manual-repair status. Stable recovery ingest keys retain the
  exact session, agent, event kind, and sanitized event identity until
  session/project deletion; an ordinary writer cannot preclaim one for another
  event. Ordinary hook keys still expire after 30 days. An existing MCP
  registration still degrades to no-recall during the outage rather than
  blocking the session.
- **Sessions**: because no lease exists there is no mutual exclusion against
  another launcher in the same checkout, so a degraded launch never adopts or
  resumes a session implicitly. An explicit native session selector still
  resumes the named session; before such a resume the launcher persists the
  native adapter's exact pre-launch cursor, and recovery exports only records
  after it. If that cursor cannot be proven, the launch remains usable but is
  not journaled for automatic replay. Otherwise the launcher snapshots
  checkout-local candidates before spawn and journals only when exactly one new
  session appears. Ambiguous concurrent launches are not journaled and print
  the manual `backfill --force --session <id>` recovery action.
- **Auto-wire**: the first-launch hook install still happens (it is local and
  idempotent, and capture must spool offline), but no MCP entry is registered
  for the now-unreachable server and no completion sentinel is written, so the
  next online launch finishes the wiring. Existing registrations are never
  touched.
- **Attribution**: the child is launched without `AI_MEMORY_RUN_ID` /
  `AI_MEMORY_WORKSTREAM_ID`, so its SessionEnd hook cannot attribute the
  session to a server run that never happened.
- **Exit code**: the child's own exit code is returned; the launch itself is
  not an error.

When the child exits, the launcher prints that the run was not recorded on the
server, how many hook events remain spooled locally, and that the run was
journaled for `ai-memory recover`. The journal is capped at 256 entries;
once full it refuses new entries with an actionable warning instead of evicting
unrecovered work. It is written atomically as owner-only local state; Unix lock opens use
`O_NOFOLLOW` and the atomic replacement rechecks the destination immediately
before rename. Windows applies an owner-only ACL and rejects observed symlinks,
but reparse-point race hardening still requires the PR `windows` CI lane before
merge. Spooled events remain separately
bounded: they are dropped after the configured number of failed drain passes
(8 by default), 7 days of age, or the 10,000-file spool cap. For a planned
outage set `AI_MEMORY_HOOK_SPOOL_MAX_ATTEMPTS=0` to disable only the
attempt-count drops (see `docs/install.md`).

If the server dies *during* a run, after the lease was acquired, the exit
code is still preserved. The journal records the original run id, native
session locator, absolute store path, and exit code; repository branch and path
state are not persisted. Recovery retries validate the exact ordered semantic
transcript interval and native identity, and omit a regenerated checkpoint, so
repository changes during downtime are not claimed as the failed run's state and
a successful finish cannot create a second checkpoint event.
`ai-memory recover` uses the owner-authorized `/recover/finish` route to resume
an expired original run only when no newer run superseded it; ordering is the
explicit `(started_at, SQLite insertion order)` tuple, so timestamp ties cannot
revive an older run. Another operator, a superseded run, and any finished-run
payload that is not an exact replay of already indexed events/cursor/exit state
remain refused.
Successful entries are removed, while failed entries remain with a bounded
sanitized reason. Each journal request and the whole journal pass have time
budgets. A spool pass that drops anything is reported incomplete and keeps all
journal entries; correlated entries are quarantined before that pass and can
only be deleted after a later clean pass and exact transcript replay. By default,
if the server is still unreachable, `recover` exits successfully and prints
the remaining spool/journal counts and startup guidance.
When the server is reachable but the journal is unreadable, `recover` still
drains the hook spool. It preserves the journal for repair, reports its error
alongside the spool counts, and exits with status 1.

Use `ai-memory recover --strict` before tearing down an ephemeral machine.
It exits with status 1 if the server is unreachable, the spool drain is
incomplete, any session failed, the journal could not be read, or any journal
entries remain. The flag changes only the exit status. You can combine it
with `--json` for the same report.

To require a reachable server for a name-based launch, pass `--require-server`,
set `run.require_server = true` in `config.toml`, or export
`AI_MEMORY_RUN_REQUIRE_SERVER=true`. The error gives the probe URL and the
agent never starts.

Both the offline warning and the error when the server is required name the
URL the probe requested, `<server>[<base path>]/healthz`. The client log records each probe
with its URL, result and elapsed time: a failed probe at `warn`, so the default
log level shows it, and an answered one at `debug`. A refused connection fails
in milliseconds; a host that never answers takes the 2-second probe timeout
and logs `timed_out=true`.

Two client settings change the probe for a slow or flaky link (#3338, #3347):

- `[run] launch_probe_timeout_ms` (or `AI_MEMORY_RUN_LAUNCH_PROBE_TIMEOUT_MS`)
  sets how long the probe waits for an answer. The default is 2000. Values
  from 100 to 30000 are accepted; anything else stops the command with an
  error naming the key.
- `[run] launch_probe_retries` (or `AI_MEMORY_RUN_LAUNCH_PROBE_RETRIES`) sends
  up to two more probes after one gets no answer, waiting 100 ms before the
  first retry and 200 ms before the second. The default is 0. Any HTTP answer
  stops the retries. Only the probe is repeated: the request that opens the
  workstream is sent once. A probe that will be retried logs at `debug` and
  the retry at `info`, so only the last failure is a warning.

With both at their limits, an unreachable server delays the launch by about
90 seconds before it falls back or fails. A `--jail` launch passes values that
differ from the defaults into the jailed re-run, which cannot read
`config.toml`.

## Native identity privacy

New managed bindings accept the exact original native identity only when it is
nonempty, at most 512 UTF-8 bytes, free of controls and unsafe invisible
formatting, and unchanged by the privacy scrubber. IDs are never trimmed,
normalized, truncated, or replaced with a redaction placeholder to make a
binding succeed. Existing vendor IDs and generated fresh-session UUIDs remain
supported. Each adapter retains its own path and selector restrictions.

The launcher validates prepared and linked IDs from older servers before resume
or native-store use, and validates finish identities before serialization.
Configured privacy rules also apply to post-launch status and discovered IDs
before transcript export and finish transport.
HTTP ingress applies the configured privacy rules before segment writes; the
writer also validates identities before link/import SQL, after the existing
owner and current Write checks on finish. A refused hook auto-link still leaves
regular sanitized shared observation capture and legacy UUID/v5 session routing
intact. A run without a native ID keeps its existing unbound checkpoint behavior.

`workstream-search --json` keeps its existing String field: an invalid historical
`native_session_id` is returned as `""` (UNKNOWN), which cannot be used for a new
managed binding. Valid identities retain their exact bytes. The stored value,
event content, rows, source cursor, and shared history are not rewritten. The
CLI repeats the privacy projection for older-server responses.

This boundary establishes identity representation and privacy only. It does not
prove a native file exists, authenticate a source ID, correlate a run with an
event, or establish a tool outcome. SQL refusal remains transactional; this
change does not add an atomic disk/SQL seal or change lease/retry policy.

## Native adapter behavior

| Harness | Fresh native session | Returning native session | Read-only source |
|---|---|---|---|
| Claude Code | generated `--session-id` | `--resume <id>` | `~/.claude/projects/**/*.jsonl` |
| Codex | native default creation | `resume <id>` | `~/.codex/sessions/**/rollout-*.jsonl`, or the `rollout-*.jsonl.zst` copy Codex keeps of a rollout idle for a week (the plain file wins when both exist) |
| OpenCode V1 | native default creation | `--session <id>` | `~/.local/share/opencode/opencode.db` opened read-only; selected when the exact launch executable reports major 1 |
| OpenCode V2 | native default creation | `--session <id>` | same `opencode.db` filename, using the `session_v2`/`session_message` tables and, since OpenCode 2.6, the assistant parts in `session_part`; selected when the exact launch executable reports major 2 |
| Pi | generated `--session-id` | `--session <id>` | `~/.pi/agent/sessions/**/*.jsonl` |
| Crush | native default creation | `--session <id>` | `<data dir>/crush.db` opened read-only: `options.data_directory` from Crush's JSON configs, else the closest `.crush` up to the git worktree root, else `<cwd>/.crush` |
| Kimi Code | native default creation | `--session <id>` | `$KIMI_CODE_HOME/sessions/*/*/agents/main/wire.jsonl` |
| Command Code | native default creation | `--session <uuid>` | `~/.commandcode/projects/*/<uuid>.jsonl` |
| Kiro CLI v2 | native default creation | `--resume-id <uuid>` | `$KIRO_HOME/sessions/cli/<uuid>.jsonl` (+ sibling `<uuid>.json` metadata) |
| Kiro CLI v3 | native default creation with `--v3` | `--v3 --resume-id <v3_id>` | `$KIRO_HOME/sessions/<checkout-bucket>/<v3_id>/messages.jsonl` (+ sibling `session.json` metadata; `<v3_id>` is `sess_<uuid>` or v2-migrated `cli_<uuid>_<suffix>`) |
| OMP | native default creation | `--resume=<id>` | `<agent dir>/sessions/**/*.jsonl`, or the XDG session directory described below |
| Grok Build CLI | generated `--session-id` | `--resume <id>` | `$GROK_HOME/sessions/*/*/chat_history.jsonl` |
| Antigravity CLI | native default creation | `--conversation <id>` | `~/.gemini/antigravity-cli/conversations/<id>.db` metadata; user prompts from `history.jsonl`; visible replies and execution records (and print-mode prompts) from that conversation's bounded `brain/<id>/.system_generated/logs/transcript{,_full}.jsonl` |
| GitHub Copilot CLI | generated `--session-id` | `--resume=<id>` | `$COPILOT_HOME/session-state/<uuid>/events.jsonl` (`COPILOT_HOME` defaults to `~/.copilot`) |
| Gemini CLI | generated `--session-id` | `--resume <id>` | `$GEMINI_CLI_HOME/.gemini/tmp/<project>/chats/session-*.jsonl` (`GEMINI_CLI_HOME` defaults to `$HOME`) |
| Qwen Code | generated `--session-id` | `--resume <id>` | `<base>/projects/<sanitized-cwd>/chats/<uuid>.jsonl`, where `<base>` is `$QWEN_RUNTIME_DIR`, else the settings' `advanced.runtimeOutputDir`, else `$QWEN_HOME`, else `~/.qwen` |
| JetBrains Junie CLI | native default creation | `--session-id <id> --resume` | `$JUNIE_HOME/sessions/<id>/events.jsonl` (+ sibling `summary.json` metadata; `JUNIE_HOME` defaults to `~/.junie`) |

OMP's agent directory is `~/.omp/agent` for the default profile and
`~/.omp/profiles/<name>/agent` for a named profile. `PI_CONFIG_DIR` changes the
`.omp` root relative to the user's home. The default profile can also use
`PI_CODING_AGENT_DIR`. On Linux and macOS, sessions move to
`$XDG_DATA_HOME/omp/sessions`, or `$XDG_DATA_HOME/omp/profiles/<name>/sessions`
for a named profile, when that OMP directory exists and the agent directory
has not been relocated.

Command Code v3 transcripts are self-describing and append-only. The adapter
requires the UUID filename, header id, and canonical header `cwd` to agree
before discovery or resume. Its 1.14.1 allowlist was checked against both the
integrity-matched published package and a sanitized live fixture. It imports
visible messages, compactions, and branch summaries, retains `parentId` as
branch provenance, and excludes hidden thinking, images, harness-injected
messages, provider/model metadata, custom/Mod records, and every sidecar. An
unknown transcript version fails closed until audited.
The default executable is `command-code` on Unix and `cmdc` on native Windows;
`commandcode`, `cmdc`, and `cmd` are accepted launcher aliases. Exact user
`--session`, `--resume`, `--continue`, and fork choices remain authoritative.
The experimental unsandboxed Mod API is not used.

An explicit native selector such as Claude's `--resume`, OpenCode's `--session`,
Codex's `resume`, Antigravity's `--conversation` / `--resume` / `-r` / `--continue`, Copilot's
`--resume` / `--continue` / `--session-id` / `--connect`, Gemini's
`--resume` / `-r` / `--session-id` / `--session-file`, or Qwen's `--resume` /
`-r` / `--continue` / `-c` / `--session-id` / `--fork-session` wins.
ai-memory links the selected native session and resets an unrelated adapter
cursor rather than assuming it belongs to the old session. Claude's `--resume`
also takes a session name or the absolute path of a transcript; neither is the
session id, so ai-memory links the id the session reports at start. A
transcript resumed by path from outside `~/.claude/projects` is linked but not
imported, because the adapter reads only that directory. A fork (Claude's,
Grok's or Command Code's `--fork-session`, OpenCode's `--fork`) writes a new
session, so ai-memory no longer expects the run to continue the session it
forks from. It links the session the fork reports or writes instead, or the id
Claude's or Grok's `--session-id` names.

When the linked Claude session is a Claude Code background session that is
still running in the daemon, Claude refuses `--resume <id>` when another flag
comes with it (seen with `--model`, `--effort` and
`--dangerously-skip-permissions` on Claude Code 2.1.287; a bare `--resume`
attaches) and points at `claude attach <id>`. Only when the
transcript shows the session ran in the background (`sessionKind: "bg"`)
does ai-memory ask `claude agents --json --cwd <checkout>`. When that lists the
session as a live background one in this checkout, it launches
`claude attach <id>` with the listing's short id instead. Native arguments are
not passed to the attach client. In the Claude Code 2.1.288 lifecycle validation,
no new `SessionStart` was observed from the attach client; the background
worker's hooks carried the background session id. Delivery of a pending
workstream context packet through attach remains unverified: that validation
did not exercise a pending packet. The launcher reports this limitation and
suppresses the missing-acknowledgement warning for attach. (#1052)

When the attach client detaches or exits early, the managed run finishes with
the client's exit status and imports the linked transcript available at finish.
It neither stops the daemon nor waits for the background turn to complete;
events written after that import remain outside it. In the same validation,
Ctrl-Z detached with exit 0, and terminating only the attach client produced
exit 1 while the daemon continued and emitted `Stop` after the run finished.

A failed, unavailable or unexpected `claude agents` listing keeps the native
resume and its original flags. That fallback can still encounter Claude's
refusal to resume a live background session with flags. The lifecycle test
injected an exit-127 listing and an incompatible JSON object, then exercised
the real resume and backend; an older Claude binary without `agents` was not
tested. These observations are recorded in the
[PR #1067 lifecycle validation](https://github.com/akitaonrails/ai-memory/pull/1067#issuecomment-5962340148).

Claude Code background sessions run inside the Claude Code daemon, separately
from the attach client. Their hooks use the daemon worker's inherited
environment: the 2.1.288 validation observed an `AI_MEMORY_RUN_ID` from an
earlier launch, different from the current attach runs. A daemon hook therefore
does not by itself identify the current attaching run. When a managed Claude
session attaches to one (`/resume` on a session shown as
"running in the background"), the conversation goes on in the background
session's transcript. At the end of the run, ai-memory looks for a transcript
written during the run whose `sessionKind: "bg"` records name the run's own
session as the attached client and this checkout as `cwd`, and finishes the run
on that background session, so the next launch resumes it instead of the empty
foreground session. A background session attached by another launch is never
taken. (#1050)

Crush has no hooks to link its session: a fresh Crush launch claims the one top-level session
created while it ran (its title and sub-agent sessions do not count), and
imports nothing, with a warning, when another launch on the same store created
one too; resume that session with `--session <id>` to link it. `--continue`
claims the one session it touched on the same terms. When the data directory
lies outside the project, as a global `data_directory` does, other projects'
sessions share it and Crush records no directory per session, so a run claims
only a session that edited a file in this project (its sub-agents' edits
count), and only when it is the one; otherwise it imports nothing, with the
same warning. The store's real location decides, so a `.crush` symlinked to a
shared directory is shared. Another project's session that edited a file here
still counts as this project's.
Pi and OMP `--session-dir` values and Crush `--data-dir` values are passed
through unchanged and used as the read-only import root. Without `--data-dir`,
ai-memory finds Crush's data directory as Crush does, except that it does not
run a `crushrc` to read one set only there; pass `--data-dir` in that case. Native store
environment overrides are also honored:
`CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `XDG_DATA_HOME`,
`PI_CODING_AGENT_SESSION_DIR`, `PI_CODING_AGENT_DIR`, `KIMI_CODE_HOME`,
`KIRO_HOME`, and `GROK_HOME`, plus OMP's `PI_CONFIG_DIR`.
OMP profile selection follows a leading `--profile`, then `OMP_PROFILE`, then
`PI_PROFILE`. A named profile ignores `PI_CODING_AGENT_DIR`. A `--profile`
later in the command line is left to OMP; use `OMP_PROFILE` or
`--env OMP_PROFILE=<name>` so ai-memory can resolve the same profile.

Blank directory overrides (empty or whitespace-only values) count as unset.
Session import, hooks and MCP use their fallback paths, and `ai-memory run`
removes those values from the child environment. Profile variables follow a
different rule: an empty `OMP_PROFILE` selects the default profile and still
takes precedence over `PI_PROFILE`.
Export these in the environment `ai-memory run` itself sees, or pass them with
`--env` (below), not only inside a harness wrapper script. `ai-memory run`
resolves the native session directory, and auto-wires hooks and MCP, from that
environment; if the harness writes its transcript under a custom
`CLAUDE_CONFIG_DIR` that `ai-memory run` cannot see, the two disagree and the
native transcript import fails. When you use per-account
config directories, set the variable before invoking `ai-memory run` (or in the
same wrapper that also runs it), so hook installation and native-session
resolution agree.

A repeatable `ai-memory run --env KEY=VALUE <harness>` (and `--env-file
<path>`, one `KEY=VALUE` per line, blank lines and `#` comments skipped) is
the first-class alternative to the `env KEY=VAL harness` wrapper-alias
pattern above: it is a wrapper-owned flag, so it must precede the harness
name, and the resolved environment reaches the spawned harness process,
`ai-memory run`'s own native-session resolution, *and* first-launch auto-wire.
Hooks, MCP and transcript import then follow the same config home, which is the
`CLAUDE_CONFIG_DIR`-agreement requirement described above, without exporting the
variable into the invoking shell first. A later `--env` overrides a same-key
`--env-file` entry; neither expands nor interprets the value, so let the shell
expand `$HOME` on the command line and write absolute paths in an
`--env-file`. Manual `install-hooks` / `install-mcp` do not take `--env`; they
read their own environment.

Automatic harness selection (bare `run`, `continue` and `resume`) scans the
store the launch resolves from that same environment, so a checkout whose
sessions live under a custom `CLAUDE_CONFIG_DIR` is found when the variable is
set. Whenever the client links a session, at launch or when the run finishes,
it also records that session's store in the client-local `client-projects.json`.
If a later launch cannot find the linked session in the store it resolves and
the recorded store is a different directory, the launch stops with an error
naming both directories instead of starting fresh and repointing the workstream
away from a session that still exists. Relaunch with the same variable (or
store flag) to resume it, or pass `--fresh` to start a new session. Sessions linked before this record
existed, and a session missing from its own recorded store, still start fresh
as before.

The Pi-family adapter
also recognizes a complete `.jsonl.<nonce>.tmp` atomic-write file when a native
process exits before renaming it; incomplete final JSONL records are never
imported. Help, version, and known utility subcommands pass through without
session flags. Claude/Pi/OMP print mode, Codex `exec`, OpenCode/Crush `run`,
redirected input, and other noninteractive launches never open the adoption
chooser.

`ai-memory run --yolo <harness>` and `ai-memory run <harness> --yolo` both use
the harness's native dangerous mode. The translation is Claude Code
`--dangerously-skip-permissions`, Codex
`--dangerously-bypass-approvals-and-sandbox`, OpenCode `--auto`, Pi `--approve`,
Crush `--yolo`, Kimi Code `--yolo`, Command Code `--yolo`, Kiro CLI v2
`--trust-all-tools`, Grok Build CLI `--yolo` (equivalent to its
`--always-approve` option), Antigravity CLI
`--dangerously-skip-permissions`, GitHub Copilot CLI `--yolo` (equivalent
to its `--allow-all` option), Gemini CLI `--yolo` (avoiding duplicates with
`-y`, `--yolo`, or `--approval-mode`), Qwen Code `--yolo` (with the same
exceptions as Gemini), and JetBrains Junie CLI `--brave`. Kiro takes `--trust-all-tools` on both engines,
but only as a `chat` option, so ai-memory places it right after `chat`, or
starts the launch with `chat --trust-all-tools` when it has no subcommand. An
`--agent-engine` other than v2 or v3 gets a notice and no unverified flag.
OMP currently needs no added flag. ai-memory does not add a duplicate when the
translated native flag is already present.

Managed support is intentionally narrower than the general integration matrix.
IBM Bob, Devin CLI, Cursor, and other agents may
have MCP or lifecycle-hook support without native managed resume. Contributors
adding another managed harness must follow the [managed-harness contribution
protocol](managed-harness-contributions.md), including read-only extraction,
pre-turn context delivery, migration invariants, deterministic tests, and an
opt-in real-harness acceptance pass.

### Codex shared-daemon recovery (#987)

Recent Codex releases run sessions through a shared background app-server
daemon (`codex agents` lists it). The daemon keeps the environment it started
with, and the lifecycle hooks it launches inherit that environment, including
the `AI_MEMORY_RUN_ID` of whichever managed run auto-started it. When a later
managed Codex SessionStart reports that finished id, ai-memory ignores it as
authority and searches only the request's already-resolved repository, exact
checkout cwd, and operator bucket. The server adopts a replacement only when
exactly one live, undelivered Codex run is waiting there, and it selects plus
links that run in one writer transaction. Multiple candidates, an active id
whose scope, checkout, or owner does not match, and a run already linked by
another session all fail closed.

That recovery only covers a finished run at SessionStart. While the run that
started the daemon is still open, its id is valid, so another managed Codex
would report to the wrong run. `ai-memory run codex` therefore adds
`--no-daemon` to interactive, `resume` and `fork` launches: the session runs in
its own server with its own environment. It does not stop a daemon that is
already running, but the session is not one of that daemon's sessions, so
features that go through the daemon, such as remote control, do not reach it.

The option is left out when you pass `--remote` and for `codex exec` (which
never uses the daemon). Codex utilities such as `agents`, `queue`,
`migrate-rollouts` and `migrate-nfs-db` pass through without `--no-daemon`
or a `resume` prefix, even if the workstream has a linked session.
A Codex release whose `--help` does not list `--no-daemon` launches unchanged,
and the recovery above still applies (checked on Codex 0.179).

## Installation and recovery

Managed runs need current ai-memory lifecycle hooks so SessionStart can receive
the portable delta. Refresh them after upgrading:

```bash
ai-memory install-hooks --agent claude-code --apply
ai-memory install-hooks --agent codex --apply
ai-memory install-hooks --agent opencode --apply
ai-memory install-hooks --agent pi --apply
ai-memory install-hooks --agent omp --apply
ai-memory install-hooks --agent kimi-code --apply
ai-memory install-hooks --agent kiro-cli --apply
```

Kimi Code hooks installed as native `ai-memory hook` commands automatically
pick up the current delivery behavior when the binary is upgraded. A
script-fallback installation must rerun the Kimi Code `install-hooks` command
after upgrading so its staged scripts are refreshed. Current hooks deliver
handoffs at `UserPromptSubmit`; Kimi discards `SessionStart` stdout.

Known Kimi Code adapter limitations: subagent transcripts
(`agents/<id>/wire.jsonl` other than `main`) are not imported in v1 and are
recorded as an extraction-loss annotation; the session bucket directory name
is a one-way hash of the working directory, so discovery always reads
`state.json`'s current `cwd` field or legacy `workDir` alias and never parses
the bucket name. Conflicting aliases or a persisted id that disagrees with the
session directory are rejected. Event ids derive
from the SHA-256 of the raw wire.jsonl line, so two byte-identical lines
collapse into a single ledger event. That can only happen with identical
content in the same millisecond, because Kimi Code stamps each record with
`time`.
The incremental cursor stores both the complete-record byte offset and a
SHA-256 of that imported prefix. Normal appends resume at the saved offset;
if Kimi rewrites `wire.jsonl` in place, ai-memory resets to the beginning and
replays the file, with stable event ids deduplicating records already in the
workstream.
Legacy sessions that keep `wire.jsonl` directly in the session directory
(the pre-`agents/` layout the kimi session-store still reads through its
stat fallback) are neither discovered nor imported in v1. The native
contract was reverified against Kimi Code v0.34.0. The managed launcher accepts
`kimi`, `kimi-code`, and `kimi-cli`; all three resolve the installed `kimi`
executable.

Kiro's version-aware adapter was live-tested with authenticated Kiro CLI
2.16.2 in both engines. V2 uses UUID session IDs and the flat
`$KIRO_HOME/sessions/cli/<uuid>.json` plus `<uuid>.jsonl` store with v1
`Prompt`, `AssistantMessage`, and `ToolResults` events. V3 uses incompatible
`sess_<uuid>` IDs (or `cli_<uuid>_<suffix>` for v2 sessions migrated by the v3
engine) and nested
`$KIRO_HOME/sessions/<checkout-bucket>/<v3_id>/session.json` plus
`messages.jsonl`; accepted metadata is limited to `schemaVersion = 1.0.0`,
`dataModelVersion = 1`, an exact directory/id match, and a `workspacePaths`
entry resolving to the current checkout. The v3 visible-event allowlist is
user text, assistant `Say` output, tool calls, and tool results. Session
bookkeeping, hook records, usage summaries, turn boundaries, private assistant
operations, malformed records, and unknown schema versions are not imported.

The engines can never cross-resume: exact store metadata is checked before a
linked `--resume-id` is injected, and the incompatible engine flavor is also
stored in the opaque incremental cursor. Explicit `--v3`, v3-only `--mode`,
or `--agent-engine v3` selects v3. Both `--v2` and `--agent-engine v2` select
v2, even when the workstream last used v3. An unknown engine value remains
passthrough. Once a v3 session is linked (or when Kiro's `chat.agentEngine = "v3"` setting
creates a v3 session or migrates a linked v2 `<uuid>` into a checkout-verified
`cli_<uuid>_<suffix>` copy), a later plain `ai-memory run kiro` recovers that
v3 engine and migrated session ID transparently. Kiro CLI 2.16.2 wrote v3 sessions below the default
`~/.kiro/sessions` even when `KIRO_HOME` redirected other state, so ai-memory
checks the configured v3 root first and that default root as a compatibility
fallback. If a linked session exists only in the fallback, ai-memory removes
`KIRO_HOME` for that one resume so Kiro can find the session; Kiro consequently
uses its default-home v3 settings/hooks for that process, and first-launch
auto-wire wires that default home rather than `KIRO_HOME`. Fresh launches and
versions that store the session below the configured root keep `KIRO_HOME`
unchanged. Every candidate still needs exact id, schema, and checkout metadata.
The `--yolo` translation is `--trust-all-tools` after `chat` on both engines;
v3 keeps applying `permissions.yaml` denies under it, and an explicit narrower
`--trust-tools` choice is never widened. Other subcommands (`mcp`, `login`)
and help or version requests get no trust flag. See Kiro's current
[session management](https://kiro.dev/docs/cli/chat/session-management/),
[CLI commands](https://kiro.dev/docs/reference/cli-commands/) and
[v3 compatibility](https://kiro.dev/docs/cli/v3/) references.

Grok needs no ai-memory hook installation for managed delivery either. Grok
ignores `SessionStart` stdout and its `UserPromptSubmit` hook is passive, so
the launcher fetches the bounded context packet from the server and passes it
through Grok's native `--rules` flag, which appends the text to that session's
system prompt. Delivery is acknowledged only after the child spawns. Because
`--rules` is single-use in Grok's argument parser, a natively supplied
`--rules`/`--append-system-prompt` wins and the packet stays undelivered until
a later managed run can accept it. Grok can rewrite `chat_history.jsonl` in
place on rewind, so the import cursor stores a prefix hash and replays from
the beginning when it no longer matches, with content-hash event ids
deduplicating records already in the workstream. Sibling session files
(`events.jsonl`, `updates.jsonl`, `rewind_points.jsonl`) carry harness
internals and are never read as transcripts; discovery reads
`summary.json`'s `info.cwd` and never parses the URL-encoded bucket name. The
managed launcher accepts `grok` and `grok-build`. The native contract was
verified against Grok Build CLI v0.2.111.

Antigravity keeps one SQLite database per conversation at
`~/.gemini/antigravity-cli/conversations/<conversation-id>.db`, so the id is the
file name and no scan is needed to locate one. The workspace a conversation was
opened on comes from `trajectory_metadata_blob`, a protobuf message whose first
field holds a nested message whose first field is the workspace `file://` URI.
Subagent conversations live in the same directory and record their parent
conversation id in top-level field 5 and a positive nesting depth in top-level
varint field 17, so ai-memory excludes them from discovery, adoption, and
resume lookups. Ordering and post-run discovery also inspect a regular
`<conversation-id>.db-wal` sidecar so turns not yet checkpointed into the main
database file still sort newest first. A database without readable workspace
metadata (from an older or newer `agy`) is skipped without failing the listing.
Note the recorded workspace is the directory `agy` was launched from, so a
conversation started one level up is not offered inside a subdirectory.

`agy` accepts no caller-chosen id for a new conversation, so a fresh launch
injects no selector and the id is linked by the hooks or discovered after exit.
A normal returning launch (`ai-memory run agy`) already resumes the
workstream's linked conversation by passing `--conversation <id>`, so you do
not need `--continue`. `--conversation` and its `--resume` / `-r` aliases
remain explicit user choices. When you pass `--continue` or `-c` without
`--conversation` / `--resume` / `-r`, `--remote-agent`, or `--new-project`,
ai-memory resolves the newest top-level local conversation for the checkout
(matching across symlinked checkout paths that `agy --continue` compares as
distinct `file://` URIs) and rewrites the flag to `--conversation <id>` so the
session is pre-linked and finalized on exit; if no local conversation matches,
`--continue` passes through unchanged. Utility subcommands (`acp`, `agent`,
`agents`, `changelog`, `conversations`, `help`, `install`, `login`, `logout`,
`mcp`, `mic-serve`, `models`, `plugin`, `plugins`, `remote-control`, `update`,
`usage`) pass through without session flags. `--yolo` maps to
`--dangerously-skip-permissions`. Step payloads in the conversation SQLite
store are undocumented, unversioned protobuf blobs and are not decoded; user
prompts come from `history.jsonl` with a bounded fallback to
`brain/<id>/.system_generated/logs/transcript{,_full}.jsonl`, which also
supplies the visible replies and execution records. The managed launcher accepts
`antigravity`, `antigravity-cli`, and `agy`. The native contract was verified
against Antigravity CLI v1.5.28. Antigravity is not part of the no-argument
auto-detection set; name it explicitly.

GitHub Copilot CLI keeps each session in
`$COPILOT_HOME/session-state/<session-id>/` (`COPILOT_HOME` defaults to
`~/.copilot`). Copilot officially accepts a caller-chosen UUID through
`--session-id`, so a fresh launch generates one; a linked resume passes
`--resume=<id>`, in the `=` form because `--resume` takes an optional value and
would otherwise consume the next argument. A user-supplied `--resume`, `-r`,
`--continue`, `--session-id`, or `--connect` is an explicit choice and is never
overridden; a resume by session name or id prefix is resolved by Copilot and
linked after the fact. Discovery reads the first `events.jsonl` record,
`session.start`, and requires its `sessionId` to match the UUID directory name
and its `context.cwd` to match the checkout. Export imports the typed
`user.message` text (not the `transformedContent` copy carrying injected
datetime and context), visible `assistant.message` text and `toolRequests`,
the model-visible output of each `tool.execution_complete` (or the error
message of a failed call), and successful `session.compaction_complete`
summaries. System prompts, hidden reasoning (`reasoningText`,
`reasoningOpaque`, `reasoningBlocks`), model message snapshots, hook output
(where ai-memory's own startup packet is recorded), permission prompts, and
session telemetry are excluded. The journal stayed append-only across resume
and compaction in testing, but that is not documented, so the cursor stores a
prefix hash and replays with content-hash event ids if the file is ever
rewritten. Context is delivered by Copilot's existing SessionStart hook through
its top-level `additionalContext`. `--yolo` maps to Copilot's native `--yolo`;
an existing `--yolo` or `--allow-all` is not duplicated. The managed launcher
accepts `copilot` and `copilot-cli`: `run` launches only command-line
harnesses, so the bare name means the CLI here, while `install-mcp --client
copilot` keeps meaning VS Code Copilot. The native contract was verified
against GitHub Copilot CLI 1.0.92. Copilot is not part of the no-argument
auto-detection set; name it explicitly.

Gemini CLI accepts a caller-chosen UUID on `--session-id` for a fresh session
and resumes an existing session with `--resume <id>`. Explicit user selectors
(`--resume`, `-r`, `--session-id`, `--session-file`) always win, utility
subcommands (`mcp`, `extensions`, `skills`, `hooks`, `gemma`) and one-shot
listing/deletion/help/version flags (`--list-sessions`, `--delete-session`,
`--list-extensions`, `-l`, `-h`/`--help`, `-v`/`--version`) pass through
without session flags, and `-p`/`--prompt` blocks first-use adoption. Sessions
are read read-only from `$GEMINI_CLI_HOME/.gemini/tmp/<project>/chats/session-*.jsonl`
(default `$HOME/.gemini/tmp/...`): discovery refuses symlinks and non-regular
files and requires the metadata header's `projectHash` (SHA-256 of the checkout
path) to match the exact current checkout. Export imports visible user and
assistant text plus completed tool calls and results; hidden `thoughts`, system
prompts, binary payloads, and provider metadata (`tokens`, `model`) are
excluded, and `$rewindTo`/`$patch` records are noted as bounded losses. Context
is delivered by Gemini CLI's existing `SessionStart` hook. `--yolo` maps to
Gemini CLI's `--yolo` without duplicating `-y`, `--yolo`, or `--approval-mode`.
The managed launcher accepts `gemini` and `gemini-cli`. Verified against Gemini
CLI 0.64.0 / 0.66.0. Gemini CLI is not part of the no-argument auto-detection
set; name it explicitly.

Qwen Code also takes a caller-chosen UUID on `--session-id` for a fresh session
(an id that already exists is an error) and appends to an existing session with
`--resume <id>`. Explicit selectors (`--resume`, `-r`, `--continue`, `-c`,
`--session-id`, `--fork-session`) always win; with `--fork-session` the run
writes a new session, so no id is expected before launch. Every root command
(`agents`, `attach`, `autofix-pr`, `auth`, `batch`, `board`, `channel`,
`daemon`, `extensions`, `hooks`, `mcp`, `memory`, `review`, `sandbox`, `serve`,
`sessions`, `update`) passes through, as do help/version, `-l`/
`--list-extensions`, `--acp` (the ACP client owns its sessions), chat recording
turned off (`--chat-recording false`), and `--worktree`, whose session belongs
to another checkout. Unlike Gemini CLI, a positional query is one-shot in Qwen
Code unless `-i`/`--prompt-interactive` is given, so a positional query,
`-p`/`--prompt`, and `--input-format stream-json` all block first-use adoption.
Sessions are read read-only from `<base>/projects/<sanitized-cwd>/chats/<uuid>.jsonl`.
`<base>` follows Qwen Code's own order: `$QWEN_RUNTIME_DIR`, then
`advanced.runtimeOutputDir` from its merged settings (system defaults, user
`settings.json`, the checkout's `.qwen/settings.json`, then system settings;
comments allowed, `$VAR` expanded, `~` and relative paths resolved against the
checkout), then `$QWEN_HOME`, then `~/.qwen`. With Qwen Code's folder trust
turned on, the checkout's own settings file is not read, because whether
Qwen Code trusts that folder depends on rules ai-memory does not model; set
`QWEN_RUNTIME_DIR` to name the store in that case. The folder name is the
checkout path with every character outside `[A-Za-z0-9]` turned into `-`. Discovery refuses symlinks and non-regular files, ignores the
`.title.json` and `.prompt-time.json` sidecars, and requires the file name, the
records' `sessionId`, and their absolute `cwd` to name the exact current
checkout. Export imports real user prompts, visible assistant text, function
calls, and their `tool_result` responses. A prompt, including one sent in the
middle of a turn, is imported as the operator typed it, not as the request
Qwen Code built from it with `@` file contents and hook context. The typed text
comes from the `system/at_command` record that precedes an `@` prompt (matched
by `parentUuid`), else from `systemPayload.displayText`, else from the message
parts without the wrapped hook context; a mid-turn message with attachments and
no typed text is a bounded loss, as Qwen Code itself shows only a placeholder
for it. Hidden reasoning (`thought` parts),
system and telemetry records, synthesized prompts (goal runtime, mods), and
binary parts are excluded; rewind and chat-compression records are noted as
bounded losses. Because the record format is not a documented contract, a
record type or assistant part the adapter does not recognize is also recorded
as a loss, so a format change in a later Qwen Code shows up in the ledger
instead of as silently missing history. Qwen Code only appends to the file (a rewind is an appended
record), so each record keeps its native `uuid` as its id. After a rewind, the
turns of the abandoned branch stay in the file and are still imported in file
order, as with Gemini CLI. Context is delivered
by Qwen Code's existing `SessionStart` hook, and its real `SessionEnd` closes
the session. The first managed launch wires hooks and MCP into
`$QWEN_HOME/settings.json` (default `~/.qwen/settings.json`). ai-jail 3.7.1 has
no Qwen Code preset, so `--jail` keeps the flag-only launch. The managed
launcher accepts `qwen`, `qwen-code`, and `qwencode`. The transcript format is
not a documented Qwen Code contract: the adapter follows what Qwen Code 0.29.6
writes and its `ChatRecordingService` source. Qwen Code is not part of the
no-argument auto-detection set; name it explicitly.

JetBrains Junie CLI creates its own session id (`session-YYMMDD-HHMMSS-xxxx`),
so a fresh managed launch adds no selector and a returning one adds
`--session-id <id> --resume`. Explicit selectors (`--session-id`, `--resume`,
`--fork-session`, or a `junie://sessions/<id>` link as the positional argument)
always win; with `--fork-session` Junie copies the session into a new one, so
no id is expected before launch. The `update`, `list-models`, `cache`,
`teleport-session`, and `continue-session` subcommands pass through, and
`--task`, `--output-format`, `--input-format`, `--acp`, `--review`, and
`--demo` block first-use adoption (`--prompt` keeps the interactive UI and is
adoptable). Options are documented in Junie's
[CLI reference](https://junie.jetbrains.com/docs/parameters.html). Discovery
reads `$JUNIE_HOME/sessions/<id>/events.jsonl` read-only and requires the
sibling `summary.json` to carry the same `sessionId` as the directory name and
an absolute `projectDir` naming the exact current checkout. Export imports user
prompts, final results, and completed tool, terminal, MCP, and view-files
blocks; viewed files and terminal commands are recorded in the hook's
`file_path` and `command` shapes so `[capture] ignore_paths` judges them as the
live hook would, and a tool block whose input is prose is marked as having no
readable arguments, so it fails closed under a policy. Hidden reasoning and the
environment-variable snapshot are excluded. JetBrains does not document this
record format; the adapter follows what Junie CLI 26.12.1 writes and skips
record kinds it does not recognize. Context is delivered by the
`UserPromptSubmit` hook, because Junie runs `SessionStart` in the background and
ignores its output, and Junie's `SessionEnd` closes the session. The first
managed launch wires hooks into `$JUNIE_HOME/config.json` and MCP into
`$JUNIE_HOME/mcp/mcp.json`. ai-jail 3.9.0 has no Junie preset, so `--jail`
keeps the flag-only launch. The managed launcher accepts `junie` and
`junie-cli`. Junie is not part of the no-argument auto-detection set; name it
explicitly.

Crush needs no ai-memory hook installation for managed mode. The launcher reads
its one-time context from the server, copies the global Crush JSON the launch
would read (`$CRUSH_GLOBAL_CONFIG/crush.json`, else
`$XDG_CONFIG_HOME/crush/crush.json`, else `~/.config/crush/crush.json`, with
`--env` entries first and a blank value counting as unset) into a private
temporary directory, appends an ephemeral context path, and points the child at
that directory with `CRUSH_GLOBAL_CONFIG`. When that JSON lists no
`global_context_paths`, the launcher first adds the `CRUSH.md` and `AGENTS.md`
Crush would have loaded by default, so the packet does not replace them. A
global `crushrc` next to that JSON is carried over by a generated `crushrc` in
the temporary directory that sources it from its own directory, where Crush
runs it. Delivery is acknowledged
only after the child starts, so a spawn failure cannot lose the packet. The
original config is not modified. ai-memory opens the project database read-only;
the launched Crush process continues its normal native session writes.

The Linux/macOS Docker shell wrapper cannot inspect host projects or execute a
host agent from inside its helper container. For `run`, `show`, `continue`,
`resume`, and `workstreams`, it downloads the matching native release into
`${XDG_DATA_HOME:-~/.local/share}/ai-memory/native-runner`, verifies the
published SHA-256 checksum, and executes that host client. The release's
`hooks/` bundle is kept beside it so auto-wire can stage hook scripts on a host
where `install-hooks` never ran. The client lives with the host's ai-memory data
rather than under `~/.cache` because auto-wired hook configuration runs it
directly: a cache flush must not break capture. A client downloaded by an older
wrapper stays in `~/.cache/ai-memory/native-runner`, and hooks auto-wired from it
keep that path until a newer client version auto-wires again. To move them now,
re-run `ai-memory install-hooks --agent <agent> --apply`, then delete the old
directory. Set `AI_MEMORY_NATIVE_BIN=/path/to/ai-memory` to use a
specific native build. Native package, release, and source installs need no
shim. On native Windows, use the published `ai-memory.exe` or a source build.

The wrapper intercepts all five commands before Docker and preserves the host
`PATH`, `AI_MEMORY_SERVER_URL`, and authentication environment. The native client's
startup log shows `server_url` as well as its local config paths; `data_dir` and
`bind` describe local defaults and do not override a configured remote server.
If logs show
`data_dir=/data` followed by `starting managed ... No such file or directory`,
the installed wrapper is stale and sent the command into the helper container.
Run `ai-memory upgrade` on the client machine. A remote/homelab server must be
upgraded separately.

On a normal exit, ai-memory imports the transcript and closes the lease before
returning. Handled setup, launch, or import failures cancel the lease
immediately. A new launch retries an active-workstream conflict briefly so a
previous launcher can finish; if another harness is genuinely still running,
the conflict remains and concurrent writers are still rejected.

### Lease recovery

A launcher that dies abruptly without releasing its lease (`SIGKILL` or a host
crash) leaves the workstream held until that lease lapses. Normal terminal
interrupts and termination signals (`SIGINT`, `SIGTERM`, `SIGHUP`) release the
lease immediately in both `--no-jail` and `--jail` modes: under `--jail`, the
outer host process supervises `ai-jail` with a per-launch lease identifier and
expires any still-active lease for that launch if the sandbox tears down the
inner process before `/finish` can run. An interactive relaunch (stdin and stderr are
terminals) no longer fails on that: the conflict reports the lease's expiry, so
ai-memory says who holds it and waits for it to lapse (at most one lease,
~90 seconds; `Ctrl+C` aborts), then starts normally. If the holder renews the
lease while you wait, it is a launcher that is still running, and you get an
error instead. Stop it, or pass `--new <name>` for a separate workstream. The
server's busy check stays the only arbiter: the waiting launcher never forces
another run off. Non-interactive launches (scripts, hooks, CI) keep the short
retry window and fail fast rather than hanging. Terminal
interrupts continue to reach the child while the parent stays alive to finish
or cancel the run.

When you know the prior launcher is gone and do not want to wait for the lease,
force-expire it explicitly:

```bash
ai-memory run --force-unlock codex
# The exact wrapper flag is also accepted after the harness name.
ai-memory run codex --force-unlock
```

The replacement is atomic and limited to the same durable authenticated
operator; in single-user or otherwise unattributed operation, both runs must be
unattributed. A different operator's active run is still refused. The command
expires the managed lease only; it does not signal or kill a native process.
If the previous launcher is actually alive, its later heartbeats and finish are
rejected, and its final transcript tail may not be imported. Use
`--force-unlock` only after verifying that launcher has stopped. Older servers
do not honor the request and return a refusal, so upgrade the server as well as
the client before relying on this recovery path.

Before the child starts, `Ctrl+C` at the native-session chooser cancels the
acquired run and exits without requiring Enter or adopting the selected session.
The launcher waits for the server's cancellation response. A request error is
reported and leaves the lease to expire within its normal 90-second window;
a server that accepts the request but never responds can still keep the launcher
waiting. Heartbeats have stopped, so the lease itself still expires.

While the harness or native-session selector is open, a temporary server outage
produces one short notice instead of printing every failed heartbeat. The
launcher keeps probing every 30 seconds with a 10-second request timeout so the
90-second lease stays safe across ordinary server restarts. Repeated failures
are quiet; when the server responds again, one recovery notice confirms that
heartbeats resumed. The native harness remains usable throughout the outage.
If the outage exceeds one lease window, the original launcher may renew its run
only while no newer launcher has claimed the workstream. A replacement prepare,
cancel, finish, or destructive operation remains terminal for the old run.

The outage wording is reserved for a server the launcher could not reach. When
the server answers a heartbeat and rejects it, the notice carries the server's
own reason instead. A lapsed timestamp alone is not that case: `heartbeat`
renews any run whose state is still `active`, so the original launcher recovers
its own lease after an outage or a host suspend. The rejection arrives once the
run stops being active, because it was finished, cancelled, or expired by a
later prepare. That last one is the common path on a workstation, since the
first statement of every prepare expires each active run whose lease has
already passed. A launcher that was suspended past its lease keeps renewing
until any other `run` prepares a workstream, and then reads `managed run lease
is not active` from a server that is reachable and idle. Reporting that as an
outage would send the operator looking for a server that never went away.

If the client is terminated without cleanup, such as with `kill -9`, its lease
expires within 90 seconds. A later managed run starts from the last committed
adapter cursor, so already linked native sessions can import the missing tail
without duplicating earlier events. A server or authentication failure before
process launch is fatal; ai-memory does not silently start an unmanaged agent.

## Privacy and storage boundaries

Finish imports, including retries of finished runs, use the identity resolved by
HTTP authentication. A caller must own the run (or reach a shared NULL-owned
run). Database users must hold current Write access to its actual
workspace/project. Another writer in the same project cannot finish a run
attributed to a different
operator. Root without an actor reaches only shared runs; root authentication
does not bypass ownership. Authenticated operators behind the configured trusted
proxy retain their existing project access policy without requiring a database
user. Actor headers without proxy authentication and transcript metadata cannot
supply this authority. Disabling a user's human login does not revoke an active
API key; the HTTP authentication checks the key, and finish checks that the
database user still exists and has current project access.

With authentication disabled but database users still present, anonymous finish
requests to restricted projects are refused. Prepare retains its existing
compatibility path and can still succeed. Completing the run requires
authentication and a caller satisfying the ownership and Write checks above.

The server checks access before reading run status or writing a raw segment,
then checks again in the SQLite writer transaction before any import, cursor,
link, or run update. The transaction reads current users, project mode, creator,
and paired grants; SQL failures and malformed or missing scope fail closed.
This stricter resolution applies only to finish imports. An active run can still
finish after its lease timestamp has elapsed, and an authorized finished retry
imports zero events. Cancelled or replaced runs remain expired and refused.

Raw segments are written before the SQL transaction. A Write revocation after
the preflight can leave a sanitized raw segment without an indexed event. The
writer refusal leaves SQL unchanged; raw-file persistence and SQL are not an
atomic operation.


ai-memory's managed adapters do not write to Claude, Codex, OpenCode, Pi, Crush,
Kimi Code, Command Code, Kiro, OMP, Grok, Antigravity, Copilot, Gemini, or Qwen private stores. The
launched harness retains normal ownership of its own session writes. Adapters read only
documented or observed local session formats. Provider credentials, encrypted
content, system/developer prompt records, and hidden reasoning are not copied. The
server sanitizer runs before both the SQLite FTS ledger and immutable files under
`<data_dir>/raw/workstreams/<workstream-id>/segments/` are written.

`ai-memory purge-session` clears the text of the events and deletes the segments
that belong to the purged session. A later sync of that session still finishes
the run but stores none of its transcript. The purge is refused while the run's
lease is live; see [`lifecycle-ops.md`](lifecycle-ops.md#what-deleted-means-purge-session-purge-project-delete-workspace).

The ledger carries operational continuity and does not replace the markdown
wiki. Durable decisions, rules, procedures, and project facts still
belong in wiki pages through consolidation or explicit durable writes.

## Project and directory renames

`ai-memory rename-project --from OLD --to NEW` changes only the server-side
project name. Wiki paths are UUID-keyed, so it moves no server directory, source
checkout, or native harness session. If the source checkout path itself is
renamed, absolute-path session locators used by Claude Code, Codex, OpenCode,
Pi, Kimi Code (`state.json`'s `cwd` or legacy `workDir`), Command Code (v3
header `cwd`), Kiro v2
(`<uuid>.json`'s `cwd`), Kiro v3 (`session.json`'s `workspacePaths`), OMP,
Antigravity, Copilot (`session.start`'s `context.cwd`), Gemini (`projectHash`
derived from the checkout path), and Qwen (each record's `cwd`) may still reference
the old path; Crush's project-local `.crush`
database moves with the checkout.

There is no portable, supported API that rewrites every harness's private
project locator. ai-memory therefore does not mutate those stores or silently
equate a renamed checkout with another clone of the same remote. Explicit
native selectors still win and can recover a session when that harness supports
cross-directory resume; OpenCode also provides its own export/import flow. For
a renamed checkout, use an explicit harness and its documented session selector
to seed the new managed workstream. Keep the old checkout path available until
recovery is verified. Automatic discovery intentionally requires the recorded
checkout to match exactly.

### A repository that gained its remote after capture began

A project's name comes from the git remote, or from the folder name when the
checkout has no remote. Sessions captured before the remote was added stay in
the folder-named project, while `ai-memory run` resolves the remote-derived
one, so resuming one of those sessions cannot link it to the run. The server
refuses the link with the `native_session_in_other_project` conflict, which
names both projects (only for the operator and harness that recorded the
session).

When the folder-named project is the remote-derived project's old name and
the remote-derived project has no sessions or pages yet, the repair loses
nothing. The server moves the repository identity from the empty project onto
the folder-named one, gives it the remote-derived name, and keeps the empty
project as `<name>-split-<date>`. The project id stays, so sessions,
observations and pages follow, and identity-based capture and later launches
reach them. This client's checkout links and saved project binding are
re-pointed too.

On a terminal, `ai-memory run` explains this and offers the repair (default
yes), then starts the session again. Closing the prompt's input without an
answer cancels it; pressing Enter accepts the default. Off a terminal it stops
before the agent starts and prints the command:

```
ai-memory repair-split --workspace <ws> --project-id <folder project id> \
  --from-project-id <remote project id>
```

The same command repairs a pair that was renamed by hand, where renaming
alone left the identity on the archived project. It refuses when the
remote-derived project holds its own sessions or pages, or a managed run is
still active in it, because joining them would hide data. Compare the two
projects first ([lifecycle operations](lifecycle-ops.md)).

## Manual acceptance

The opt-in acceptance runner exercises launcher edge cases and then orchestrates
the locally installed Claude, Codex, OpenCode, Pi, Crush, OMP, Kimi, Command
Code, Grok, Antigravity, and Copilot CLIs through one real workstream:

```bash
scripts/managed-workstream-acceptance.sh
```

It is deliberately separate from CI because it uses local harness credentials
and model calls. Hook configs, native session stores, the ai-memory server, and
the Git fixture are isolated under a temporary directory. Claude, Codex, and
OpenCode receive only copied authentication material; OMP receives a temporary
agent directory with read-consistent credential/model database backups and
copied settings. Crush uses its existing global provider configuration and an
isolated project database. Kimi Code runs with an isolated `$KIMI_CODE_HOME`
seeded with the operator's provider configuration. Command Code runs with an
isolated `HOME` seeded only with `auth.json` and `config.json`. Antigravity runs
with an isolated `HOME` seeded only with the operator's OAuth and settings files.
Copilot runs with an isolated `$COPILOT_HOME` seeded only with `config.json`. The
deterministic phase also covers first-run adoption, bare-mode selection and
empty-directory failure, wrapper `--yolo`, lease exclusion, Crush context
cleanup, fake-mode Kimi and Command Code store/resume/import round trips, an
Antigravity hook/link/resume round trip, a fake-mode Copilot
store/hook/resume/import round trip, a fake-mode Kiro v2
store/resume/import round trip,
the equivalent Kiro v3 nested-store round trip with transparent engine recovery,
private-trajectory exclusion, and the
established-workstream guard against obsolete sessions. The fake Kimi round
trip also deletes the linked native session and verifies automatic
fresh-session recovery and repointing.
Native session creation, read-only extraction, cross-harness injection, and
returning resume paths are all exercised. Docker wrapper host execution and
remote URL preservation are covered separately by the `ai-memory-cli`
packaging tests.

Kiro is intentionally skipped in the scripted real-model loop. Its
`--no-interactive` mode writes a different v1 SQLite store, while both managed
adapters read the interactive v2/v3 journals. Logged-in Kiro acceptance
therefore remains interactive. For v2, run `ai-memory run --new kiro-v2-accept
kiro`, enter a unique prompt, quit normally, then run `ai-memory run
--workstream kiro-v2-accept kiro-cli` and verify the same UUID resumes. For v3,
repeat with a fresh workstream and `kiro --v3`; the second plain `kiro` launch
must transparently add `--v3 --resume-id <sess_uuid>`. Search both workstream
ledgers for the unique visible assistant replies. Record the Kiro version and
sanitize metadata/event files before changing either fixture schema.

The real-harness phase treats the model as the system under transport, not as
the test oracle. For each leg it records the prior ledger sequence, then
requires a newly imported assistant event from harnesses with readable native
transcripts. For Antigravity it instead requires the exact native conversation
link and a new correlated startup-hook observation, because its private
trajectory protobuf is deliberately not decoded. When a context delta is
expected, it first verifies that the prior ledger endpoint is newer
than that harness's delivery cursor, then requires the latest managed run to
report that exact endpoint as `sync_through` with `context_delivered = 1`. It
does not require the model to quote a prior sentinel: Claude Code may
externalize a large hook result to a file, and whether a model chooses to read
that file is not a deterministic continuity signal. The deterministic fake
Grok, Antigravity, and Copilot cross-harness fixtures exercise the same assertion helper
without credentials or model calls.

Set
`AI_MEMORY_ACCEPTANCE_HARNESSES="command-code codex"` to select a
Command-Code-to-Codex-to-Command-Code round trip, or
`AI_MEMORY_ACCEPTANCE_HARNESSES="antigravity codex"` to select an
Antigravity-to-Codex-to-Antigravity round trip (`agy` and `antigravity-cli` are
accepted aliases), `AI_MEMORY_ACCEPTANCE_DETERMINISTIC_ONLY=1` to skip model
calls, or
`AI_MEMORY_ACCEPTANCE_KEEP=1` to retain all temporary logs and data.

## Running inside Herdr

[Herdr](https://herdr.dev/) is a terminal workspace manager that tracks which
agent runs in each pane. It identifies the agent from the pane's foreground
process, falling back to matching the agent's own screen output against
per-agent manifests.

`ai-memory run` sits awkwardly between the two. The foreground process is the
wrapper and the agent is its child (one process group whose leader is
`ai-memory`), so process detection does not find the agent. The pane resolves
only once the harness paints a title Herdr recognizes, which can be well after
launch and may never happen for a harness whose output matches no manifest.
Until then Herdr's agents pane shows nothing for that pane.

ai-memory deliberately does not try to fix this from the inside. Herdr's hint
for wrapper commands, `HERDR_AGENT`, is scoped to the pane's foreground
process, and a process cannot amend its own environment after exec, so the
wrapper has no way to describe itself to Herdr once it is already running.
Setting the variable on the agent it spawns would put it somewhere Herdr does
not look for it.

Two things work today.

Name the agent on the command, where Herdr does look:

```bash
HERDR_AGENT=codex ai-memory run codex
```

Or install Herdr's own agent integration, which is the better option:

```bash
herdr integration install codex
herdr integration install claude
```

An installed integration reports agent identity and lifecycle state over
Herdr's socket and is authoritative regardless of process detection, so the
wrapper no longer matters. It also upgrades what Herdr can show: real
`idle` / `working` / `blocked` signals instead of inferring from the screen,
which cannot reliably see `blocked` at all.

These are separate mechanisms writing to separate files: Herdr's integration
installs its own hook script (`~/.claude/hooks/herdr-agent-state.sh` for Claude
Code, `~/.codex/herdr-agent-state.sh` for Codex), while ai-memory's lifecycle
hooks live in the agent's own config. ai-memory's installer preserves foreign
entries rather than replacing them, so re-running `ai-memory install-hooks`
will not remove Herdr's. Back up the agent's config and diff it after
installing either one if you want to be sure the other survived.
