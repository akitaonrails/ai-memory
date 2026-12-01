#!/usr/bin/env bash
# Fail if a change adds or edits entries inside an already-released
# CHANGELOG section.
#
# `bin/release` renames `## [Unreleased]` to `## [X.Y.Z]`. A branch opened
# before that release still carries a CHANGELOG diff anchored at the old
# `[Unreleased]` line numbers, and git merges it into whatever section now
# occupies them — no conflict, no warning. The entry then claims a change
# shipped in a release that did not contain it, and the release that *did*
# ship it lists nothing.
#
# Three times in one week: #491 into [1.32.0], #502 into [1.32.2], #517 into
# [1.33.0]. Each found by hand, twice only because an unrelated merge
# conflict forced someone to look at the file.
#
# Usage: check-changelog-frozen.sh [--allow-missing-base] [base-ref]
#        (default: origin/main)
#
# Rejects a released section (in CHANGELOG.md or docs/changelog/) whose text
# differs from the base branch's copy of that version, a compare link that
# changed, and a released section that disappeared. Deliberate historical
# corrections on the default branch are unaffected: this asks what a branch
# changes relative to the base, not what the file looks like versus a tag.

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$REPO_ROOT"

ALLOW_MISSING_BASE=0
if [ "${1:-}" = "--allow-missing-base" ]; then
    ALLOW_MISSING_BASE=1
    shift
fi

BASE_REF="${1:-origin/main}"
if ! git rev-parse --verify --quiet "$BASE_REF^{commit}" >/dev/null; then
    if [ "$ALLOW_MISSING_BASE" -eq 1 ]; then
        echo "check-changelog-frozen: base ref '$BASE_REF' not found; skipping (--allow-missing-base)."
        exit 0
    fi
    echo "check-changelog-frozen: base ref '$BASE_REF' not found. Fetch it (git fetch <remote> <branch>) or pass --allow-missing-base to skip deliberately." >&2
    exit 1
fi

# Compare each released section against the base branch's copy of the same
# version, rather than diffing line ranges since the merge base: the range form
# fired falsely on any branch that merged the base after a release. Sections are
# matched by version across CHANGELOG.md and the per-major archive under
# docs/changelog/, so moving a finished major line there is not an edit. A
# branch that predates the base's newest release is stale, not a rewrite, and
# is skipped.
exec python3 "$REPO_ROOT/scripts/changelog_sections.py" frozen "$BASE_REF" --root "$REPO_ROOT"
