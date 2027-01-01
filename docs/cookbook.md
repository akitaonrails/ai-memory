# ai-memory cookbook

A task-oriented cheat sheet: "I want to do X" → how. For the full reference see
[`ARCHITECTURE.md`](ARCHITECTURE.md); for install see [`install.md`](install.md)
(including the [macOS menu bar app](install.md#macos-menu-bar-app));
for the tool-routing table see [`usage.md`](usage.md).

## What ai-memory is, in one paragraph

ai-memory gives your AI coding agents long-term, cross-session memory. It runs
as one server; your agent talks to it over MCP (tools like `memory_query`,
`memory_write_page`) and over lifecycle hooks that automatically capture what you
do. Memory is a **markdown wiki in git** (the source of truth, hand-editable) plus
a derived SQLite index for search. Everything is **scoped per project**
`(workspace, project)`, resolved from markers/home routes or, by default, the
normalized repository path (`upstream`, then `origin`; folder basename only
without a valid remote). It works with no LLM at all (capture + full-text search + rule-based summaries); adding a provider
enables consolidation and auto-improvement.

## Recipe: use ai-memory as your tool's memory

Call the existing MCP tools to save pages, query knowledge and pass a handoff
between executions. Native hooks are optional. The [programmatic memory guide](programmatic-memory.md)
includes complete HTTP requests, scope rules and machine authentication.
If your tool also hosts a harness, follow the [external lifecycle contract](external-lifecycle.md).

## Everyday tasks (through your agent, over MCP)

You mostly just talk to your agent; it calls the right tool. Common ones:

| You want | Say to your agent | Tool it uses |
|---|---|---|
| Recall prior work | "Have we discussed X?" / "what did we decide about Y?" | `memory_query` |
| Catch up after time away | "Where did we leave off?" / "catch me up" | handoff block / `memory_explore` |
| Remember a durable fact | "Remember that we always use pnpm here" | `memory_write_page` |
| Remember until a date | "Remember this until the migration ships" | `memory_write_page` + `expires_at` |
| A standing rule for *every* project | "Always: never force-push" | `memory_write_page` with `scope: "global"` |
| Read a specific saved page in full | "Read the `_rules/deploy` page" | `memory_read_page` |
| Save context for the next session | "Wrap up — save context for next time" | `memory_handoff_begin` |
| See project stats | "How much memory do we have?" | `memory_status` / `memory_briefing` |

You rarely write pages by hand: lifecycle hooks capture prompts and tool calls
automatically, and (with an LLM) consolidation compiles them into pages.

## Recipe: keep a rule a project must follow

> "Remember: before touching the payment code, read the PCI notes."

Your agent calls `memory_write_page` and it lands as a durable wiki page (routed
under `_rules/` when it's a rule). Next session, `memory_query` surfaces it, and
if the project's `.ai-memory.toml` opts into the on-start brief, rules are
prepended to the agent's context automatically: an excerpt of every rule first,
whole bodies while the budget lasts, and `memory_read_page` for the rest. Pin
the rule to have it shown in full before the others. To make it apply to **all** your
projects, ask for it as a standing preference. It goes to your cross-project
profile (see the next recipe), or to the shared `_global` scope with
`scope: "global"`. On a multi-user
server, writing a global rule needs root or a `write` grant on `_global`. From
another project's page, link to that standing page with `[[_global:path]]`, which
always names the reserved `_global` project in the default workspace. Sibling
projects use `[[project:path]]`; another workspace uses
`[[workspace/project:path]]`. Bare `[[name]]` stays inside the current project.

## Recipe: stop the agent repeating something you rejected

> "No, don't mock the database in this integration test. Last month a mock hid
> a broken migration; use the shared test Postgres."

With an LLM provider configured you don't have to ask for this to be
remembered. After the session completes, the auto-improvement reviewer picks
up a correction that comes with a reason, whatever language you wrote it in.
It proposes a `_rules/` page, or a patch to the one already on that topic,
saying what to avoid, why, and what to do instead, and it quotes your words as
evidence. The proposal goes through your `[auto_improve]` approval policy. A
plain "no" or a one-off rename does not become a rule. Details and limits are
in [`auto-improvement-loop.md`](auto-improvement-loop.md#user-corrections).
If the agent still repeats the mistake with the rule in place, turn the rule
into a hook or a test.

## Recipe: notice when a page's code has changed

> "Remember this deploy gotcha; it is about `bin/deploy.sh`."

Your agent can pass `source_files` to `memory_write_page`: the repository
files the page describes, each with the commit it was checked against
(`[{"path": "bin/deploy.sh", "commit": "3f2a9c1"}]`, up to 16). Before opening
a PR or after a refactor, run these commands from your local Git checkout.
The server must expose the [source-file API](programmatic-memory.md#read-source-file-links)
through `serve --enable-api` or `serve --enable-web`. The server can run
remotely because the CLI checks the Git history locally.

```bash
ai-memory check-diff --base origin/main...HEAD
ai-memory lint
```

`check-diff` lists pages linked to files changed on your branch since it
diverged from `origin/main`. Matches in `_rules/`, `decisions/`, and
`gotchas/` sort first. `lint` reports `code_stale` when a linked file is
missing or has changed since its recorded commit. For a file still on disk,
it checks the working copy even after `git rm --cached` or when the index
marks it `assume-unchanged` or `skip-worktree`. Git line-ending conversions
still apply. A file omitted by sparse checkout keeps its usual fallback to
`HEAD`.

For a manual check from the checkout, substitute the page's recorded commit
and source-file path.

```bash
git --literal-pathspecs diff --quiet 3f2a9c1 -- bin/deploy.sh
```

When a linked file changed, update the page (and its commit) or record
`memory_feedback` with `signal: "stale"` and a reason such as
`source-changed: bin/deploy.sh since 3f2a9c1`. Flagged pages drop in rank and
appear under `feedback_flagged` (or `code_stale`) in `memory_lint`; rewriting
the page with the new commit clears both.

## Recipe: stop re-explaining your habits in every new project

> "In all my projects: use pnpm, keep integration tests in tests/suite."

Your agent writes each one into the cross-project profile
(`memory_write_page` with `scope: "profile"`). From then on every project, in
every harness, gets a short "your usual choices" section at session start, and
the agent applies those choices whenever the repository's rules file and you
say nothing. A brand-new repository gets the whole baseline, plus a pointer to
`ai-memory profile apply` for writing it into that repository's rules file.

- You don't have to ask: habits you state in your prompts ("always…", "prefer
  X over Y", "from now on…") are learned on their own once you state them as a
  general rule or repeat them across `[profile] min_projects` (default `2`)
  projects and `[profile] min_sessions` (default `2`) distinct sessions or
  curated sources. `ai-memory profile review` shows what was learned, from
  which words, and what is still waiting on another session or project.
- See what it holds: `ai-memory profile list`; drop one: `ai-memory profile
  forget tools/pnpm.md` (it stays dropped until you say it again). Block a
  topic permanently across harvests with `[profile] do_not_record = [...]` in
  `config.toml` or per-scope `profile/_do_not_record.md`.
- Keep a client project out of it: `[profile] contribute = false` in that
  repository's `.ai-memory.toml`; keep the digest out of one: `consume = false`.
- Scope an entry to a stack with `applies_to: ["rust"]` on `memory_write_page`
  (`--applies-to rust` on `write-page`), or mark it `enforced_by` to keep it
  out of the digest.
- On by default for a single user (one profile across every workspace). On a
  shared server it is off until the operator sets `[profile] enabled = true`,
  and then each person gets a private profile.

Details: [`cross-project-profile.md`](cross-project-profile.md).

## Recipe: have a project read a specific document before implementing

Two ways, depending on where the document lives:

1. **It's already a wiki page** (you saved it, or imported it as described below): tell the
   agent "read the `norms/gdpr-retention` page before implementing" and it calls
   `memory_read_page` with that path and works from the full body.
2. **It's an external file** (a norm/spec on disk): save it as a page first
   ("remember this spec as `norms/gdpr-retention`", paste or point at it), then
   reference it as in (1). Large references are best split into a page per
   document so retrieval can pull just the relevant one.

## Recipe: import an existing knowledge base (e.g. OKF norms/laws/specs)

ai-memory's wiki **is** OKF (Obsidian-compatible markdown + frontmatter). To
bring an existing body of documents in as project memory:

- **A few documents**: save each as a durable page via your agent
  (`memory_write_page`) or the CLI (`ai-memory write-page`), one page per
  document, under a stable prefix like `norms/…`. Then any project can read a
  specific one before implementing (recipe above).
- **A whole OKF/Obsidian vault, local documents, or an export from another tool**:
  use the companion importer (see [`companion-crates.md`](companion-crates.md)).
  It ingests OMC wikis, external-conversation JSON, `agentmemory` vaults and
  exports, `claude-mem` SQLite databases, and individual local documents (`document`:
  PDF, DOCX, PPTX, XLSX, Markdown, VTT/SRT) into the store. `ai-memory
  export-okf` is the inverse (export your wiki as an OKF v0.3 bundle), useful to see
  the exact on-disk shape your documents should take.
- The wiki lives at `<data_dir>/wiki/<workspace>/<project>/…` and is plain
  markdown in git, so you can also drop files in and let the file watcher +
  reindex pick them up. Keep them under a clear prefix and commit.

Once the material is saved as pages in the right scope, any project can search
it (`memory_query`) and read a specific document in full (`memory_read_page`)
before implementing against it.

## Recipe: bootstrap many repositories at once

`ai-memory bootstrap` seeds a project from its git log, README and docs. Run it
from several shells (or a loop with `&`) to seed many repositories; the server
decides how many call the LLM at a time with `bootstrap_max_concurrent`
(default 1). Runs for the same project always wait for each other, and chunks
within one run stay sequential, so the largest repository sets the floor.

- **Local GPU (vLLM, llama.cpp server):** the server batches concurrent
  requests, so a single run leaves it mostly idle. Raise the limit until the
  engine starts queueing (vLLM's `num_requests_waiting` metric) or its KV
  cache fills; 4–8 per GPU is a reasonable start.
- **Hosted API (DeepSeek, OpenAI, …):** each call is latency-bound, so the
  speedup is close to linear until your account's rate or concurrency limit.
  Set the limit below that quota.
- **Hosted API with a fallback:** add a `[[llm_fallbacks]]` entry. When the
  primary answers `429`, its circuit opens for the provider's `Retry-After` and
  the remaining runs go to the next candidate instead of failing.

```toml
llm_provider = "openai-compat"
llm_model = "deepseek-chat"
llm_base_url = "https://api.deepseek.com/v1"   # key from the LLM_API_KEY env var
bootstrap_max_concurrent = 8

# Takes the overflow while the primary is rate-limited.
[[llm_fallbacks]]
provider = "openai-compat"
model = "<another-model>"
base_url = "<another OpenAI-compatible endpoint>/v1"
api_key_env = "FALLBACK_API_KEY"
```

## Coming from agentmemory

The data moves with the companion importer
([`ai-memory-importer`](../companions/ai-memory-importer), boundary in
[`companion-crates.md`](companion-crates.md)). Most of the work is re-wiring
each harness. Do it in this order:

1. **Export from agentmemory while it still runs.** Its export command writes
   one `ExportData` JSON file; its Obsidian export writes a vault directory.
   The JSON is the complete route (memory versions, TTLs, sessions,
   summaries, lessons, insights). The importer reads only that file and never
   contacts agentmemory.
2. **Stop agentmemory and unwire it.** Remove its MCP server entry, the
   plugins and skills it installed for each harness, and the memory guideline
   block its `connect` command writes into rules files (`AGENTS.md`,
   `GEMINI.md`, `.cursor/rules/`, `.kiro/steering/` and the like). Left in
   place, that block keeps agents calling tools that no longer exist, and one
   of them, `memory_consolidate`, is also an ai-memory tool with different
   arguments. `ai-memory doctor` lists every leftover it can see, with the file
   and lines and the fix, and changes nothing:

   ```text
   ⚠ agentmemory configuration is still present (2 place(s)). ...
     - MCP server entry in /home/me/.cursor/mcp.json (mcpServers.agentmemory)
         fix: remove the `mcpServers.agentmemory` entry from /home/me/.cursor/mcp.json; ...
     - guideline block in /home/me/work/api/AGENTS.md (lines 5-10)
         fix: delete the agentmemory guideline block (lines 5-10) from ...
   ```

   Rules kept outside files (Warp's, for example) need a look by hand.
3. **Wire ai-memory into each harness:** `ai-memory install-hooks --agent <name>
   --apply`, `ai-memory install-mcp --client <name> --apply` and `ai-memory
   install-skills --agent <name>`.
4. **Map projects, dry-run, then import.** agentmemory names a project by its
   directory basename, so the importer needs a mapping file to the ai-memory
   `workspace`/`project` (by basename, or by exact session `cwd` when two
   repositories share a name). The dry run lists every unmapped project and
   every record type it leaves out, with counts; `--apply` refuses to run
   while anything is unmapped:

   ```bash
   cargo run --manifest-path companions/ai-memory-importer/Cargo.toml -- \
     agentmemory-export --file agentmemory-export.json --mapping mapping.json
   cargo run --manifest-path companions/ai-memory-importer/Cargo.toml -- \
     agentmemory-export --file agentmemory-export.json --mapping mapping.json \
     --apply --manifest-out agentmemory-manifest.json
   ```

   Pages land under `imported/agentmemory/` in the mapped project. A memory's
   versions become one page with its supersession history, `forgetAfter`
   becomes `expires_at`, and observations are dropped unless you pass
   `--replay-observations`. Rerunning is safe: pages already imported are
   skipped. For a vault, use `agentmemory-vault --dir <vault> --workspace W
   --project P` instead.
5. **Check.** Ask your agent something an old memory answered, or call
   `memory_query` for a known title in each project, and run `ai-memory
   doctor` again until it reports no leftovers.

What has no ai-memory counterpart (graph nodes and edges, actions, signals,
routines, sentinels, sketches, checkpoints) is counted in the manifest's
`dropped` section and not imported. ai-memory derives its own entity graph from
the imported pages.

## Recipe: mirror a team wiki into the repository (team wiki sync)

To keep a team's shared memory reviewable next to the code it documents, use
the [`ai-memory-wikisync`](../companions/ai-memory-wikisync) companion
(boundary in [`companion-crates.md`](companion-crates.md)). It exports
explicitly allowlisted page families from the server's read-only `/api/v1`
surface into a directory in your repo. It is dry-run by default:

```bash
ai-memory-wikisync plan   --server http://127.0.0.1:49374 \
    --workspace demo --project app --dest ./wiki \
    --include _rules --include decisions     # lists create/update/unchanged; never writes
ai-memory-wikisync export ...same args... --apply   # writes; prints the git commands to run
```

Everything is opt-in and fail-safe: the family allowlist must be explicit
(`*` is refused), files edited locally since the last export are reported
with a diff summary and refused without `--force`, no frontmatter is forged,
and the tool never runs git itself. `sync` sends reviewed repository edits
back through MCP (each write conditional on the version it planned against;
needs ai-memory 3.0+), and deletes travel only with `--propagate-deletes`.

### Keep it in step after merges and in CI

`install-hook` writes a git `post-merge` hook that runs `sync` after every
merge or pull: a dry-run report by default, or a write with `--on-merge apply`. It
never stores a token (the hook reads `AI_MEMORY_AUTH_TOKEN` when it runs) and
never passes `--prefer`, so conflicts still wait for a person:

```bash
ai-memory-wikisync install-hook --workspace demo --project app \
    --dest docs/wiki --include _rules --include decisions
ai-memory-wikisync uninstall-hook --dest docs/wiki   # removes only its block
```

In CI, `sync --check` writes nothing and exits `0` in sync, `3` when the
repository and the server differ, and `4` on conflicts or refusals. A CI
checkout has no sync state, so it compares the repository with the server
directly. If contributors or runners use `core.autocrlf`, configure Git to
[preserve the wiki's line endings](../companions/ai-memory-wikisync/README.md#preserve-page-line-endings-in-git)
before committing the first export. A GitHub Actions job that flags drift on wiki pull requests:

```yaml
name: team-wiki
on:
  pull_request:
    paths: ["docs/wiki/**"]
jobs:
  wiki-drift:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - run: cargo install --locked --git https://github.com/akitaonrails/ai-memory ai-memory-wikisync
      - name: Compare docs/wiki with the team's ai-memory server
        env:
          AI_MEMORY_SERVER_URL: ${{ secrets.AI_MEMORY_SERVER_URL }}
          AI_MEMORY_AUTH_TOKEN: ${{ secrets.AI_MEMORY_AUTH_TOKEN }}
        run: |
          ai-memory-wikisync sync --check \
            --workspace demo --project app --dest docs/wiki \
            --include _rules --include decisions
```

The server must be reachable from the runner (`serve --enable-api` behind a
token). To tolerate drift and fail only on refusals, end the command with
`|| [ $? -eq 3 ]`.

## Recipe: control what gets kept, aged, or consolidated

By default there is nothing to think about: memory decays on a single gentle
curve, and an upgrade to 2.4 changes no scores and evicts nothing. When you *do*
want to tune aging, it is all opt-in and reversible. The original of anything
compacted or merged stays in git and the supersession chain, recoverable with
`ai-memory restore-page`.

- **Keep something forever:** pin it. A pinned page is exempt from the
  forget-sweep regardless of tier or age. Semantic and procedural pages never
  decay either; only working/episodic memory ages.
- **Make a note expire on a deadline:** ask your agent to remember it "until
  <date>" (an `expires_at`); the forget-sweep deletes it when the time passes,
  no matter how often it was read. A TTL outranks pinning.
- **Tune how long each tier lasts:** set per-tier half-lives in the project's
  `.ai-memory.toml` `[decay.half_life_days]` (e.g. keep episodic history longer,
  working-tier scratch shorter). Omit it for the default single curve.
- **Compact instead of evict, and de-duplicate:** `[decay] compact_cold_episodic`
  keeps a cold page's durable facts (paths, error codes, decisions) and drops the
  prose; `[decay] dedup_cold_clusters` collapses near-duplicate cold pages into
  one survivor. Both are zero-LLM, off by default, and supersede rather than
  delete.
- **Keep used memory longer:** nothing to configure. A page you open, search,
  or reach through a related-pages walk is reinforced automatically and resists
  decay.
- **Check for contradictions on a schedule:** set `[maintenance]
  lint_llm_interval_secs = 604800` to run the LLM contradiction pass weekly
  across every project, with the `lint` provider (`[llm.lint]` or the default
  one). `memory_briefing` then reports the warning count of each project's
  `_lint/report.md`, and a session start in a project with warnings gets one
  line pointing at the report. Duplicate-title findings are ordered by
  normalized title, with page paths ordered within each group. Zero-LLM
  `memory_lint` / `ai-memory lint` runs also flag `ungrounded` compiled pages
  whose cited `page_sources` observations were all pruned or purged and
  `code_stale` pages whose `source_files` drifted in git.
  If the server completes the pass and a reader such as `head` closes the
  pipe early, `ai-memory lint` exits with status 0. Other output errors
  still cause a nonzero exit.
- **Review similar knowledge:** run `memory_lint` (through your agent or the
  CLI); with embeddings configured it emits `similarity_candidate` findings
  for same-topic page pairs, advisory only. Similarity reads shared vocabulary
  as much as disagreement, so read each candidate as a pair to check, not as a
  contradiction or a supersession instruction. Explicit `contradicts` edges
  remain `contradiction` findings. If
  that noise is too high, raise `contradiction_band_min` (`config.toml` or
  `AI_MEMORY_CONTRADICTION_BAND_MIN`, default `0.4`). On such a store the
  band measures domain proximity more than conflict, so a higher floor trims
  same-domain-but-unrelated pairs.
- **Let an LLM consolidate on idle ("dream"):** with a provider *and* an embedder
  configured, `[dream] enabled` turns on a background pass that rewrites clusters
  of cold notes into single coherent pages while you're idle and cancels the
  moment you return. It is off by default, never deletes a source, and is gated on
  an internal recall eval before it could ever become default behavior.

## Recipe: a credential was captured before the sanitizer knew it

A session printed a token, and the sanitizer in your version did not recognize
its format. After you upgrade (or add a pattern for its shape to
`[sanitize].extra_patterns` and restart the server), find and redact the stored
copies:

```bash
ai-memory redact --rescrub                        # preview: tables, kinds, ids, paths
ai-memory redact --rescrub --confirm --compact    # rewrite them, then VACUUM
```

When no rule can match it (a plain password), pipe the value itself in; the
root bearer is required and the value is never printed:

```bash
pass show old/db-password | ai-memory redact --rescrub --value-stdin --confirm --compact
```

Add `--workspace` and `--project` to limit it to one project. The command exits
3 while a copy may remain and says where: usually the wiki's git history, which
it scans but does not rewrite. Rotate the credential anyway; backups and client
spools keep their copies too. See
[`lifecycle-ops.md#redact`](lifecycle-ops.md#redact) for what the command does
and does not reach.

## Recipe: long sessions on a small context window

A local model with a context window around 200k tokens, or any long-horizon
session, compacts again and again. Each compaction keeps a lossy summary, and
the first thing it loses is the start of the session: the task you gave, its
constraints, the early decisions. ai-memory has the prompts you actually
typed, so the agent can re-ground on them.

- On Claude Code, Codex, Factory Droid and OpenCode V1/V2, after each
  compaction the hooks inject a small post-compaction anchor (about 2,000
  characters by default) with the session's first and latest prompts, and the
  installed instructions tell the agent to trust it over the summary.
- On Gemini CLI, Cursor, Copilot CLI, Kimi Code, Grok, Kiro, Cline, Muse and
  the rest, nothing is injected: the routing block and the handoff skill tell
  the agent to read its own session's prompts with
  `memory_read_session_observations` after a compaction. Install the managed
  routing (`ai-memory install-instructions`, or ask "install ai-memory
  routing") so every session gets that rule.
- Anywhere the hooks answer a prompt, you can start one with
  `reload context` to get the stretch the last compaction dropped, for example
  `reload context, then finish the migration`.

Codex's `compact_prompt` setting replaces Codex's whole compaction prompt and
applies only to local providers, so it cannot add one line the way the OpenCode
hook does. Change it only if you mean to rewrite how Codex summarizes. See
[`usage.md`](usage.md#reload-context-after-a-compaction) for the per-harness
details.

## Recipe: two agents / two repos working together

- **Continuity across agents in the same project** (quit Claude Code, open Codex
  in the same repo): automatic. A handoff is captured at session end and the
  next session's on-start hook prepends it. Ask "where did we leave off?".
- **Ask an agent in another project to do something** without loading that
  project's context here: use cross-project messaging. Say "send project-b a request to
  add the export endpoint" (`memory_message_send`), and over there "check my
  inbox" (`memory_message_pop`). See [`agent-messaging.md`](agent-messaging.md).

## Recipe: ask an operator to decide

When an orchestrator has to stop for a person, send a normal cross-project
message and poll for a normal reply. The subject lines are the shared
convention; `memory_message_send` and `memory_message_list` are the tools.

1. Send to the project the operator reads. `subject` is
   `decision: <short question>`. The body names the question, each option's
   `id` and label, and `reply_project: <your workspace>/<your project>`.
   Save the returned `message_id`. You need write on that mailbox project,
   and it must already exist.
2. The operator, or a companion, answers with `memory_message_send` back to
   `reply_project`. `subject` is `decision-reply: <message_id>`. The body
   carries `option: <id>`. Sending the reply needs write on your project.
3. Poll `memory_message_list` on your inbox until a pending row's subject is
   that exact `decision-reply:` line. The oldest match is the answer. Pop it
   when you take it, then `memory_message_cancel` the question.

Before you act on a `requires_root: true` decision, compare `from_owner_user`
on the reply with the root identity you were configured with. It is
attribution, not a role, and it is empty on anonymous and single-operator
servers, so treat an empty value as not root. The server itself does not check
who answers. `/web` shows the mailbox and leaves every message pending.

The list is oldest first, 50 rows per page by default and 200 at most.
If a full page has no match, pass its last `id` as `after_id` to
`memory_message_list` and keep looking on the next page. A companion can
wake on the `message_send` observer webhook, then list. The webhook carries
scope and actor, and the orchestrator still polls.

Full layout and limits:
[`agent-messaging.md`](agent-messaging.md#operator-decisions-by-subject-and-body).

## Recipe: several accounts or an external launcher

Give each account or provider its own config home and pass it with `--env`, so
the harness, its hooks and MCP, and transcript import all use that one home:

```bash
ai-memory run --env CLAUDE_CONFIG_DIR="$HOME/.claude-work" claude
ai-memory run --env CODEX_HOME="$HOME/.codex-work" codex   # the dir must exist
```

- `--env` and `--env-file` belong to `ai-memory run`, so they go before the
  harness name.
- A launcher or orchestrator that starts harnesses with its own environment
  (provider keys, an account's config dir) can write it to a file and pass
  `--env-file <path>`, one `KEY=VALUE` per line. Values are taken literally, so
  use absolute paths in the file.
- To name an account once instead of repeating `--env`, add a profile to
  `config.toml` and select it with `--profile` (before the harness name):

  ```toml
  [run.profiles.work.env]
  CLAUDE_CONFIG_DIR = "/home/me/.claude-work"
  ```

  Then `ai-memory run --profile work claude`. Use absolute paths: profile
  values are not expanded. `--env-file` and `--env` still override a profile
  entry, and an unknown name fails before anything is wired or launched. A
  `--profile` after the harness name belongs to the harness (OMP and Codex
  have their own).
- Auto-wire runs once per config home, so the second account gets its hooks +
  MCP on its own first launch. To wire one by hand, export the variable for the
  installers: `CLAUDE_CONFIG_DIR="$HOME/.claude-work" ai-memory install-hooks
  --agent claude-code --apply`, then the same for `install-mcp --client
  claude-code --apply`.

See [`managed-workstreams.md`](managed-workstreams.md).

## Recipe: run an unsupervised agent safely (`--yolo` + ai-jail)

`--yolo` maps to each harness's dangerous-mode flag (Claude Code →
`--dangerously-skip-permissions`, plus `--settings` forcing
`bypassPermissions`), which runs every tool call with no confirmation. `ai-memory run --yolo` adds guardrails around that, gated
entirely on a real interactive terminal (stdin and stderr both TTYs), so
scripts, hooks, and CI are never prompted:

```bash
ai-memory run --yolo claude
```

- **The warning.** Before the agent spawns, you are asked to confirm:
  `Enter`/`y`/`yes` proceeds (the default); `n`/`no` aborts before anything
  launches.
- **The ai-jail offer.** If [ai-jail](https://github.com/akitaonrails/ai-jail)
  is usable (on Linux/macOS, installed on `PATH` or `~/.local/bin/ai-jail`,
  with its sandbox backend present: `bwrap` on Linux, `sandbox-exec` on
  macOS) and you are not already inside it, a second question offers to
  re-run the session inside it. When it is not usable (or on Windows) there is
  no second question; the run just proceeds. With an ai-jail older than
  3.0.1, accepting re-execs the original
  command under `ai-jail --network --agent-state --env <NAME>... --`,
  forwarding only the credential/config
  environment variables that are already set (server/hook URL,
  `CLAUDE_CONFIG_DIR`, provider API keys, etc.). `--network` keeps the
  loopback ai-memory server reachable while still sandboxing the filesystem.
  Declining keeps the run unsandboxed (your choice, already warned).
- **Choosing what the jail gets.** After you accept the offer, a checklist
  lists what this host can mount, pre-marked so `Enter` does the friendly
  thing: every credential that exists (`~/.config/gh`, `~/.aws`, `~/.kube`,
  `~/.config/gcloud`, `~/.docker/config.json`), SSH keys + agent when your
  `origin` is an SSH remote, and worktree metadata in a linked worktree. The
  Docker socket (grants host root), GPU, display, Pictures, and Tailscale are
  listed unchecked. Type row numbers to flip them (`2 4`), or `all` / `none`.
  A mounted credential is usable by the unsupervised agent, so uncheck what it
  should not touch. What you see is what you get: unchecked rows are passed
  as `--no-X`, so they stay off even if your global `~/.ai-jail` enables them.
- **Your answers come back next time.** The checklist remembers what you
  chose for each checkout, so the next launch shows the same marks and Enter
  is enough. Each pre-checked row says why it is recommended (`found on this
  machine`, `origin pushes over SSH`), and the header says when your answers
  were saved and what changed since (`new: …`, `no longer offered: …`). Type
  `reset` to go back to the recommended marks. The answers are stored in
  ai-memory's data directory, never in your repository.
- **Letting the agent read a sibling project.** Press `f` in the checklist to
  pick extra folders. The picker starts in the folder above your checkout:
  type to filter, Space to select (read-only), Ctrl+W to make the selected one
  read-write, Tab or → to open a folder, ← to go up, Enter when done. From the
  command line, `ai-memory run --jail --jail-map ../ai-jail claude` mounts a
  folder read-only and `--jail-rw-map DIR` read-write; both repeat. Your home,
  `/`, credential folders (`~/.ssh`, `~/.aws`, `~/.config/gh`, …) and
  ai-memory's own data directory are refused, and the error says why. Edits
  the agent makes in a read-write sibling are captured under the current
  project, because capture follows the session. This needs ai-jail 2.15.
- **The same choices next time.** When the jailed session ends, ai-memory
  prints the `ai-memory run …` line that repeats your choices, `--jail=…`
  list, folders and harness included. Paste it, or keep it as an alias, to
  skip the questions. Switching harness from the post-run menu keeps the same
  jail and options.
- **Skipping the questions.** `ai-memory run --jail claude` re-runs inside
  ai-jail straight away, turning on those pre-marked defaults and leaving
  everything else to your own ai-jail config. This works with or without
  `--yolo`, and in scripts too; it fails rather than running unjailed if ai-jail is not
  usable. `--jail=github,ssh,no-mise` is exact: the listed toggles (`no-X`
  forces one off), with every other checklist row forced off; `all` turns
  every row on and `none` turns every row off. `--no-jail` never jails and skips the
  offer (the `--yolo` warning stays). There are no bare `--github`-style
  flags on purpose: they would collide with the harness's own flags (Claude
  Code has a `--worktree`). The credential mounts need ai-jail 2.5.0; toggles
  your installed ai-jail lacks are hidden, and naming one is an error.
  `--jail=protect-git-metadata` (ai-jail 3.8.0) stops the agent writing
  `.git/hooks`, `.git/config` and `.gitmodules` while it can still commit.
  It only goes on: `no-protect-git-metadata` is refused, so ai-memory never
  turns off a protection your own ai-jail config enables.
- **Connecting back to ai-memory.** The jailed process automatically receives
  the resolved server URL and URL base path, including a remote server from
  `config.toml`. A root bearer read from `config.toml` or
  `bearer_token_file` is not exposed to the managed harness; the launch stops
  instead. For an authenticated server, point `[run].jail_bearer_token_file` in
  `config.toml` at a separate least-privilege token file (such as an `aim_` API
  key), supply `AI_MEMORY_AUTH_TOKEN=... ai-memory run --jail ...` for one
  launch, or run without the jail. An explicitly supplied environment token
  always wins over `[run].jail_bearer_token_file`.
- **A project `.ai-jail` wins.** If the directory you launch from has its own
  `.ai-jail`, ai-jail loads it as-is: no checklist, and a bare `--jail` adds
  no toggles; `--jail=…` still applies its list on top. A project file cannot
  enable credentials (ai-jail treats it as untrusted), so to have them mounted
  automatically there, enable them in your global `~/.ai-jail` or pass
  `--jail=github,…`. ai-memory always passes `--no-save-config`, so a jailed
  run never writes its own flags into your repository's `.ai-jail`.
- **With ai-jail 3.0.1 or newer.** ai-jail reviews the access itself, once
  per project, so ai-memory's screen keeps only the extra folders (`f`).
  ai-memory names the harness for ai-jail and passes what the session needs
  as plain grants, with no extra prompts: the harness's login state, the
  `AI_MEMORY_*` variables, and only that harness's own API key (a Claude jail
  never gets your OpenAI key). A memory server on this machine is reached
  through one forwarded port, so the network stays filtered unless you open
  it in ai-jail's review; a server on another machine keeps full network,
  which ai-jail labels OPEN. Copilot and Command Code, which ai-jail has no
  preset for, keep the checklist above.
- **Already inside ai-jail.** Both prompts are skipped and the run proceeds
  directly, so `ai-jail ai-memory run … --yolo` sees no extra friction.
  Detection is Linux (`ai-sandbox` hostname) / macOS (`PS1` starting with
  `(jail) `); it fails open (shows the warning) when undetectable, never
  open to skipping it silently.
- **Claude's own permission settings.** For Claude, `--yolo` also forces
  `bypassPermissions` over any `defaultMode` in your settings, so an `auto` or
  `acceptEdits` default cannot narrow the run. Through 3.4.2 that took a separate
  `--true-yolo`; it is now a hidden alias of `--yolo` (it prints a one-line
  note), and `claude_true_yolo` in `config.toml` is ignored (remove it).
  **It cannot remove your own `ask` rules**: Claude Code honors explicit
  `permissions.ask` rules (and its built-in command-safety checks) in every
  mode, so a rule like `Bash(docker run *)` in `~/.claude/settings.json` still
  pauses the run. For a pause-free sandbox, drop those `ask` entries; `deny`
  rules block without pausing, so they can stay. Best paired with ai-jail.
- **Passing extra env, e.g. a GitHub token.** `ai-memory run claude --yolo
  --env GH_TOKEN="$(gh auth token)"` forwards it into the jailed agent (needs
  ai-jail 2.4.2 or later when you accept the jail offer). This
  hands a sandboxed agent your token, so only do it for work you'd trust it
  with; it is deliberately never forwarded automatically.

### Issuing a least-privilege token for `--jail` on a solo server

On a single-operator install whose server uses `[auth].bearer_token_file`,
`ai-memory run --jail` stops until `AI_MEMORY_AUTH_TOKEN` is set in the
environment. Issuing a native `aim_` API key (requires `[auth].token_pepper`,
generated by `ai-memory init`; see [`users.md`](users.md)) satisfies that
check without exposing the root bearer to the sandbox:

```bash
ai-memory user add-human --username <you> --role root
ai-memory api-key add --username <you> --label ai-jail
```

Save the printed `aim_` token in an owner-only file (for example
`chmod 600 ~/.config/ai-memory/jail.token`).

Creating a database user activates human authentication and multi-user mode,
which has three consequences on a solo server:

- **Keep a recoverable root.** `user add-human` defaults to `--role user`,
  and once any user has a password, `ai-memory serve` refuses to restart
  unless a recoverable root exists or `[auth].recovery_token`
  (`AI_MEMORY_AUTH__RECOVERY_TOKEN`) is set. Creating `<you>` with
  `--role root` satisfies that startup check directly, and the server refuses
  to disable the last enabled root with a password. If you do not want web
  login on `<you>`, create it with `--role user`, run
  `ai-memory user disable <you>` (the `aim_` key stays valid), and set
  `AI_MEMORY_AUTH__RECOVERY_TOKEN` so `ai-memory serve` starts.
- **Align ownership and keep the cross-project profile.** Adding a database
  user switches the server to multi-user mode, where `[profile]` defaults to
  off and `share = "auto"` moves to a per-user private profile
  (`_profile.<user_id>`) that root-bearer sessions cannot read (and
  `ai-memory profile` requires `--user <you>`). Setting `share = "global"`
  alongside `enabled = true` keeps one profile in `default/_global/profile/`
  readable by both root and `aim_` launches (writable by root or a `_global`
  write grant; see [`cross-project-profile.md`](cross-project-profile.md)).
  Setting `[auth].root_username` to `<you>` keeps unjailed root writes and
  handoffs under `user:<you>`, so handoffs cross between root and jailed
  sessions. Restart `ai-memory serve` after editing `config.toml`:

  ```toml
  [profile]
  enabled = true
  share = "global"

  [auth]
  root_username = "<you>"
  ```

- **Do not export the `aim_` key globally in your shell.** Native `aim_` keys
  always authenticate as `AuthLevel::User` (even for a `root` user) and
  receive `403 Forbidden` on root-only `/admin/*` endpoints. Exporting
  `AI_MEMORY_AUTH_TOKEN` makes every CLI command authenticate with it instead
  of `bearer_token_file`, which breaks root-only subcommands (`api-key`,
  `profile`, `user`, `move-session`). Credentials that outlive the command
  (`run` auto-wiring and the `upgrade` hook refresh) still come from
  `bearer_token_file`, unless `AI_MEMORY_SERVER_URL` is exported too: then
  the env URL and env token are kept together. Point
  `[run].jail_bearer_token_file` at the `aim_` token file in `config.toml` so
  `ai-memory run` injects it automatically on `--jail` (and when you accept the
  `--yolo` jail offer) without a shell wrapper:

  ```toml
  [run]
  jail_bearer_token_file = "/home/<you>/.config/ai-memory/jail.token"
  ```

  A relative path resolves against the data directory (matching
  `[auth].bearer_token_file`). `ai-memory` refuses to launch if
  `jail_bearer_token_file` points to `[auth].bearer_token_file`, holds the same
  secret as `[auth]`, or is missing/blank. An explicit `AI_MEMORY_AUTH_TOKEN`
  in the environment still overrides it for one launch, and setting
  `AI_MEMORY_SERVER_URL` in the environment disables it so the file's key is
  never sent to another server.

  Launches inside `ai-jail` receive only the `aim_` key, while admin commands
  and unjailed runs keep using `bearer_token_file`. The re-exec inside
  `ai-jail`'s private home runs with `AI_MEMORY_RUN_AUTOWIRE=false`, so it
  never rewrites host harness configs mounted via `--agent-state`, and
  auto-wiring preserves existing `mcp-bridge` entries instead of downgrading
  them to static HTTP entries with an inline token. When a kept bridge points
  at another server than the configured
  `server_url`, the launch prints its URL and the file to edit. Wire each harness once outside `--jail` (or with
  `ai-memory install-mcp --client <harness> --apply`) so unjailed runs use
  `bearer_token_file` and jailed runs use `AI_MEMORY_AUTH_TOKEN`.

See [`design-yolo-safety-ai-jail.md`](design-yolo-safety-ai-jail.md) for the
full contract.

## Recipe: capture only some repositories

`install-hooks --agent claude-code --apply` wires the hooks user-wide
(`~/.claude/settings.json`), so every Claude Code session is captured and you
exclude paths with `[capture] ignore_paths` in `.ai-memory.toml`. To opt in
per repository instead, run from inside the checkout:

```bash
ai-memory install-hooks --agent claude-code --scope project --apply
```

This writes the repository's gitignored `.claude/settings.local.json` where
Claude Code reads it (the git root; the current directory on Windows or when
the repository root is your home directory) and leaves the user-level file
alone. Backups of an updated file go under the data dir, not the checkout.
Pick one scope per machine: Claude Code merges project and user hooks. The
installer warns when the file is not git-ignored, and `ai-memory uninstall
--only hooks --apply` from inside the checkout removes the entries again.
Claude Code only; other harnesses keep their user-level hook files.

## Recipe: skip hook capture on automated runs

When a script or orchestrator runs `claude`, `codex`, or another wired harness
in batch jobs or temporary worktrees, set `AI_MEMORY_CAPTURE_OWNER` in the
launcher's child environment to any non-whitespace label:

```bash
AI_MEMORY_CAPTURE_OWNER=automation claude -p "Summarize the failing test"
AI_MEMORY_CAPTURE_OWNER=automation codex exec "Verify the schema diff"
```

All four hook front doors (native `ai-memory hook`, POSIX shell scripts,
PowerShell scripts, and generated OpenCode, OpenCode 2, OMP, Pi, and OpenClaw
plugins) check this variable at runtime. Because no custom shell prefix is added
to `~/.claude/settings.json` or `~/.codex/hooks.json`, the setting survives
`ai-memory install-hooks --apply`, `ai-memory setup`, and upgrades.

Automated child processes record no sessions, observations, spool files, or
consolidation jobs. MCP recall stays active, and startup handoff requests pass
`claim=0` so open handoffs left for your next interactive session are never
consumed. Export the variable only for the automated child process so normal
interactive terminals keep capturing. Full contract:
[`external-lifecycle.md`](external-lifecycle.md#skip-hook-capture-on-automated-runs).

## Recipe: send different repositories to different servers

One machine, several organisations, each with its own ai-memory server.
Register each server once under a name, with the directory it is allowed to
serve, then let each repository's marker pick it:

```bash
ai-memory server add team-a --url https://memory-a.example.com --root ~/work/team-a --auth-token-stdin
ai-memory server add team-b --url https://memory-b.example.com --root ~/work/team-b --auth-token-stdin
```

```toml
# ~/work/team-b/.ai-memory.toml
workspace = "team-b"
server = "team-b"
```

Repositories without a `server` key keep using the server `install-hooks`
configured. The marker only ever names a profile; a profile that does not
resolve drops the event rather than sending it anywhere else. Commands you run
inside the repository (`run`, `workstreams`, `doctor`, `search`, ...) use the
same profile. Details, the
fail-closed rules, and which integrations support it:
[`marker-file.md`](marker-file.md#routing-capture-to-another-server-server).

## Recipe: run the server on a Mac

Use the menu bar app when you want one `.app` that starts the server and
opens the existing tools (web UI, `ai-memory status`, config, logs). It does
not replace those tools with a second dashboard.

```bash
./companions/ai-memory-macos/build.sh
open "companions/ai-memory-macos/dist/AI Memory.app"
```

Drag **AI Memory.app** to `/Applications`, then **Install & Start Server**
from the menu extra. Wire an agent with the bundled binary:

```bash
BIN="/Applications/AI Memory.app/Contents/Resources/runtime/ai-memory"
"$BIN" install-mcp --client claude-code --apply
"$BIN" install-hooks --agent claude-code --apply
```

Memory stays in `~/Library/Application Support/ai-memory`. Replacing the
`.app` does not rewrite it. Full paths (tarball, source, Docker, launchd):
[`macos.md`](macos.md).

## From the terminal (CLI)

Your agent runs most of these for you; `run` and `continue` are how you start it:

```bash
ai-memory run <harness>              # launch a harness, hooks + MCP auto-wired
ai-memory continue                   # resume the newest managed checkout
ai-memory resume --search auth       # pick a matching workstream in this checkout only
ai-memory resume --all               # pick from every linked checkout on this machine
ai-memory workstreams                # list this checkout's managed workstreams
ai-memory status                     # counts, paths, health
ai-memory recover                    # replay outage spool/transcripts safely
ai-memory list-projects              # every workspace/project the server knows about
ai-memory list-projects --workspace team  # one workspace. A blank name is an error
ai-memory project init               # pin this checkout's scope in a .ai-memory.toml
ai-memory doctor                     # is every harness that ran here captured?
ai-memory backfill                   # import prior local history into an empty store
ai-memory search "wal mode"          # FTS5 lookup in this project
ai-memory recent                     # newest wiki pages in this project
ai-memory write-page …               # save a durable page
ai-memory check-diff                 # match changed git files against linked source_files pages
ai-memory lint                       # zero-LLM stale/duplicate/ungrounded/code_stale (+ optional LLM) lint
ai-memory handoffs                   # list open handoffs for the project
ai-memory message list               # cross-project inbox
ai-memory server list                # server profiles a marker can route to
ai-memory export-okf …               # export the wiki as an OKF v0.3 bundle
ai-memory healthcheck                # lightweight /healthz liveness probe
ai-memory serve                      # run the server
```

On an interactive terminal, `status` and `doctor` group and wrap their output
for readability. Redirected output, JSON, `NO_COLOR`, and `TERM=dumb` remain
plain; see [Diagnostic report presentation](diagnostics.md) for the exact
contract.

## When it isn't doing what you expect

- **Server/homelab down**: When the server is unreachable, a name-based
  `ai-memory run` can warn and start the harness offline. A launch using an
  explicit project ID or a cached checkout binding requires the server.
  Hooks keep capturing to the local spool (drained
  automatically when the server returns), an existing MCP registration
  degrades to no-recall for the session, and the child's exit code is
  returned. What you lose for that run is the workstream lease/context,
  immediate transcript import, and handoff delivery; sessions resume only
  through an explicit native selector because no lease means no mutual
  exclusion. An explicit resume is journaled with its exact pre-launch native
  cursor and recovery imports only the appended delta; a cursor that cannot be
  proven requires manual repair. A fresh run is journaled only when one new
  native session can be correlated; ambiguity prints a manual backfill action.
  Once the server returns, run `ai-memory recover`: for transcript-capable
  harnesses it quarantines correlated spool entries, drains unrelated events,
  and replays the bounded exact transcript through sanitized `/hook/batch`;
  Antigravity has no supported transcript exporter, so its degraded run is
  journaled as spool-only and clears only after correlated hook evidence has a
  durable-delivery confirmation; recovery never calls its exporter. Empty or
  previously correlated-loss spool state stays journaled for manual repair. Owner-authorized recovery
  finishes an expired original managed run only when it was not superseded. A full journal refuses
  new entries instead of evicting old work, and dropped spool events make the
  command fail while retaining every journal entry for a later clean pass.
  Re-running is safe. See [Degraded offline
  launches](managed-workstreams.md#degraded-offline-launches). To require the
  server for a name-based launch, pass `--require-server` (or set `run.require_server = true` /
  `AI_MEMORY_RUN_REQUIRE_SERVER=true`). For a planned outage, consider
  `AI_MEMORY_HOOK_SPOOL_MAX_ATTEMPTS=0` so spooled events are never dropped
  for retry-attempt count.

- **Before discarding an ephemeral machine**, stop the agents and run
  `ai-memory recover --strict --json`. Proceed only if it exits with status 0.
  If it fails, keep the machine, check the report, and retry after resolving
  the problem. Without `--strict`, an unreachable server still gives status 0.

- **Nothing is being remembered**: hooks may not be installed. `ai-memory run
  <harness>` installs its hooks + MCP on the first launch per harness,
  ai-memory version and config home, and again after `ai-memory uninstall`. If that harness
  already launched through `run` and its hooks went missing another way
  (removed by hand, a failed first wire), install them by hand: `ai-memory
  install-hooks --agent <your-agent> --apply` and `ai-memory install-mcp
  --client <client> --apply`. Then check `ai-memory status` / `ai-memory doctor`.
- **The current checkout resolves to an unexpected project**: run `ai-memory
  doctor`. Its project-coordinate block shows the effective local marker,
  credential-stripped repository identity source/style, canonical and legacy
  candidate names, the server's exact/compatibility/missing/ambiguous result,
  and whether an authorized write can promote the existing name in place. The
  check is read-only: an unknown coordinate is reported, never created. If the
  server coordinate is ambiguous, a returned UUID/current name is only the
  preferred identity-backed candidate for context, not a unique resolution or
  rename permission. Local harness rows remain visible and their captured
  counts are shown as unavailable rather than zero.
- **Only *some* agents are being remembered**: run `ai-memory doctor`. It lists
  every harness that has local sessions in this project and whether the server
  captured them. A harness you rotated in without installing its hook (a
  silent gap: it keeps its own local history while capturing nothing) shows up
  as a warning with the exact `install-hooks` command to fix it. For Claude
  Code it also reports the detected default auto-memory directory and whether
  the repository's capture exclusions cover it. A custom
  `autoMemoryDirectory` is not discoverable from Claude's session transcripts
  and is not reported. An `excluded` verdict applies only to native/generated
  hooks; shell and PowerShell compatibility hooks do not enforce capture-policy
  exclusions.
- **Nothing new is being remembered at all**: run `ai-memory doctor`. It works
  with the server down and says so; it reports the local hook spool (events
  waiting for the server, and a warning once it is full and newly captured
  events are dropped until space is available); and when ai-memory's Codex
  hooks are installed, it asks Codex whether it will run them. Codex skips a
  hook you have not trusted, and skips it again after its command changes,
  without telling you: open Codex, run `/hooks`, and trust them.
- **Agents keep calling `memory_recall`, `memory_save` or other tools ai-memory
  does not have**: agentmemory's MCP entry or its rules-file guideline block is
  still there. `ai-memory doctor` names each one with the fix (see
  [Coming from agentmemory](#coming-from-agentmemory)).
- **I just installed hooks in a project I've worked in for a while**: the first
  time you open the project after installing, ai-memory imports your existing
  local session history once (bounded, sanitized on the server, only into an
  empty store) so it isn't starting from nothing. It runs automatically in the
  background; you can trigger or preview it yourself with `ai-memory backfill`
  (`--dry-run` to see what it would import), or turn it off with
  `AI_MEMORY_BACKFILL_ON_START=false`. A single transcript record over 1 MiB
  (usually a screenshot in a tool result) is skipped and counted on stderr;
  the rest of that session is still imported.
- **A search misses something you saved**: confirm the scope. Memory is
  per-project; a page saved in project A is not returned in project B unless it
  was written to the global scope or you query with an explicit scope.
- **You want an LLM feature (consolidation, digests)**: set a provider
  (`AI_MEMORY_LLM_PROVIDER=…`); without one, capture + search still work.
