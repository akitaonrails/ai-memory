#!/usr/bin/env bash
# The released-section and migration gates must fail closed when their base
# ref cannot be resolved. Before this test, a shallow clone, a renamed base
# branch or a local run without the remote-tracking ref printed "skipping"
# and exited 0, so the gate checked nothing while looking green. The
# deliberate fork case is served by --allow-missing-base.
set -euo pipefail

REPO_ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
WORK=$(mktemp -d "${TMPDIR:-/tmp}/ai-memory-gates.XXXXXX")
trap 'rm -rf "$WORK"' EXIT

export GIT_AUTHOR_NAME=gate GIT_AUTHOR_EMAIL=gate@example.test \
    GIT_COMMITTER_NAME=gate GIT_COMMITTER_EMAIL=gate@example.test

git init -q -b main "$WORK/repo"
cd "$WORK/repo"
mkdir -p scripts crates/ai-memory-store/migrations
cp "$REPO_ROOT/scripts/check-changelog-frozen.sh" \
    "$REPO_ROOT/scripts/check-migrations-immutable.sh" scripts/
cp "$REPO_ROOT/scripts/changelog_sections.py" scripts/
printf '# Changelog\n\n## [Unreleased]\n\n## [1.0.0] - 2026-01-01\n\n### Fixed\n\n- first.\n' >CHANGELOG.md
printf 'CREATE TABLE t(x);\n' >crates/ai-memory-store/migrations/V1__t.sql
git add -A
git commit -qm base
git update-ref refs/remotes/origin/main HEAD

fail() {
    echo "FAIL: $*" >&2
    exit 1
}

# 1. A missing base ref is a failure, not a silent pass.
git update-ref -d refs/remotes/origin/main
bash scripts/check-changelog-frozen.sh origin/main >/dev/null 2>&1 &&
    fail "the frozen gate passed without a base ref"
bash scripts/check-migrations-immutable.sh origin/main >/dev/null 2>&1 &&
    fail "the migration gate passed without a base ref"

# 2. The explicit opt-out still serves a fork or a shallow clone.
bash scripts/check-changelog-frozen.sh --allow-missing-base origin/main >/dev/null ||
    fail "the frozen gate refused its documented opt-out"
bash scripts/check-migrations-immutable.sh --allow-missing-base origin/main >/dev/null ||
    fail "the migration gate refused its documented opt-out"

# 3. With the base present, an unchanged tree passes and a real edit fails.
git update-ref refs/remotes/origin/main HEAD
bash scripts/check-changelog-frozen.sh origin/main >/dev/null ||
    fail "the frozen gate refused an unchanged changelog"
bash scripts/check-migrations-immutable.sh origin/main >/dev/null ||
    fail "the migration gate refused an unchanged migration"

git checkout -q -b work
python3 - <<'PY'
import pathlib

path = pathlib.Path("CHANGELOG.md")
path.write_text(path.read_text(encoding="utf-8").replace("- first.", "- first, rewritten."), encoding="utf-8")
PY
printf 'CREATE TABLE t2(x);\n' >>crates/ai-memory-store/migrations/V1__t.sql
git add -A
git commit -qm change
bash scripts/check-changelog-frozen.sh origin/main >/dev/null 2>&1 &&
    fail "the frozen gate accepted an edited released section"
bash scripts/check-migrations-immutable.sh origin/main >/dev/null 2>&1 &&
    fail "the migration gate accepted an edited shipped migration"

echo "frozen gates: ok"