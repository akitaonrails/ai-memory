# ai-memory-wikisync

Team-wiki sync companion for
[ai-memory](https://github.com/akitaonrails/ai-memory) (issue #986, slices
1, 3, 4 and 5). It keeps explicitly allowlisted page families of a running
ai-memory server in step with a directory inside a project repository, so a
team's shared memory can live as reviewable markdown in git:

- `export` copies server pages into the repository (one way).
- `sync` also sends repository edits back to the server, through the public
  `memory_write_page` MCP tool, and with `--propagate-deletes` carries
  deletes both ways through `memory_delete_page`.
- `sync --check` is a read-only CI gate, and `install-hook` runs `sync`
  after every git merge.

`sync --apply` supports both HTTP transport modes, including
`serve --http-stateful`. It needs ai-memory 3.0 or later: every write and delete is
conditional on the page version the plan saw, and an older server would
ignore that condition, so `sync` refuses to write to one.

It is a standalone Cargo package (own workspace, own lockfile); the root
ai-memory workspace does not build or test it:

```bash
cargo test --manifest-path companions/ai-memory-wikisync/Cargo.toml
cargo fmt --check --manifest-path companions/ai-memory-wikisync/Cargo.toml
cargo clippy --manifest-path companions/ai-memory-wikisync/Cargo.toml --all-targets -- -D warnings
```

The [Windows workflow](../../.github/workflows/windows.yml) checks this
companion separately when its files or that workflow change, when a PR has
the `windows` or `full-ci` label, and on nightly or manual runs.

## Usage

`plan`, `export`, and `sync` read pages through `/api/v1`. Start the server
with `ai-memory serve --transport http --enable-api`. If you already use
`--enable-web`, the API is enabled too.

```bash
# Always start with a dry-run: lists create/update/unchanged, writes nothing.
ai-memory-wikisync plan \
    --server http://127.0.0.1:49374 \
    --workspace demo --project app \
    --dest ./wiki \
    --include _rules --include decisions

# Same listing, then write — export without --apply is still a dry-run.
ai-memory-wikisync export ... --apply

# Two-way: dry-run plan of imports and exports, then apply it.
ai-memory-wikisync sync ...
ai-memory-wikisync sync ... --apply
# A page changed on both sides is a conflict until a side is chosen.
ai-memory-wikisync sync ... --apply --prefer repo   # or --prefer server
# Carry deletes too (at most 10 per run unless --max-deletes says otherwise).
ai-memory-wikisync sync ... --apply --propagate-deletes
```

