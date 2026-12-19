# Lifecycle recall development fixture

This is eval-only: no runtime filter, grant change, action, schema, provider,
retention policy, or integration. It tests a minimal current-evidence view,
not a reflection engine or a new search index.

The same ranked window feeds all three comparisons. The raw stock window
is scored as-is, with no lifecycle filtering or rank changes. A deliberately simple
freshness-only **top-one** control picks the newest fixture publication; its
comparison illustrates the failure to distinguish new from effective, not a
native stock default or a matched-cardinality quality win. The view keeps all
known effective evidence and visible conflicts inside that same window. It does
not grant permission or invent evidence beyond the cutoff. The existing
longitudinal scorer counts supporting roots, active conflicts, and stale records
for each output shape, so numbers with different cardinality are diagnostic.
Duplicate hits cannot buy more rank slots.

- The older still-effective decision and its verifying source remain evidence.
- A more recently published, superseded decision stays in the index/history
  but is excluded from the current-evidence view. No record is deleted.
- A tagged disagreement yields `review_conflict`: retain it for review, do
  not settle or promote a claim. With no visible conflict the status is only
  `evidence_only`, not proof of agreement. With no remaining evidence it is
  `insufficient_evidence`.
- Lifecycle and conflict inputs are authored *synthetic ground truth*, kept
  outside indexed content. A native search hit does not establish those
  facts, the source's authority, current caller grants, or absence of
  contradictions the search missed. The native check is a single disposable
  fixture, not held-out retrieval quality or an authorization matrix.

From repository root:

```sh
python3 -B -m unittest discover -s evals/lifecycle_recall -v

# With a trusted stock Harmer executable at the checkout's pinned build:
AI_MEMORY_NATIVE_RESTART_BINARY=/absolute/path/to/ai-memory \
  python3 -B -m unittest discover -s evals/lifecycle_recall -v
python3 -B evals/lifecycle_recall/lifecycle.py --binary /absolute/path/to/ai-memory
```

The optional smoke seeds one isolated, authenticated loopback synthetic
corpus using the existing evaluator, records native ranks plus a routine and
sibling-only control, then compares the seeded page bodies and version IDs
before/after lookup. The integration test requires both independent support
roots to appear in the current view. That check does not make claims about telemetry, caches,
or other internal side effects. The fixture logical dates are not measured
server timestamps. With no native binary, five offline tests run and the
native test is explicitly skipped.
