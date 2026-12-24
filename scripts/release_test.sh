#!/usr/bin/env bash
# Fixture tests for scripts/release.sh: tag/Cargo/lock/changelog sync.
# Runs in a throwaway two-crate workspace; never touches the real tree.
set -uo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
TMP="$(mktemp -d "${TMPDIR:-/tmp}/gry-release-test.XXXXXX")"
trap 'rm -rf "$TMP"' EXIT
FAILURES=0

pass() { printf 'ok - %s\n' "$1"; }
fail() { printf 'FAIL - %s\n' "$1" >&2; FAILURES=$((FAILURES + 1)); }

expect_ok() {
  local label="$1"; shift
  if "$@" >"$TMP/out" 2>&1; then pass "$label"; else
    fail "$label"; sed 's/^/    /' "$TMP/out" >&2
  fi
}

expect_fail() {
  local label="$1"; shift
  if "$@" >"$TMP/out" 2>&1; then fail "$label (unexpectedly succeeded)"; else
    pass "$label"
  fi
}

make_fixture() {
  local dir="$1" version="$2"
  mkdir -p "$dir/scripts" "$dir/crates/gry-core/src" "$dir/crates/gry-cli/src"
  cp "$REPO_ROOT/scripts/release.sh" "$dir/scripts/release.sh"
  chmod +x "$dir/scripts/release.sh"

  cat > "$dir/Cargo.toml" <<EOF
[workspace]
resolver = "2"
members = [
  "crates/gry-core",
  "crates/gry-cli",
]

[workspace.package]
edition = "2021"
rust-version = "1.85"
version = "$version"
license = "Apache-2.0"
authors = ["PizenLabs"]
repository = "https://github.com/PizenLabs/gry"

[workspace.dependencies]
gry-core = { version = "$version", path = "crates/gry-core" }
EOF

  cat > "$dir/crates/gry-core/Cargo.toml" <<'EOF'
[package]
name = "gry-core"
version.workspace = true
edition.workspace = true
rust-version.workspace = true
license.workspace = true
authors.workspace = true
repository.workspace = true
EOF
  printf '' > "$dir/crates/gry-core/src/lib.rs"

  cat > "$dir/crates/gry-cli/Cargo.toml" <<'EOF'
[package]
name = "gry"
version.workspace = true
edition.workspace = true
rust-version.workspace = true
license.workspace = true
authors.workspace = true
repository.workspace = true

[[bin]]
name = "gry"
path = "src/main.rs"

[dependencies]
gry-core.workspace = true
EOF
  printf 'fn main() {}\n' > "$dir/crates/gry-cli/src/main.rs"

  cat > "$dir/CHANGELOG.md" <<EOF
# Changelog

## Unreleased

### Added

- Unreleased change.

## $version — 2026-01-01

### Added

- Fixture release.
EOF
  (cd "$dir" && cargo generate-lockfile --offline >/dev/null 2>&1) \
    || (cd "$dir" && cargo generate-lockfile >/dev/null 2>&1)
}

A="$TMP/a"
make_fixture "$A" 0.1.0
R="$A/scripts/release.sh"

expect_ok "check passes on synced fixture (no tag)" "$R" check
expect_ok "check passes with bare version" "$R" check 0.1.0
expect_ok "check passes with v-prefixed tag" "$R" check v0.1.0
expect_fail "check fails on tag mismatch" "$R" check v9.9.9
expect_fail "check fails on malformed tag" "$R" check v1.2
expect_fail "check fails on non-version tag" "$R" check vfoo

expect_ok "notes prints the changelog section" bash -c "\"$R\" notes v0.1.0 | grep -q 'Fixture release.'"

# Internal dependency drift.
B="$TMP/b"; make_fixture "$B" 0.1.0
sed -i.bak 's/gry-core = { version = "0.1.0"/gry-core = { version = "0.0.1"/' "$B/Cargo.toml"
expect_fail "check fails when an internal gry-* dependency drifts" "$B/scripts/release.sh" check

