#!/usr/bin/env bash
set -euo pipefail

allow_missing_base=0
if [ "${1:-}" = "--allow-missing-base" ]; then
  allow_missing_base=1
  shift
fi

base_ref=${1:-origin/main}
if ! git rev-parse --verify --quiet "$base_ref^{commit}" >/dev/null; then
  if [ "$allow_missing_base" -eq 1 ]; then
    echo "check-migrations-immutable: base ref '$base_ref' not found; skipping (--allow-missing-base)" >&2
    exit 0
  fi
  echo "check-migrations-immutable: base ref '$base_ref' not found; fetch it (git fetch <remote> <branch>) or pass --allow-missing-base to skip deliberately" >&2
  exit 1
fi

merge_base=$(git merge-base "$base_ref" HEAD)
status=0
while IFS= read -r path; do
  [[ -n "$path" ]] || continue
  if git cat-file -e "$merge_base:$path" 2>/dev/null; then
    echo "existing migration changed: $path" >&2
    status=1
  fi
done < <(
  git diff --name-only "$merge_base"...HEAD -- \
    'crates/ai-memory-store/migrations/V*.sql'
)

if (( status != 0 )); then
  echo "shipped migrations are immutable; add a new Vnn migration instead" >&2
fi
exit "$status"
