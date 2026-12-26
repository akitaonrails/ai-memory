# Design: bind a managed session to its launch project (#2620)

**Status: implemented on `release/3.8`.** Two parts are left open and listed at
the end.

## Problem

An operator runs `ai-memory run` in repository A and in repository B at the same
time, against one server and under one account. Hooks route every event by its
directory, so capture stays apart. MCP calls did not:

- A direct HTTP client sends no session identity. An unscoped call resolved to
  the operator's last active project, so A read and wrote B's memory whenever B
  had the newer hook event. Codex is wired this way by default.
- The session-aware bridge sends the session id, so its calls follow that
  session's own pointer. One tool call into B's checkout moves the pointer, and
  after `/clear` the bridge keeps its launch-time id, so nothing moves the entry
  back.
- A handoff written through the first path sits in the wrong project, and the
  next session start there claims it.

## What already worked

| Request | Status before this change |
|---|---|
| Hooks stay in the checkout they run in | yes, by event `cwd` |
| The session-less bridge fills its launch directory's project | yes (#1979) |
| The session-aware bridge falls back to its launch directory on a pointer miss | yes (#2005) |
| An unscoped `memory_handoff_begin` or page write with a registered `cwd` goes to that checkout | yes (#2680, #2705) |
| Listing handoffs claims nothing, and accepting an id claims only that one | yes |
| Every session start can offer instead of claim | yes, `[handoff] claim_on_session_start = false` (#959) |

## Binding

The server already stores what is needed. A managed run belongs to a workstream,
which holds the workspace and project the launch resolved, and the run records
the native session it is linked to. The client already names that session on
each call: through the bridge header, OpenCode 2's metadata, or the metadata
Codex puts on every `tools/call`
(`_meta["x-codex-turn-metadata"].session_id`, observed on Codex 0.179.0, equal
to the id its hooks report).

So for a call that names no scope, the server looks up the caller's live run by
native session id and fills in that project as an ordinary explicit argument.
The rules:

- The session id is not a credential. The run must belong to the same operator as the
  authenticated caller, and the filled project is authorized like a typed one.
  A caller who guesses a session id gains nothing they could not name.
- Only a live run binds. Finished and lapsed runs do not. Sessions attached
  by a direct launch's hooks do not either; they keep following their hooks.
- The caller's own words win. An explicit scope is kept. A `cwd` in a
  registered checkout, or outside the launch directory, keeps its own
  resolution.
- Recall follows capture. A run opened with `--project NAME` can differ from
  the project the hooks record the session in. That run does not bind.
  `--project-id` pins both sides and does.
- Two live runs of different projects claiming one session bind nothing.
- No failing closed. Without a binding, the call resolves as before (#678).
- An unknown Codex id is ignored. It counts only if it names a live run or a
  session the hooks published. Otherwise a Codex without hooks would start
  missing the pointer, and its writes would be refused (#564).

When the session's pointer already agrees with the launch, the call is left
alone, which keeps the project's `[recall] default_global` preference.

## Handoffs of uncertain origin

A managed start now offers a manual handoff, by id and without claiming it, when
nothing ties it to the project. It is certain when any of these holds:

- it records its source session;
- its `cwd` is inside the starting directory or the project's registered
  checkout;
- its project was named, matched by `cwd`, or taken from the caller's own
  session when it was written.

Migration V129 adds `handoffs.scope_inferred` for the last one. Rows written
before it have no record, so only the first two can clear them. An older handoff
that named its project but carried neither a session nor a `cwd` is therefore
offered and stays open until someone accepts it by id. The migration rewrites no
row.

Automatic handoffs always carry their session, and unmanaged starts claim as
before.

## Alternatives rejected

- Send the run id as a header. Every client's MCP configuration would need
  rewriting, a shared Codex daemon keeps a stale `AI_MEMORY_RUN_ID` from an
  earlier launch, and it adds a protocol surface for something the session id
  already identifies.
- Refuse unscoped calls that cannot be bound. #678 tried failing closed on an
  unresolved pointer, and normal use broke.
- Let the bridge fill the launch project into every call. It covers no direct
  HTTP client, and it would drop `default_global`.
- Make hooks sticky for managed runs. Following a session into another
  checkout is deliberate (#394), and `[routing] mid_session = "sticky"` already
  turns it off.

## Invariant #16

Pages stay shared: the binding picks a project and never filters by author. The
two `state = 'open'` guards on a claim are untouched, because an offered handoff
never reaches the claim. Pointers stay keyed by the caller's coordinate,
and the binding neither writes nor moves one.

## Left open

- Static HTTP entries that name no session. Claude Code on a direct HTTP
  entry, and other clients that send no session metadata, give the server
  nothing to match. They need the bridge or explicit scope arguments.
- `--project` and `--project-id` with the session-less bridge. It fills its
  directory's project and does not see the override.
