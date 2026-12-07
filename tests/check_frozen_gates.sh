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

# Scrub inherited git hook/worktree variables and machine git config so the
# throwaway fixture repo cannot touch the outer repository or inherit GPG
# signing / commit hooks.
git_local_env_vars=$(git rev-parse --local-env-vars 2>/dev/null || true)
unset IFS
for git_local_env_var in $git_local_env_vars; do
    unset "$git_local_env_var"
done
export GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_SYSTEM=/dev/null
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
git commit --no-gpg-sign -qm base
git update-ref refs/remotes/origin/main HEAD

fail() {
    echo "FAIL: $*" >&2
    exit 1
}

expect_exit() {
    local expected="$1" label="$2" rc=0
    shift 2
    "$@" >/dev/null 2>&1 || rc=$?
    if [ "$rc" -ne "$expected" ]; then
        fail "$label (expected exit $expected, got $rc)"
    fi
}

# 1. A missing base ref is a failure, not a silent pass.
git update-ref -d refs/remotes/origin/main
expect_exit 1 "the frozen gate passed without a base ref" \
    bash scripts/check-changelog-frozen.sh origin/main
expect_exit 1 "the migration gate passed without a base ref" \
    bash scripts/check-migrations-immutable.sh origin/main

# 2. The explicit opt-out still serves a fork or a shallow clone (in either arg order).
bash scripts/check-changelog-frozen.sh --allow-missing-base origin/main >/dev/null ||
    fail "the frozen gate refused its documented opt-out"
bash scripts/check-migrations-immutable.sh --allow-missing-base origin/main >/dev/null ||
    fail "the migration gate refused its documented opt-out"
bash scripts/check-changelog-frozen.sh origin/main --allow-missing-base >/dev/null ||
    fail "the frozen gate refused trailing --allow-missing-base"
bash scripts/check-migrations-immutable.sh origin/main --allow-missing-base >/dev/null ||
    fail "the migration gate refused trailing --allow-missing-base"

# 3. Unknown flags and extra positional refs fail with usage exit code 2.
expect_exit 2 "the frozen gate accepted an unknown flag" \
    bash scripts/check-changelog-frozen.sh --allow-missing-bas
expect_exit 2 "the migration gate accepted an unknown flag" \
    bash scripts/check-migrations-immutable.sh --allow-missing-bas
expect_exit 2 "the frozen gate accepted extra positional args" \
    bash scripts/check-changelog-frozen.sh origin/main extra
expect_exit 2 "the migration gate accepted extra positional args" \
    bash scripts/check-migrations-immutable.sh origin/main extra

# 4. With the base present, an unchanged tree passes and a real edit fails,
#    including when invoked from a subdirectory.
git update-ref refs/remotes/origin/main HEAD
bash scripts/check-changelog-frozen.sh origin/main >/dev/null ||
    fail "the frozen gate refused an unchanged changelog"
bash scripts/check-migrations-immutable.sh origin/main >/dev/null ||
    fail "the migration gate refused an unchanged migration"
(cd crates && bash ../scripts/check-migrations-immutable.sh origin/main >/dev/null) ||
    fail "the migration gate refused an unchanged migration from a subdirectory"

git checkout -q -b work
python3 - <<'PY'
import pathlib

path = pathlib.Path("CHANGELOG.md")
path.write_text(path.read_text(encoding="utf-8").replace("- first.", "- first, rewritten."), encoding="utf-8")
PY
printf 'CREATE TABLE t2(x);\n' >>crates/ai-memory-store/migrations/V1__t.sql
git add -A
git commit --no-gpg-sign -qm change
expect_exit 1 "the frozen gate accepted an edited released section" \
    bash scripts/check-changelog-frozen.sh origin/main
expect_exit 1 "the migration gate accepted an edited shipped migration" \
    bash scripts/check-migrations-immutable.sh origin/main
(
    cd crates
    expect_exit 1 "the migration gate accepted an edited shipped migration from a subdirectory" \
        bash ../scripts/check-migrations-immutable.sh origin/main
)

# Both branches below have the pre-release file. Only the second one removed
# a section that was already in its history.
git checkout -q main
git branch before-release
python3 - <<'PY'
from pathlib import Path

changelog = Path("CHANGELOG.md")
changelog.write_text(
    changelog.read_text().replace("## [1.0.0]", "## [1.0.1]\n\n- second.\n\n## [1.0.0]")
)
PY
git commit --no-gpg-sign -qam release
git update-ref refs/remotes/origin/main HEAD
git checkout -q before-release
expect_exit 0 "the frozen gate rejected a branch that predates the latest release" \
    bash scripts/check-changelog-frozen.sh origin/main
git checkout -q main
git show before-release:CHANGELOG.md >CHANGELOG.md
git commit --no-gpg-sign -qam "restore the pre-release changelog"
expect_exit 1 "the frozen gate accepted removal of the latest released section" \
    bash scripts/check-changelog-frozen.sh origin/main

echo "frozen gates: ok"
