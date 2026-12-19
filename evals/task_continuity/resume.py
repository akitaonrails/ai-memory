"""Offline task-resume policy; inputs are trusted caller-side records, not raw notes."""

from dataclasses import asdict, dataclass
from hashlib import sha256
import json
from itertools import pairwise


@dataclass(frozen=True)
class TaskKey:
    owner: str
    scope: str
    task: str


@dataclass(frozen=True)
class NextStep:
    revision: int
    description: str


@dataclass(frozen=True)
class Snapshot:
    revision: int
    prior: int | None
    build_version: str
    unresolved: tuple[str, ...]
    step: NextStep


@dataclass(frozen=True)
class Record:
    key: TaskKey
    received: int
    # Set by trusted ingestion; content cannot self-attest.
    verified: bool
    snapshot: Snapshot


@dataclass(frozen=True)
class ExpectedHead:
    key: TaskKey
    revision: int
    token: str


def head_token(key: TaskKey, snapshot: Snapshot) -> str:
    """Content identity, not authentication; the authority computes this at commit."""
    payload = json.dumps(
        ["offline-task-head-v1", asdict(key), asdict(snapshot)],
        sort_keys=True, separators=(",", ":"), ensure_ascii=True,
    )
    return sha256(payload.encode("ascii")).hexdigest()


@dataclass(frozen=True)
class Resume:
    status: str
    snapshot: Snapshot | None
    next_step: str


def review(reason: str) -> Resume:
    return Resume("human_review", None, reason)


def propose(
    key: TaskKey, records: list[Record], *, expected: ExpectedHead | None = None,
) -> Resume:
    """Propose one text-only next step, or fail closed pending human review."""
    if not all(f.strip() for f in (key.owner, key.scope, key.task)):
        return review("Supply explicit owner, scope and task IDs.")
    if (
        expected is None or expected.key != key
        or type(expected.revision) is not int or expected.revision < 1
        or type(expected.token) is not str or len(expected.token) != 64
        or any(char not in "0123456789abcdef" for char in expected.token)
    ):
        return review("Obtain the authoritative head for this exact task.")
    by_revision: dict[int, Snapshot] = {}
    for record in records:
        if record.key != key or record.verified is not True:
            continue
        snap = record.snapshot
        if (
            type(snap.revision) is not int or snap.revision < 1
            or (snap.prior is not None and type(snap.prior) is not int)
            or not snap.build_version.strip()
            or type(snap.step.revision) is not int
            or snap.step.revision != snap.revision
            or not snap.step.description.strip()
            or any(not flag.strip() for flag in snap.unresolved)
        ):
            return review("Review an invalid verified checkpoint.")
        if by_revision.setdefault(snap.revision, snap) != snap:
            return review("Reconcile conflicting verified snapshots for this task.")
    chain = [by_revision[rev] for rev in sorted(by_revision)]
    if not chain:
        return review("Provide a verified checkpoint for this task.")
    if chain[0].revision != 1 or chain[0].prior is not None or any(
        right.prior != left.revision or right.revision != left.revision + 1
        for left, right in pairwise(chain)
    ):
        return review("Verify the complete checkpoint revision chain for this task.")
    head = chain[-1]
    if head.revision != expected.revision:
        return review("Reconcile retained history with the authoritative head revision.")
    if head_token(key, head) != expected.token:
        return review("Reconcile the retained checkpoint with the authoritative head content.")
    return Resume("proposed", head, head.step.description)


def naive_latest(key: TaskKey, records: list[Record]) -> Resume:
    """Scope-aware comparator: copy the most recently received snapshot."""
    latest = max((rec for rec in records if rec.key == key),
                 key=lambda rec: rec.received, default=None)
    if latest is None:
        return review("No checkpoint found.")
    return Resume("proposed", latest.snapshot, latest.snapshot.step.description)
