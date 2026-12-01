#!/usr/bin/env bash
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$repo_root"

usage() {
  echo "usage: check-migrations-immutable.sh [--allow-missing-base] [base-ref]" >&2
  exit 2
}

allow_missing_base=0
base_ref=""
base_set=0
while [ "$#" -gt 0 ]; do
  case "$1" in
    --allow-missing-base)
      allow_missing_base=1
      shift
      ;;
    -*)
      usage
      ;;
    *)
      if [ "$base_set" -eq 1 ] || [ -z "$1" ]; then
        usage
      fi
      base_ref="$1"
      base_set=1
      shift
      ;;
  esac
done
base_ref="${base_ref:-origin/main}"

if ! git rev-parse --verify --quiet --end-of-options "$base_ref^{commit}" >/dev/null; then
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