# Cargo.lock drift (workspace bumped by hand, lock left behind).
C="$TMP/c"; make_fixture "$C" 0.1.0
sed -i.bak 's/^version = "0.1.0"$/version = "0.2.0"/' "$C/Cargo.toml"
# Only the workspace.package version (first match) was rewritten above by
# sed on every line; restore the internal dep so the lock is the sole drift.
sed -i.bak 's/gry-core = { version = "0.2.0"/gry-core = { version = "0.1.0"/' "$C/Cargo.toml"
printf '\n## 0.2.0 — 2026-01-02\n\n- Drift fixture.\n' >> "$C/CHANGELOG.md"
expect_fail "check fails when Cargo.lock drifts from the workspace" "$C/scripts/release.sh" check

# Missing changelog section.
D="$TMP/d"; make_fixture "$D" 0.1.0
sed -i.bak 's/^## 0.1.0/## 0.0.9/' "$D/CHANGELOG.md"
expect_fail "check fails when the changelog section is missing" "$D/scripts/release.sh" check

# Pinned crate version instead of inheriting the workspace version.
E="$TMP/e"; make_fixture "$E" 0.1.0
sed -i.bak 's/^version.workspace = true$/version = "0.1.0"/' "$E/crates/gry-core/Cargo.toml"
expect_fail "check fails when a crate pins its own version" "$E/scripts/release.sh" check

# Empty / TODO notes are not release-ready.
F="$TMP/f"; make_fixture "$F" 0.1.0
expect_fail "notes fails for a missing version section" "$F/scripts/release.sh" notes 9.9.9

# Bump: Cargo.toml + lock + changelog all move together.
G="$TMP/g"; make_fixture "$G" 0.1.0
expect_ok "bump 0.2.0 succeeds" "$G/scripts/release.sh" bump 0.2.0
expect_ok "check passes after bump" "$G/scripts/release.sh" check v0.2.0
if grep -q '^version = "0.2.0"$' "$G/Cargo.toml" \
  && grep -q 'gry-core = { version = "0.2.0"' "$G/Cargo.toml" \
  && grep -q '^## 0.2.0 — ' "$G/CHANGELOG.md" \
  && grep -q '^## Unreleased$' "$G/CHANGELOG.md"; then
  pass "bump rewrites workspace, internal deps, and changelog headings"
else
  fail "bump rewrites workspace, internal deps, and changelog headings"
fi
expect_ok "notes after bump contain the former Unreleased entries" \
  bash -c "\"$G/scripts/release.sh\" notes 0.2.0 | grep -q 'Unreleased change.'"
expect_fail "bump rejects a malformed version" "$G/scripts/release.sh" bump 1.2

# Bump with no Unreleased section inserts a TODO skeleton that notes rejects.
H="$TMP/h"; make_fixture "$H" 0.1.0
sed -i.bak '/^## Unreleased$/,/^## 0.1.0/d' "$H/CHANGELOG.md"
grep -q '^## 0.1.0' "$H/CHANGELOG.md" || sed -i.bak 's/^## Unreleased$/## 0.1.0 — 2026-01-01/' "$H/CHANGELOG.md"
expect_ok "bump without Unreleased succeeds" "$H/scripts/release.sh" bump 0.3.0
expect_fail "notes rejects the TODO skeleton from a bare bump" "$H/scripts/release.sh" notes 0.3.0

# Tag: clean tree, annotated tag, dirty/existing refusals.
I="$TMP/i"; make_fixture "$I" 0.1.0
(
  cd "$I" || exit 1
  git init -q
  git config user.email test@example.com
  git config user.name test
  git add -A && git commit -qm fixture
) >/dev/null 2>&1
expect_ok "tag creates v0.1.0 on a clean synced tree" "$I/scripts/release.sh" tag 0.1.0
if [ "$(git -C "$I" tag --list 'v0.1.0')" = "v0.1.0" ]; then
  pass "annotated tag v0.1.0 exists"
else
  fail "annotated tag v0.1.0 exists"
fi
expect_fail "tag refuses an existing tag" "$I/scripts/release.sh" tag 0.1.0
printf 'dirty\n' >> "$I/CHANGELOG.md"
expect_fail "tag refuses a dirty tree / mismatched version" "$I/scripts/release.sh" tag 0.2.0

if [ "$FAILURES" -ne 0 ]; then
  printf 'release_test: %d failure(s)\n' "$FAILURES" >&2
  exit 1
fi
printf 'release_test: PASS\n'
