# Offline task continuity evaluation

This standard-library Python 3.10+ prototype restores one complete verified
snapshot for one explicitly identified (owner, scope, task). A snapshot
contains a build identifier, a complete list of unresolved flags, and one
concrete proposed next step bound to its revision. It produces text only.
It does not run actions, change task state, integrate with production, or
treat its proposed action as authorized.

The caller must already have authenticated the viewer, enforced access
control, verified checkpoint provenance, and supplied well-typed records. It must also provide a fresh authoritative
head (exact task IDs, revision, content token) from an independently
authenticated source, **not** derived from the retained history. The
prototype uses a SHA-256 token over a versioned, deterministic representation
of the task key and complete head snapshot. The token identifies content; it
does not authenticate the provider or show that the authority itself is current.
The `verified` bit represents that upstream attestation; it is not derived
from notes and does not verify a build or authenticate an owner. Full
snapshots are authoritative, so intentionally resolved flags can be dropped
by the verified writer in the next revision. The prototype requires
complete retained history from revision 1. A gap, fork, invalid verified
checkpoint, or absence of a verified record requests human review and does
not return an actionable checkpoint. Exact duplicate deliveries are
harmless. A contiguous but truncated history, an unrecognized authority,
or a head at the right revision with different content also requests human
review without proposing the stale action. Drafts and other task/owner/scope IDs are not eligible.

From repo root:

```sh
python3 -B -m unittest discover -s evals/task_continuity -v
```

In the frozen synthetic delayed-delivery scenario, both approaches receive
three exact-scope records: revision 1, revision 2, and a later delivery of
revision 1. Expected restored build is build-b, expected unresolved flag
is "Migration timing unverified.", and expected next step is to measure
the migration on a disposable database. The naive latest-received
comparator matches none of those three fields; structured continuity
matches all three for every permutation of input order. This is one
illustration of stale replay, not an estimate of typical accuracy, scale,
or latency. The tests also cover verified divergence, draft records,
missing history, and exact scope isolation.

A second synthetic case withholds the authoritative revision 3 while
retaining contiguous revisions 1 and 2. The recency comparator proposes
a stale action; structured continuity refuses to propose one until the
matching revision 3 arrives. Same-revision but different build, flags,
or action text is also rejected. These are offline fixtures, not a live
authenticated head service or evidence about concurrent updates.

## Native restart smoke: exact checkpoint lookup vs search

Use the trusted stock CLI built from
`c2ed139818fa0dc63c36636896f8e2d8ab5027f6` with the locked Rust 1.95.0
toolchain. From repo root:

```sh
AI_MEMORY_NATIVE_RESTART_BINARY=/absolute/path/to/ai-memory \
  python3 -B -m unittest discover -s evals/task_continuity -v
python3 -B -m evals.task_continuity.native_restart \
  --binary /absolute/path/to/ai-memory
```

The harness starts two serial, authenticated loopback server processes using the
same disposable profile/database. It writes an old result, preserves it as a
historical page, then updates the exact task's designated checkpoint file
before restart. The post-restart API must return a different version ID. The
same project, corpus, actor, server and 1024-byte UTF-8 **selected-record** budget
apply to each arm. Both available outcomes are visible in search top five.
The budget bounds the final path and body for one selected record, not the
total HTTP reads or an entire agent prompt. Whole records that exceed the
budget are discarded, not truncated.

| Synthetic case | Stock search first result | Newest valid result in stock top 5 | Exact checkpoint |
| --- | --- | --- | --- |
| Failure after pass | stale pass | current failure | current failure |
| Pass after failure | stale failure | current pass | current pass |
| Designated checkpoint missing | historical pass | historical pass | no suggestion |

The recency control compares timestamps of complete, valid results, withholds
on a top timestamp tie, and intentionally does not have an independent
checkpoint manifest. The ordinary query goes through unchanged stock search;
it returns the compiler note as top hit in all three projects. A
sibling-only term gives zero hits in the target projects. This is normal
project-scoped retrieval for an authorized fixture admin, not a role or
authorization matrix. The two present cases are reversals of one deliberately
ambiguous fixture, not independent estimates of effect size.

This shows a difference against a **top-one consumption policy**, not a failure
of the engine to retrieve the latest result or an improvement over a stock
agent. A small freshness-aware stock consumer already matches exact lookup when
the current result appears in these search candidates; the missing-head behavior
comes from the prior convention to refuse without a known designated page. The
lookup demonstrates persistence of the designated version on this server after
a controlled process restart, not that its writer was entitled to attest test
results, that the code/test provenance is current, or that a saved result is
authorized to trigger an action. Exact page GET can return expired pages; this
fixture uses no TTL. No branch binding, permission revocation, untrusted same-
project updates, rules source, task/runtime integration, automatic action,
production rollout or performance gain has been validated.

## Same-project, three-arm native comparison

```sh
python3 -B evals/task_continuity/native_task_selection.py --binary /path/to/stock/ai-memory
```

Each fixture has synthetic task A and task B under the same project and
fixture actor. A controlled writer records the native task-page version ID
before stopping the first process. The second process reads the exact path
and the actual native search ranks. Both search arms consume the same top
five page bodies, with the same 1024-byte cap on each final selected record.
The exact arm requires the fixture's expected ID and explicit task/build.
Tied newest timestamps yield no suggestion. The harness records evidence
eligibility separately from a decisive suggestion; neither grants permission
to act. Returned suggestions are data, never executed.

| Case | Freshness top five | Task/build top five | Exact path |
| --- | --- | --- | --- |
| B has a newer pass, A has current fail | B pass | A fail | A fail |
| A's checkpoint belongs to the wrong build | B pass | Withhold | Withhold |
| A head missing, only old-build evidence | B pass | Withhold | Withhold |
| A head missing, old evidence has same build | B pass | Old A pass (false-ready) | Withhold |
| Current A fail outside top five | B pass | Withhold | A fail |

In the last fixture stock ranked A's current page eighth; this demonstrates
evidence availability, not a better choice from an identical rank window.
Ordinary compiler lookup retained its expected stock top hit in every
scenario. The number of API reads and UTF-8 page-body bytes are diagnostic:
they exclude search response and headers, so they are neither wire costs nor
full prompt budgets. The JSON retains actual ranking and evidence/decision
per arm for reruns.

These are engineered examples on authorized loopback, not a held-out agent
success estimate. The fixture's expected version is not real publisher
authority, test-input verification, expiry, permission-revocation coverage
or protection after a subsequent concurrent update. This slice does not
exercise an unsuperseded historical decision or authoritative rules. No
runtime/default change.

### Checkpoint writer authorization and version attribution

Run with a trusted local binary from the repository root:

```sh
python3 -B evals/task_continuity/native_checkpoint_writer.py --binary /absolute/path/to/ai-memory
```

The loopback smoke issues separate fixture API keys in a disposable
database, then uses the normal MCP path against one restricted project. Both
users read the same initial checkpoint. A read-only grant cannot write, while
a write grant advances the checkpoint exactly once. After the operator
downgrades the writer to read-only, a new client context using that user's
existing key can still read but cannot write. After process restart the reader
sees the exact accepted revision, stored page history names the authenticated
writer and links to the prior version, and a same-path sibling remains
unchanged. The eval uses isolated HOME, no embedding provider, and a
one-time random bootstrap password omitted on restart. It prints no keys.

Project write authority and revision attribution do not prove that the
writer executed a test or that the record matches a current task/build/test
attempt. No runtime defaults or authorization logic change. This is not a
two-device sync test or production rollout gate on its own.
