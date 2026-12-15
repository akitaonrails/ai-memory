#!/usr/bin/env bash
# Fail unless every sha256sums line of each generated PKGBUILD holds real
# hashes.
#
# The release workflow's `aur` job rewrites the templates' `('SKIP')`
# placeholders with `sed`. A reformatted template makes that `sed` a silent
# no-op, and makepkg then installs the tarball without verifying it. Run
# this on the rewritten files before publishing.
#
# Only sha256sums lines are inspected: the source PKGBUILD also exports
# TAILWIND_SKIP, which a plain grep for SKIP would match.

set -euo pipefail

if [ "$#" -eq 0 ]; then
  echo "usage: $0 PKGBUILD..." >&2
  exit 64
fi

status=0
for pkgbuild in "$@"; do
  lines="$(grep -E '^sha256sums(_[A-Za-z0-9_]+)?=' "$pkgbuild" || true)"
  if [ -z "$lines" ]; then
    echo "refusing to publish ${pkgbuild}: no sha256sums line" >&2
    status=1
    continue
  fi
  while IFS= read -r line; do
    if ! printf '%s\n' "$line" | grep -Eq "^sha256sums(_[A-Za-z0-9_]+)?=\('[0-9a-f]{64}'( '[0-9a-f]{64}')*\)$"; then
      echo "refusing to publish ${pkgbuild}: not a verified hash: ${line}" >&2
      status=1
    fi
  done <<<"$lines"
done
exit "$status"
