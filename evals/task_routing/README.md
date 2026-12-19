# Task-aware routing: development evidence, not a rollout

This directory evaluates a prototype using caller-authorized candidate lists.
No code here changes the AI-Memory server, OMP, retention or runtime defaults.
Use one authoritative workspace/project scope; use work type as a ranking
signal, not an authorization boundary. A coding task should retain applicable
non-code rules, verified decisions and relevant evidence, not simply drop
everything without a code tag.

## Reproduce the first comparison

From the repository root, use a trusted, pinned stock binary built from
`c2ed139818fa0dc63c36636896f8e2d8ab5027f6`:

```sh
python3 -B -m unittest discover -s evals/task_routing -q
python3 -B -m evals.task_routing.compare
python3 -B -m evals.task_routing.native_orders --binary /path/to/ai-memory > /tmp/native-orders.json
python3 -B -m evals.task_routing.compare --orders /tmp/native-orders.json --gate
```

The final command must exit 1 for these pinned initial cases and strict
policy. The capture script seeds isolated synthetic cases and uses verified
local loopback native retrieval. Only target records are seeded; this is
offline replay of native order, not a production or security test, not a
comparison of two native runtime builds, and not a holdout. The generated
report distinguishes scope+relevance, scope+relevance+freshness, and routing.

The frozen fixture has six routine and three long-task cases. Replaying
old native order and comparing against the freshness-aware baseline:

| Stratum | Macro recall, baseline → routing | MRR, baseline → routing | Missing rule count, baseline → routing |
| --- | --- | --- | --- |
| Routine | 1.000 → 0.000 | 0.917 → 0.000 | 0 → 6 |
| Long | 1.000 → 0.333 | 0.833 → 0.333 | 0 → 1 |

The strict route rejected seven cases with applicable but unverified rules.
It removed undesirable results, but withholding useful evidence was a
regression. Decline rollout and do not infer an improvement from lower
output count. Fixture SHA-256 is
`f2afc6376fce342ffcd48e825dbeda461b54dddee60d30531625c1f3e6578077`;
native-order map SHA-256 is
`07639315cac4cdfd8356882742bfb9ec1c1c7e9d91ca9f7b03339bec05a3329d`.

## Next hypothesis

Handle missing authority without making retrieval unusable: distinguish
read-only evidence from permission to proceed with an action. Use trusted
scope, revision and rule inventory, not metadata asserted by retrieved text.
For long tasks, pair this with the
[verified-head continuity prototype](../task_continuity/README.md). A
missing or changed head should prevent resuming from stale checkpoints.

The existing cohort is saturated at baseline Recall@5, so it cannot
demonstrate a positive Recall@5 increase. Keep that failed gate as a
regression test; before tuning, freeze independent tasks where the baseline
misses relevant evidence under realistic page, tool and byte budgets. Compare
without a quality regression or missing applicable rules, while checking
positive gains on held-out long-running tasks. Measure latency, resources,
tokens and end-to-end task success separately in both native builds.

## Read-only inspection follow-up

```sh
python3 -B -m evals.task_routing.compare --orders /tmp/native-orders.json --inspection
```

This leaves the strict mode and its gate unchanged. On the same nine cases,
routine macro recall recovered from 0 to 0.417, while long-task recall
remained 0.333. Both remain below the freshness-aware old-order baseline.
Inspection reports readiness blocked on all nine cases because the test
does not have an authoritative inventory. It omits unresolved rule text.
Readiness is advisory, never permission to take an action. Treat this as
mitigation of a usability failure, not an optimized retrieval result or a
reason to enable the prototype.