- The state file records the server, workspace and project it came from. If
  you point the same `--dest` at a different scope, the run refuses before
  writing (a foreign baseline would make that project's pages look deleted);
  pass `--adopt-scope` to discard the baseline and export fresh.
- `plan` never writes, not even the state file.
- `export --apply` writes/updates markdown files under `--dest` and prints
  the `git add` / `git commit` / `git push` commands you may run yourself.
  The tool never runs git, never commits, and never pushes. The printed
  commands are quoted for a POSIX shell (`/bin/sh`, or Git Bash on Windows),
  so a `--dest` containing spaces or an apostrophe stays a single argument
  when copied. The suggested `git add` and `git rm` commands use
  `--literal-pathspecs` so Git treats a directory like `wiki[1]` literally
  and leaves a neighboring `wiki1` alone.
- `--include FAMILY` is a strict, explicit allowlist of top-level wiki
  families: a directory (`_rules`, `decisions`, …) or the exact filename of a
  top-level Markdown page (`--include roadmap.md` selects `roadmap.md`;
  `--include roadmap` does not). At least one is
  required and a bare `*` is refused: only what you name is exported.
- Auth is a bearer token via `--token` or `AI_MEMORY_AUTH_TOKEN` (plus
  `AI_MEMORY_SERVER_URL` for the server origin). Tokens are never logged
  and never written to disk.

## What it writes

Each file is a small frontmatter, then the server body verbatim:

```markdown
---
title: "Commit rules"
tags: ["git"]
pinned: true
---
# Commit rules
...
```

Only the fields `memory_write_page` accepts and this tool round-trips appear:
`title` (when the page sets one in its frontmatter), `tags` (when there are
any), `pinned` (when true), and `tier` (when it is not the default
`semantic`). A title the server derives from the body's first `# ` heading
or the path is left out, so after an import it still follows the heading.
This includes pages whose server frontmatter has a null or blank `title`.
A `title:` line an earlier version exported for such a title is dropped on
the next import or, in a clone without sync state, rewritten away; one you
add in Git is sent as the page's title. The values are JSON strings and
lists, which are also valid YAML. A title keeps its line breaks inside the quoted
string as escapes such as `\n`. A sync sends these fields back with every
import, because the tool clears whatever a write omits. Server-generated keys
(`type`, `generated`, `last_modified_by`) never reach the repository.

All local bookkeeping lives in one state file,
`.ai-memory-wikisync/state.json` (mode 0600, atomically replaced after
each successful write batch). For each page it stores SHA-256 hashes of
the bytes last written and the server's parsed frontmatter, plus the
server `ETag` and version ID. Older entries still load. The next export
or sync with `--apply` reads the full page to fill in the missing hash.
If the server accepts an import but reading it back fails, sync also
records the hash of the expected export. Before applying another edit or
propagating a deletion, it checks both the version ID and the exported
bytes. A conflict leaves both copies intact for review. Older pending
entries use the submitted file hash, so a formatting difference alone
may require review. The state holds no page content or credentials.

Mutating `export --apply` and `sync --apply` runs take an exclusive OS lock
for the destination before loading this state and hold it through planning,
writes, and the final state save. A second mutating run fails promptly with a
busy-destination error; a crash releases the lock automatically. Read-only
`plan`, dry-run export/sync, and `sync --check` do not create or take the lock,
so they remain strictly non-mutating; when run alongside an apply, their report
may describe the state before that apply finishes.

The state is per clone. The state directory carries a `.gitignore` of `*`,
so committing the destination never commits the state: two clones that
shared one would conflict on every merge and trust each other's baselines.
An export made before this file existed may already have committed the
state; untrack it once with
`git rm -r --cached <dest>/.ai-memory-wikisync`.

## Safety model

This section describes `plan` and `export`; `sync` adds the rules under
[Two-way sync](#two-way-sync).

- **API-only.** Documented read-only `/api/v1` endpoints (incremental
  `recent` listing with cursor paging, single-page reads with
  `ETag`/`If-None-Match` revalidation; when a legacy server returns a limited
  `recent` array, the full `pages` listing is fetched instead). If a full
  page response arrives without an `ETag`, the next run fetches the page
  again instead of reusing an earlier version's `ETag`. No admin routes,
  and `plan` and `export` never write to the server. `401`/`403`/`404` become
  clear errors; page count
  and body size are bounded per run.
- **Path safety.** Every server-reported path is validated into a
  portable shape (ASCII, no traversal, no dotfiles, no reserved Windows
  names, `.md` leaf, bounded depth/length) before it is joined onto
  `--dest`; case-fold collisions are refused; symlinked destinations,
  symlinked components and symlinked state directories are refused; files
  are replaced atomically through an unpredictably named, exclusively
  created staging file (tmp + rename + fsync), so a symlink planted in a
  shared destination can be neither followed nor raced
  (GHSA-jr85-7366-xrm2).
  On Windows, ordinary absolute and relative destinations are accepted;
  directory junctions and paths through them are still refused.
- **Local edits win until forced.** Each page is compared three ways:
  destination file, last exported state, server body. A file that
  diverged from both is reported with a diff summary and refused. The summary
  identifies the first differing line, including appended or removed lines;
  a missing line is shown as `<end of file>`. A final-newline-only difference
  identifies which file has the newline. The whole batch is then refused and
  nothing is written. `--force` overwrites the
  divergent files with server content.
- **Edits during export are preserved.** Before each replacement, `export
  --apply` rechecks the file against the bytes the plan read. A file edited,
  created or removed during the server requests is left alone, even with
  `--force`, and the run exits non-zero. Earlier files may already have been
  exported; the state stays at the previous successful batch so the next run
  compares those files again.
- **Never deletes.** `plan` and `export` never delete local files or server
  pages, including brand-new local files inside an allowlisted family.
  Only `sync --propagate-deletes` deletes (see below).
- **Untrusted content.** Page bodies are data. They are transported
  verbatim and never executed, rendered, or interpreted. Paths that would
  escape `--dest` are refused.

## Two-way sync

`sync` classifies every page in the allowlisted families from three
versions: the repository file, the state entry (what the last sync wrote),
and the server page rendered into file bytes.

| Repository | Server | Action |
|---|---|---|
| unchanged | changed | export the server page |
| changed | unchanged | import the file with `memory_write_page` |
| new file | no page | import (create) |
| changed | changed | conflict: nothing is written until `--prefer repo` or `--prefer server` |
| deleted | unchanged | reported; with `--propagate-deletes`, the server page is deleted |
| unchanged | deleted | reported; with `--propagate-deletes`, the file is deleted |
| deleted | changed | with `--propagate-deletes`, a conflict: `--prefer repo` deletes the page, `--prefer server` re-exports the file |
| changed | deleted | with `--propagate-deletes`, a conflict: `--prefer repo` re-creates the page, `--prefer server` deletes the file |

Safety rules:

- **Writes only through MCP.** No wiki file or SQLite access; the server's
  sanitizer, admission and attribution apply to every import.
- **Dry-run by default.** `--apply` is required, and any refused page
  (a conflict, an invalid file) blocks the whole batch.
- **Frontmatter is required to import.** A file without it would clear the
  page's title, tags and pin on the server, so it is refused.
  If you set `tier`, use `working`, `episodic`, `semantic` (the default),
  or `procedural`. An unknown tier blocks the batch during planning and
  makes `sync --check` exit with code 4.
- **Metadata the write cannot carry is protected.** A server page with any
  frontmatter key other than `title`, `tier`, `pinned`, `tags`, `type`,
  `generated` and `last_modified_by` (a consolidated page's `summary` or
  `sources`, an MCP write's `kind` or `abstract`) is never overwritten by an
  import. The refusal names the keys. The same protection applies to a
  non-null `tags` value that is not an array of strings, a non-null
  `type` or `title` that is not a string, and a non-null `pinned` value
  that is not a boolean. For example, a write would drop `pinned: yes`
  or the number in `tags: [db, 2026]`, or replace `type: [Decision, ADR]`
  and `title: 2026`, even if you only edited the body. Sync also protects
  an entire YAML block containing a list or a non-null scalar.
  If the server file declares a `tier` or a boolean `pinned` value that
  differs from the index, sync refuses the import until they agree.
  After a failed reindex, a file with `tier: 1` can still have `semantic`
  in the index. You can still change a valid tier or pin in Git.
  Sync also refuses an import that would replace an explicit OKF `type`
  with the path family's default, such as changing a `Terminology` page
  under `notes/` to `Note`. These pages still export.
- **Wiki edits can precede indexing.** After a successful export or
  readback, sync compares the server content with the saved copy even
  when the index still reports the old page ID. If the wiki file changed,
  an edit in Git or a deletion with `--propagate-deletes` conflicts with
  that edit.
- **Every write is conditional.** Each import carries the page version the
  plan classified (`expected_page_id`), or `create_only` for a new page, and
  each delete carries the version too. An edited repository file triggers a
  full page read, so classification and the write precondition use the same
  server version. Unchanged files still use ETag revalidation. A page that
  changes on the server
  after it was classified is refused by the server, reported as "changed
  during this run", and left with its old state for the next run; the other
  pages still sync, and the run exits non-zero. Before applying, sync checks
  that the server advertises the tool and precondition for each planned
  mutation. For example, the compact `core` profile permits imports but
  blocks a batch that would also delete a server page. Immediately before
  sending each import, sync rereads the repository file. If it changed or
  disappeared, sync skips the import, keeps its previous state, and reports
  the change so you can run sync again. An export, a file
  delete, or an import's rewrite (below) touches a repository file only
  while it still holds the bytes the plan read, so a file edited during the
  run is kept, reported as "changed in the repository during this run", and
  picked up by the next run.
- **The server's version wins after an import.** If the server stores
  something other than the file (the sanitizer redacting a secret), the file
  is rewritten with the server's rendering, unless it was edited after the
  plan read it. If another writer replaces the imported version before the
  readback, sync reports the race and exits nonzero after syncing the
  other pages. It keeps the local file and the acknowledged version ID
  so the next sync can pick up the newer server edit without repeating
  the import.
- **Deletes are opt-in.** Without `--propagate-deletes` a delete is only
  reported, and the page keeps its state entry so the next run reports it
  again. With it, a side is deleted only if it is unchanged since the last
  sync; a delete against an edit is a conflict like any other. When both
  server version IDs are available, a newer version conflicts with a
  repository delete even if only unexported metadata changed. With a saved
  frontmatter hash, sync also detects changes to fields such as `abstract`
  before the index assigns a new ID. A backlink change alone does not
  block deletion. Pages gone from both sides drop out of the state.
- **Delete safety.** More than `--max-deletes` deletes (default 10) refuses
  the whole run. A pin in the server's wiki file or index blocks deletion
  unless you pass `--prefer repo`. A file is deleted only through the
  same path checks as a write (no symlinked file or directory, nothing
  outside `--dest`) and only if it
  still holds the bytes the plan classified. Before deleting a server page,
  the tool rechecks that its repository file is still absent. A file restored
  during planning keeps the server page and baseline, even with `--prefer repo`;
  the run reports the change and exits non-zero so the next sync can reconsider
  it. Before deleting repository files, the tool refreshes the server page
  listing. A page present in the refreshed listing keeps its file and
  baseline, including with `--prefer server`, and is reported for the next
  sync. The tool never runs git: it prints the `git rm` to stage the deletes.
  Apply order is imports, exports, server deletes, file deletes.

## CI and post-merge

`sync --check` writes nothing (no files, no state) and reports through its
exit code:

| Exit | Meaning |
|---|---|
| 0 | in sync |
| 1 | error (server unreachable or refusing the request, invalid destination, …) |
| 2 | usage error (clap) |
| 3 | drift: imports, exports or deletes are pending (unpropagated deletes count) |
| 4 | conflicts or refusals need a person; wins over 3 |

If a pipe reader stops early, for example `sync --check … | head`, the
check still returns its verdict. `plan` and `export` also keep their exit
status, including refusals to overwrite local edits. Other errors writing
the report return 1.

With `sync --apply`, a failure to print the initial plan stops the run before
it changes any pages. If the reader closes later, the remaining pages still
sync and the run saves its state. A concurrent edit still makes the command
fail and names the skipped page on stderr.

A clone without a state file (every CI checkout: the state is never
committed) compares the repository with the server directly, so a page that
differs is drift (3), not a conflict. `--check` cannot be combined with
`--apply`. See [the cookbook](../../docs/cookbook.md) for a GitHub Actions job.

### Preserve page line endings in Git

Wikisync compares the exported Markdown files byte for byte. With
`core.autocrlf=true`, Git can check out an LF page with CRLF line endings.
In a fresh clone, `git status` is clean but `sync --check` reports drift
(exit 3). To keep the original bytes on every platform, add this rule to the
repository's root `.gitattributes` before committing the first export.
Adjust `docs/wiki` to match your export directory.

```gitattributes
docs/wiki/**/*.md -text
```

The rule disables Git's line-ending conversion for those pages during both
staging and checkout. It also preserves CRLF already present in a server
page's body. For an existing wiki, commit the rule and run `sync --check`
in a fresh clone. If the original commit already converted a page's line
endings, compare the tracked page with a fresh export before updating it.

### Install the post-merge hook

`install-hook` writes a git `post-merge` hook so a pull or merge reports
(or, opt-in, applies) a sync:

```bash
ai-memory-wikisync install-hook --workspace demo --project app \
    --dest docs/wiki --include _rules --include decisions \
    [--on-merge report|apply] [--propagate-deletes] \
    [--hooks-dir DIR] [--append] [--print]
ai-memory-wikisync uninstall-hook --dest docs/wiki [--hooks-dir DIR]
```

- The hook runs `( command -v ai-memory-wikisync >/dev/null &&
  ai-memory-wikisync sync … ) || true`: a missing binary or a failed sync
  never fails the merge. It reports by default; `--on-merge apply` adds
  `--apply`. It never passes `--prefer`, and passes `--propagate-deletes`
  only if it was given at install.
- It lives between `# >>> ai-memory-wikisync >>>` and
  `# <<< ai-memory-wikisync <<<`. Re-running `install-hook` replaces that
  block; `uninstall-hook` removes only the block (and the file, if nothing
  but a shebang is left).
- The hooks directory is found by walking up from `--dest` to `.git`,
  following a worktree's `gitdir:` file and `commondir`, so one hook serves
  every worktree; `--dest` is written relative to the repository root. If
  `core.hooksPath` is set in the repository's config, the install is refused:
  pass `--hooks-dir` with that directory, or `--print` the block for your hook
  manager.
- Workspace, project, destination and family names starting with a dash
  stay attached to their option in the generated command (for example,
  `--dest='-wiki'`). Run `install-hook` again to update an existing hook.
- No token is ever written (`--token` is refused; the hook reads
  `AI_MEMORY_AUTH_TOKEN` when it runs), every argument is single-quoted, and
  newlines or NUL are refused. The file is replaced atomically, with mode
  0755, through an unpredictably named, exclusively created staging file;
  a symlinked hook is refused, and an existing hook without the block
  is refused unless `--append` is given and its shebang is a POSIX shell.
  The companion never runs git.

## Roadmap (#986)

1. Read-only export into a project repository (`export`).
2. Conditional mutation seam (compare-and-write) in core (ai-memory 3.0).
3. Two-way sync (`sync`): repository edits flow back through the public MCP
   write tool.
4. Deletes and conflict reporting (`--propagate-deletes`, conditional
   writes).
5. Post-merge hook and CI integration (`install-hook`, `sync --check`)
   (ai-memory 3.0).
