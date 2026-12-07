#!/usr/bin/env bash
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
fixture="$(mktemp -d)"
trap 'rm -rf "$fixture"' EXIT
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1
export REPO_DIR="$fixture/mirror" DATA_SRC="$fixture/source" CFG_SRC="$fixture/config"
export LOG_DIR="$fixture/logs" TARBALL_DIR="$fixture/backups"
export PATH="$fixture/bin:$PATH" SNAPSHOT_CALLS="$fixture/calls"

mkdir -p "$fixture/bin" "$DATA_SRC/wiki" "$CFG_SRC"
git init -q --bare "$fixture/remote"
git init -q -b main "$REPO_DIR"
git -C "$REPO_DIR" config user.name 'Snapshot test'
git -C "$REPO_DIR" config user.email 'snapshot@example.invalid'
git -C "$REPO_DIR" commit -qm initial --allow-empty
git -C "$REPO_DIR" remote add origin "$fixture/remote"
git -C "$REPO_DIR" push -q origin main
initial="$(git -C "$REPO_DIR" rev-parse HEAD)"
printf 'A page to back up\n' > "$DATA_SRC/wiki/page.md"

cat > "$fixture/remote/hooks/pre-receive" <<'EOF'
#!/bin/sh
exit 1
EOF
cat > "$fixture/bin/ai-memory" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
expected_data_src="${SNAPSHOT_EXPECT_DATA_SRC:-$DATA_SRC}"
[[ "$1" = --data-dir && "$2" = "$expected_data_src" && "$3" = backup && "$4" = --to ]]
printf 'backup\n' >> "$SNAPSHOT_CALLS"
printf 'test archive\n' > "$5"
EOF
chmod +x "$fixture/remote/hooks/pre-receive" "$fixture/bin/ai-memory"

first_status=0
AI_MEMORY_DATA_DIR="$fixture/ignored-source" \
    bash "$root/docs/examples/backup/ai-memory-snapshot.sh" || first_status=$?
local_head="$(git -C "$REPO_DIR" rev-parse HEAD)"
test "$first_status" -ne 0
test "$local_head" != "$initial"
test "$(git -C "$fixture/remote" rev-parse refs/heads/main)" = "$initial"
first_backups=0
if [[ -f "$SNAPSHOT_CALLS" ]]; then
    first_backups="$(wc -l < "$SNAPSHOT_CALLS")"
fi

rm "$fixture/remote/hooks/pre-receive"
bash "$root/docs/examples/backup/ai-memory-snapshot.sh"
remote_head="$(git -C "$fixture/remote" rev-parse refs/heads/main)"
printf 'First run status: %s; backups on first run: %s\n' "$first_status" "$first_backups"
printf 'Local snapshot: %s; remote after retry: %s\n' "$local_head" "$remote_head"
test "$first_backups" -eq 1
test "$remote_head" = "$local_head"
test "$(git -C "$REPO_DIR" rev-parse HEAD)" = "$local_head"
test "$(wc -l < "$SNAPSHOT_CALLS")" -eq 2

# A native install can keep its configuration entirely in DATA_SRC. A missing
# default external directory should leave the previous external mirror alone.
default_config_home="$fixture/default-home"
mkdir -p "$default_config_home" "$REPO_DIR/config"
printf '# Configuration stored with the data directory\n' > "$DATA_SRC/config.toml"
printf '# Previously mirrored external configuration\n' > "$REPO_DIR/config/previous.toml"
git -C "$REPO_DIR" add config/previous.toml
git -C "$REPO_DIR" commit -qm 'Mirror separate configuration'
git -C "$REPO_DIR" push -q origin main
if ! env -u CFG_SRC HOME="$default_config_home" bash "$root/docs/examples/backup/ai-memory-snapshot.sh"; then
    echo 'Snapshot failed without a default external configuration directory' >&2
    exit 1
fi
test "$(wc -l < "$SNAPSHOT_CALLS")" -eq 3
test -f "$REPO_DIR/config/previous.toml"
cmp "$DATA_SRC/config.toml" "$REPO_DIR/data/config.toml"

# Once the default directory exists, it is still mirrored with --delete.
mkdir -p "$default_config_home/.config/ai-memory"
printf '# Current external configuration\n' > "$default_config_home/.config/ai-memory/current.toml"
env -u CFG_SRC HOME="$default_config_home" bash "$root/docs/examples/backup/ai-memory-snapshot.sh"
test "$(wc -l < "$SNAPSHOT_CALLS")" -eq 4
test ! -e "$REPO_DIR/config/previous.toml"
cmp "$default_config_home/.config/ai-memory/current.toml" "$REPO_DIR/config/current.toml"

# A typo in an explicit override should still cause the scheduled job to fail.
override_status=0
CFG_SRC="$fixture/absent-override" bash "$root/docs/examples/backup/ai-memory-snapshot.sh" || override_status=$?
test "$override_status" -ne 0
test "$(wc -l < "$SNAPSHOT_CALLS")" -eq 4
test -f "$REPO_DIR/config/current.toml"

# The server's configured data directory is also the snapshot source when
# DATA_SRC is unset. Resolve relative source paths from the starting directory.
configured_data_src="$fixture/native data"
mkdir -p "$configured_data_src/wiki"
printf 'A page in the configured data directory\n' > "$configured_data_src/wiki/configured.md"
(
    cd "$fixture"
    env -u DATA_SRC AI_MEMORY_DATA_DIR='native data' SNAPSHOT_EXPECT_DATA_SRC="$configured_data_src" \
        bash "$root/docs/examples/backup/ai-memory-snapshot.sh"
)
test "$(wc -l < "$SNAPSHOT_CALLS")" -eq 5
cmp "$configured_data_src/wiki/configured.md" "$REPO_DIR/data/wiki/configured.md"
git --git-dir="$fixture/remote" cat-file -e 'refs/heads/main:data/wiki/configured.md'

# The snapshot and log paths share the invocation directory even though Git
# runs in the mirror checkout. Rotation should also use those same paths.
mkdir -p "$fixture/relative tarballs" "$fixture/relative logs"
old_tarball="$fixture/relative tarballs/ai-memory-2000-01-01.tar.gz"
old_log="$fixture/relative logs/ai-memory-snapshot_20000101-000000.log"
touch -t 200001010000 "$old_tarball" "$old_log"
(
    cd "$fixture"
    TARBALL_DIR='relative tarballs' LOG_DIR='relative logs' \
        TARBALL_RETENTION_DAYS=1 LOG_RETENTION_DAYS=1 \
        bash "$root/docs/examples/backup/ai-memory-snapshot.sh"
)
test "$(wc -l < "$SNAPSHOT_CALLS")" -eq 6
test "$(find "$fixture/relative tarballs" -maxdepth 1 -name 'ai-memory-*.tar.gz' -type f | wc -l)" -eq 1
test ! -e "$old_tarball"
test ! -e "$old_log"
test ! -e "$REPO_DIR/relative tarballs"
test ! -e "$REPO_DIR/relative logs"
