# Phase 5 design: evidence before reflection

**Status:** Design only. No provider, Hindsight adapter, prompt, schedule,
automatic publication, memory rewrite, or data migration was added.
Phase 5 is not implemented or runtime-validated by this document.

## Reuse what is already present

| Native mechanism | Reuse | Do not infer |
| --- | --- | --- |
| [Trust class](../../crates/ai-memory-core/src/trust.rs) and [non-escalating compilation](../design-memory-poisoning-provenance.md) | Preserve ingress trust and propagate the least privileged source class through rewrites. Reuse the existing guardrails around `_rules/`. | `operator_authored` means origin, not correctness, promotion approval, or corroboration. |
| [Page evidence and source observations](../../crates/ai-memory-core/src/page.rs) | Keep claim provenance separate from retrieval signals. `page_sources` records compile ancestry per page version; `page_evidence` collects source categories including feedback and reconsolidation. | Neither a citation ID nor an evidence count proves that a source is visible, survives, independently supports a claim, or contradicts it. |
| [Provenance reader](../../crates/ai-memory-store/src/provenance.rs) and [lint](../../crates/ai-memory-consolidate/src/lint.rs) | Reuse existing versioned ancestry, active explicit contradiction links, code staleness and ungrounded-source signals. Similarity can suggest what a reviewer should inspect. | Legacy or manual pages without recorded ancestry are **unknown**, not supported by default. Similarity is not evidence of contradiction, and absence of an edge is not proof of consistency. |
| Scoped [briefing and feedback](../frontend-api.md) | Briefing returns references for navigation. Reuse existing feedback as a reason to re-review a specific version. | The settled list includes candidates even with zero evidence; rank, usage or feedback does not grant authority or change evidence status. |

There is no small safe proxy for all of those controls. The compiled-source
reader resolves a current path and may retain IDs for pruned or moved
observations. The contradiction query is a lint helper: it does not independently
authorize the target page for an interactive caller. Exposing those results
directly as a client-side evidence decision would blur both version identity
and disclosure boundaries.

## Proposed first integration: on-demand, read-only review receipt

Start with a deterministic preview for an **existing project and immutable
page version**, not a new candidate engine. Return a small receipt with the
candidate reference, one of the statuses below, counts only for sources the
caller is authorized to examine, and a reason code. No source bodies or
unavailable identifiers by default. The route, if implemented, should use
the same existing-project read guard and private/no-store policy as
briefing. It must neither create scopes nor disclose that a particular
hidden source, project, or contradiction exists.

1. **Admit only authorized, current scope.** Recheck the page version and
   caller visibility of every surviving source at evaluation time. Do not
   grant observation visibility merely because the destination page is shared.
   A source that moved, expired, was pruned, or cannot be inspected contributes
   no positive evidence. Treat legacy missing provenance as unknown, not as zero
   contradictions. Fail closed on ambiguous page-version identity or policy
   errors.
2. **Distinguish independent roots from repeated evidence.** Group by the
   underlying observation/material, not by the number of agents, feedback
   votes, retries, or reconsolidation runs. Two summaries of the same tool
   response are one source. In an initial synthetic implementation, unresolved
   root identity cannot satisfy a multiple-source requirement. Keep the
   comparison rule explicit: duplicate identity, common derivation, and
   recognizable same-origin evidence collapse; remaining roots are candidates
   for reviewer-confirmed independence, not inferred independent automatically.
3. **Separate conflict from confidence.** A visible active typed conflict
   yields `review_conflict` even if many roots support the candidate. A missing
   or unverifiable source yields `needs_evidence`; similarity-only hints can
   request review but never add an authoritative edge. Treat inaccessible
   information as a generic inability to complete assessment, without
   revealing its existence or details.
4. **No promotion in the preview.** `ready_for_review` means sources are
   available for an authorized human reviewer to check the specific claim;
   it is not an approval. A later, separate opt-in promotion should check the
   exact evaluated version and policy again, require a recorded reviewer
   decision, and use the existing conditional wiki writer and audit trail.
   A candidate, model, repeated source, or hidden link cannot authorize
   promotion, elevated trust, edits to rules, or external calls.

## Synthetic acceptance cases before a pilot

| Input | Required outcome |
| --- | --- |
| Several agents rephrase one captured tool result; one adds supportive feedback | One identifiable root at most; no claim auto-promotion or trust escalation. |
| Two distinct readable roots, no known active conflict | Ready for human review only; no write and no provider call. |
| Strong evidence and a visible active typed contradiction | `review_conflict`; page and relationship unchanged. |
| A similar but unrelated page, with no typed contradiction | At most an advisory hint; no contradiction edge or rejection solely from similarity. |
| An inaccessible or cross-project source, a moved source, or a pruned source | No positive corroboration, no source body or inaccessible identifier, and no distinction between unavailable reasons for an unprivileged caller. |
| An old untracked page or candidate superseded since review | Missing evidence or stale version; no write, and re-evaluate a newly named current version. |
| Actor loses source access between preview and proposed review | Recheck access and evidence on the later request; previous receipt grants nothing. |
| No configuration change, network denied, providers absent | Existing behavior unchanged; deterministic preview requires no provider or outbound network. |

Use isolated fixtures with at least two identities and a sibling project,
including a source that moves or is pruned and enough duplicates to catch
double counting. Then compare independent reviewer agreement, unsupported
claim rate, contradiction accuracy and cross-scope disclosure, reporting
denominators and disagreement cases. Keep the existing reflection provider
and its routing untouched. Any separate Hindsight comparison would need an
authorized destination, approved fixture data, a no-write setup, and its own
evaluation scope. Do not start it from this plan.

Rollback is leaving the optional preview uninvoked or reverting its future
feature commit. Legacy decisions, production data and rule files are not
modified by this design.
