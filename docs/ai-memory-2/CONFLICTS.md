# Phase 1 compatibility decisions

## Context budget and slot visibility

The [slot contract](../users.md) and [architecture](../ARCHITECTURE.md)
distinguish what enters model context from what a project member can read.
With `[slots] per_user = true`, automatic session briefs and consolidation
prompts get shared and own slots. Exact wiki access and search stay
project-wide under existing authorization. Do not interpret that flag as a
page-level ACL.

The existing [project briefing JSON](../frontend-api.md) is a browseable
project snapshot; its row limit is not a model-input byte or token budget.
The web host authenticates requests and supplies caller context, and the
route resolves project Read scope. This is distinct from the native
[session brief planner](../design-tiered-session-brief.md), which selects
viewer-visible source pages, weighs rendered UTF-8 bytes, preserves whole
references when possible, and reserves room for its untrusted-text boundary.
Do not feed the raw project snapshot into autonomous model context or
silently change the public snapshot shape to introduce a context budget.

### Checks and acceptance

- [x] Confirm the slot option defaults off and promises injection filtering,
  not project page-access controls.
- [x] Confirm JSON project briefing and budgeted session briefing are
  different contracts. Keep both existing behaviors unchanged.
- [ ] If a new consumer requires agent context, use the existing authorized
  native session brief rather than trimming/relabeling the JSON snapshot.
  An alternate transport needs its own interface decision and tests.
- [ ] Before widening access, verify named/anonymous callers and configured
  versus default slot visibility, stable tie-breaking, complete references
  and the rendered-byte ceiling in the same test. Include a UTF-8 fixture,
  tiny budgets, escaping/untrusted text, project scope, and existing API
  compatibility. Treat token limits as a separate measurement.
