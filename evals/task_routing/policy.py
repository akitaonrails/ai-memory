"""Experimental selection over *already caller-authorized*, native-ranked hits.

This is not an authorization layer. Scope, kind, verification, applicability,
recency and relevance come from trusted upstream metadata, never document text.
Historical mode returns evidence for historical use only, not current facts.
Relevance is a runtime signal supplied by the caller, not evaluation labels.
Verification attests to provenance, not observed behavior or passing tests.
"""
from dataclasses import dataclass
from typing import Iterable


@dataclass(frozen=True)
class Candidate:
    id: str
    workspace: str
    project: str
    kind: str
    relevance: bool
    verified: bool = False
    superseded: bool = False
    applies_to: tuple[str, ...] = ()
    recent: bool = False


_PREFERRED = {
    "coding": ("code", "test"),
    "research": ("research",),
    "operations": ("operations",),
    "mixed": (),
}
_KINDS = {"rule", "decision", "code", "test", "research", "operations", "note"}


def select(
    candidates: Iterable[Candidate],
    *,
    workspace: str,
    project: str,
    task: str,
    limit: int = 5,
    current_facts: bool = True,
) -> tuple[Candidate, ...]:
    """Return required rules, one recent relevant decision, then ranked evidence.

    First occurrence determines native rank for identical duplicates. Conflicting
    metadata for one scoped identity makes that identity unusable; if it could
    be a required rule, fail rather than quietly dropping the rule.
    In mixed mode retain native order for unpinned evidence. In typed modes,
    relevant preferred kinds go first; other relevant kinds can fill open slots.
    An applicable rule with unverified provenance raises ValueError. This can
    only check supplied rules, so neither success nor emptiness attests to rule
    coverage. When no compatible current evidence remains, abstain from factual
    claims; rule-only or empty output does not establish the requested facts.
    """
    if task not in _PREFERRED:
        raise ValueError("unsupported explicit task kind")
    if not (workspace and project):
        raise ValueError("an exact workspace and project are required")
    if type(limit) is not int or limit < 0:
        raise ValueError("limit must be a nonnegative integer")

    applicable_kinds = {"all", task}
    if task == "mixed":
        applicable_kinds.update(_PREFERRED)

    def required(hit: Candidate) -> bool:
        return (hit.kind == "rule" and not hit.superseded
                and not applicable_kinds.isdisjoint(hit.applies_to))

    by_id: dict[str, Candidate] = {}
    conflicts: set[str] = set()
    for hit in candidates:
        if hit.workspace != workspace or hit.project != project or not hit.id:
            continue
        prior = by_id.setdefault(hit.id, hit)
        if hit != prior:
            if required(hit) or required(prior):
                raise ValueError("conflicting metadata for a required rule")
            conflicts.add(hit.id)

    eligible = [hit for hit in by_id.values()
                if hit.id not in conflicts and hit.kind in _KINDS]
    rules = [hit for hit in eligible if required(hit)]
    if any(not hit.verified for hit in rules):
        raise ValueError("unverified provenance for an applicable rule")
    if len(rules) > limit:
        raise ValueError("limit cannot hold every applicable rule")
    evidence = [
        hit for hit in eligible
        if hit.kind != "rule" and hit.relevance
        and (not current_facts or (hit.verified and not hit.superseded))
    ]
    decision = next((hit for hit in evidence
                     if hit.kind == "decision" and hit.recent
                     and hit.verified and not hit.superseded), None)
    preferred = _PREFERRED[task]
    free_slots = limit - len(rules)
    if free_slots <= 1 and any(hit.kind in preferred and hit.verified
                               and not hit.superseded for hit in evidence):
        decision = None
    remaining = [hit for hit in evidence if hit != decision]
    ranked = (rules + ([decision] if decision is not None else [])
              + [hit for hit in remaining if hit.kind in preferred]
              + [hit for hit in remaining if hit.kind not in preferred])
    return tuple(ranked[:limit])


@dataclass(frozen=True)
class Inspection:
    """Read-only evidence and advisory context readiness, not authorization."""

    evidence: tuple[Candidate, ...]
    unresolved_rules: tuple[tuple[str, str], ...]
    inventory_known: bool
    can_act: bool


def inspect_context(
    candidates: Iterable[Candidate],
    *,
    workspace: str,
    project: str,
    task: str,
    limit: int = 5,
    authoritative_rule_ids: Iterable[str] | None = None,
) -> Inspection:
    """Keep verified ordinary evidence available when rule readiness is unknown.

    IDs in the optional inventory must come from the trusted, authorized,
    complete rule inventory for this exact scope and task, not from retrieval
    hits themselves. An explicit empty inventory asserts there are no required
    rules; None asserts nothing. An unready result never supplies rule bodies
    or authorizes action. Even a ready result is not permission to act.
    """
    if task not in _PREFERRED:
        raise ValueError("unsupported explicit task kind")
    if not (workspace and project):
        raise ValueError("an exact workspace and project are required")
    if type(limit) is not int or limit < 0:
        raise ValueError("limit must be a nonnegative integer")
    if isinstance(authoritative_rule_ids, (str, bytes)):
        raise ValueError("inventory must be an iterable of individual IDs")
    expected = None if authoritative_rule_ids is None else set(authoritative_rule_ids)
    if expected is not None and any(not isinstance(id, str) or not id for id in expected):
        raise ValueError("inventory must contain nonempty IDs")

    applicable_kinds = {"all", task}
    if task == "mixed":
        applicable_kinds.update(_PREFERRED)

    by_id: dict[str, Candidate] = {}
    rule_ids: set[str] = set()
    conflicts: set[str] = set()
    for hit in candidates:
        if hit.workspace != workspace or hit.project != project or not hit.id:
            continue
        if hit.kind == "rule" and not applicable_kinds.isdisjoint(hit.applies_to):
            rule_ids.add(hit.id)
        if by_id.setdefault(hit.id, hit) != hit:
            conflicts.add(hit.id)

    unresolved: list[tuple[str, str]] = []
    rules: list[Candidate] = []
    for id in sorted(rule_ids | (expected or set())):
        hit = by_id.get(id)
        if id in conflicts:
            status = "conflicting"
        elif hit is None or id not in rule_ids:
            status = "missing"
        elif hit.superseded:
            status = "superseded"
        elif not hit.verified:
            status = "unverified"
        elif expected is not None and id not in expected:
            status = "not_in_inventory"
        else:
            rules.append(hit)
            continue
        unresolved.append((id, status))
    if len(rules) > limit:
        unresolved.extend((hit.id, "over_budget") for hit in rules)

    ordinary = [hit for hit in by_id.values()
                if hit.id not in conflicts and hit.id not in (expected or set())
                and hit.kind in _KINDS and hit.kind != "rule" and hit.relevance
                and hit.verified and not hit.superseded]
    inventory_known = expected is not None
    rules_ready = inventory_known and not unresolved
    pinned = [hit for hit in by_id.values() if hit.id in rule_ids] if rules_ready else []
    evidence = tuple((pinned + ordinary)[:limit])
    return Inspection(evidence, tuple(unresolved), inventory_known,
                      rules_ready and len(evidence) > len(pinned))
