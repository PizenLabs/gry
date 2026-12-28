#!/usr/bin/env bash
# Keep the git tag, the Cargo workspace version, and the GitHub release in
# sync. The tag is the release identity: `vX.Y.Z` must name exactly the
# version in Cargo.toml, so a tag pushed against the wrong commit fails in
# seconds instead of producing a release whose binary reports another version.
#
# Usage:
#   scripts/release.sh check [vX.Y.Z|X.Y.Z]  # verify tag == Cargo == lock == changelog
#   scripts/release.sh bump <X.Y.Z>          # set Cargo/lock/changelog to X.Y.Z
#   scripts/release.sh tag [X.Y.Z] [--push]  # annotated git tag for a clean, checked tree
#   scripts/release.sh notes <X.Y.Z>         # print the CHANGELOG section for X.Y.Z
#
# `check` without a version verifies only internal consistency (workspace
# version == internal gry-* dependencies == Cargo.lock == CHANGELOG heading),
# which is what CI runs on every push and pull request. With a version it
# additionally requires an exact match, which is what tag-triggered release
# and publish runs pass.
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."
ROOT="$PWD"

log() { printf 'release: %s\n' "$*"; }
die() { printf 'release: error: %s\n' "$*" >&2; exit 1; }

command -v awk >/dev/null 2>&1 || die "awk is not installed"
command -v grep >/dev/null 2>&1 || die "grep is not installed"

# --- version sources -------------------------------------------------------

# [workspace.package] version in the root Cargo.toml.
workspace_version() {
  awk '
    /^\[workspace\.package\][ \t]*$/ { section = 1; next }
    /^\[/ { section = 0 }
    section && /^version[ \t]*=/ {
      gsub(/"/, "", $3); print $3; exit
    }
  ' "$ROOT/Cargo.toml"
}

# "name version" for every gry-* entry in [workspace.dependencies].
internal_versions() {
  awk '
    /^\[workspace\.dependencies\][ \t]*$/ { section = 1; next }
    /^\[/ { section = 0 }
    section && /^gry-[a-z-]+[ \t]*=/ {
      name = $1
      line = $0
      i = index(line, "version")
      rest = substr(line, i)
      q1 = index(rest, "\"")
      rest = substr(rest, q1 + 1)
      q2 = index(rest, "\"")
      print name, substr(rest, 1, q2 - 1)
    }
  ' "$ROOT/Cargo.toml"
}

# "name version" for every gry/gry-* package in Cargo.lock.
lock_versions() {
  awk '
    /^\[\[package\]\]/ { name = "" }
    /^name[ \t]*=/ {
      gsub(/"/, "", $3); name = $3
    }
    /^version[ \t]*=/ {
      if (name == "gry" || name ~ /^gry-/) { v = $3; gsub(/"/, "", v); print name, v }
    }
  ' "$ROOT/Cargo.lock"
}

# Strip a leading "v" and require semver shape (X.Y.Z with optional
# prerelease/build suffix). Prints the bare version.
normalize_version() {
  local v="${1:-}"
  v="${v#v}"
  if ! printf '%s' "$v" | grep -Eq '^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-([0-9A-Za-z.-]+))?(\+([0-9A-Za-z.-]+))?$'; then
    die "invalid version '${1:-}': expected X.Y.Z or vX.Y.Z"
  fi
  printf '%s' "$v"
}

# Regex-escaped bare version, for matching CHANGELOG headings.
version_re() {
  printf '%s' "$1" | sed 's/\./\\./g'
}

changelog_has() {
  local re
  re="$(version_re "$1")"
  grep -Eq "^## \[?v?${re}\]?([^0-9A-Za-z.+_-]|$)" "$ROOT/CHANGELOG.md"
}

# --- check -----------------------------------------------------------------

check_crates_inherit() {
  local manifest
  for manifest in "$ROOT"/crates/*/Cargo.toml; do
    [ -f "$manifest" ] || continue
    if awk '
      /^\[package\][ \t]*$/ { section = 1; next }
      /^\[/ { section = 0 }
      section && /^version[ \t]*=/ && $0 !~ /version\.workspace[ \t]*=[ \t]*true/ { bad = 1 }
      END { exit bad }
    ' "$manifest"; then
      :
    else
      die "$manifest pins its own version; use version.workspace = true so the tag stays the single source"
    fi
  done
}

check_internal() {
  local expected="$1" name version seen="" failures=0

  [ -n "$expected" ] || die "could not read the workspace version from Cargo.toml ([workspace.package])"
  grep -Eq '^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-([0-9A-Za-z.-]+))?(\+([0-9A-Za-z.-]+))?$' <<<"$expected" \
    || die "workspace version '$expected' in Cargo.toml is not a valid X.Y.Z version"

  while read -r name version; do
    [ -n "$name" ] || continue
    seen="$seen $name"
    if [ "$version" != "$expected" ]; then
      printf 'release: error: [workspace.dependencies] %s requires version "%s", workspace is "%s"\n' "$name" "$version" "$expected" >&2
      failures=1
    fi
  done <<EOF
$(internal_versions)
EOF
  [ -n "$seen" ] || die "no gry-* entries found in [workspace.dependencies] of Cargo.toml"

  while read -r name version; do
    [ -n "$name" ] || continue
    if [ "$version" != "$expected" ]; then
      printf 'release: error: Cargo.lock pins %s %s, workspace is %s (run: cargo update --workspace)\n' "$name" "$version" "$expected" >&2
      failures=1
    fi
  done <<EOF
$(lock_versions)
EOF

  check_crates_inherit

  if ! changelog_has "$expected"; then
    printf 'release: error: CHANGELOG.md has no "## %s" section\n' "$expected" >&2
    failures=1
  fi

  [ "$failures" -eq 0 ] || die "Cargo.toml, Cargo.lock and CHANGELOG.md are out of sync at version $expected (see scripts/release.sh bump)"
}

cmd_check() {
  local ws tag=""
  ws="$(workspace_version)"
  check_internal "$ws"
  if [ "$#" -gt 0 ]; then
    tag="$(normalize_version "$1")"
    if [ "$tag" != "$ws" ]; then
      die "tag v$tag does not match workspace version v$ws in Cargo.toml; refusing to release"
    fi
    log "ok: tag v$tag == Cargo workspace version == Cargo.lock == CHANGELOG"
  else
    log "ok: Cargo workspace version v$ws == internal dependencies == Cargo.lock == CHANGELOG"
  fi
}

# --- notes -----------------------------------------------------------------

cmd_notes() {
  [ "$#" -eq 1 ] || die "usage: scripts/release.sh notes <X.Y.Z>"
  local version re body
  version="$(normalize_version "$1")"
  re="$(version_re "$version")"
  changelog_has "$version" || die "CHANGELOG.md has no \"## $version\" section to use as release notes"

  body="$(awk -v re="$re" '
    $0 ~ ("^## \\[?v?" re "\\]?([^0-9A-Za-z.+_-]|$)") { in_section = 1; next }
    in_section && /^## / { exit }
    in_section { print }
  ' "$ROOT/CHANGELOG.md")"

  # Trim leading/trailing blank lines (awk only: BSD/GNU sed differ here).
  body="$(printf '%s\n' "$body" | awk '
    { lines[++n] = $0 }
    END {
      s = 1; while (s <= n && lines[s] ~ /^[ \t]*$/) s++
      e = n; while (e >= s && lines[e] ~ /^[ \t]*$/) e--
      for (i = s; i <= e; i++) print lines[i]
    }')"
  [ -n "$(printf '%s' "$body" | tr -d '[:space:]')" ] \
    || die "CHANGELOG section for $version is empty; add release notes before tagging"
  if printf '%s\n' "$body" | grep -Eq '^[[:space:]]*[-*][[:space:]]*TODO\b'; then
    die "CHANGELOG section for $version still contains a TODO placeholder; describe the changes before tagging"
  fi
  printf '%s\n' "$body"
}

# --- bump ------------------------------------------------------------------

bump_changelog() {
  local version="$1" date eof_tmp
  date="$(date +%Y-%m-%d)"
  eof_tmp="$(mktemp "${TMPDIR:-/tmp}/gry-changelog.XXXXXX")"
  # shellcheck disable=SC2064
  trap "rm -f '$eof_tmp'" EXIT

  if grep -Eq '^## Unreleased([[:space:]]|$)' "$ROOT/CHANGELOG.md"; then
    # Rename Unreleased to this release and open a fresh Unreleased above it.
    awk -v version="$version" -v date="$date" '
      /^## Unreleased([[:space:]]|$)/ && !done {
        print "## Unreleased"
        print ""
        print "## " version " — " date
        done = 1
        next
      }
      { print }
    ' "$ROOT/CHANGELOG.md" > "$eof_tmp"
  elif changelog_has "$version"; then
    log "CHANGELOG.md already has a ## $version section; leaving it unchanged"
    return 0
  else
    # Insert the new section before the first existing "## " heading.
    awk -v version="$version" -v date="$date" '
      /^## / && !done {
        print "## " version " — " date
        print ""
        print "### Added"
        print ""
        print "- TODO: describe the changes in this release"
        print ""
        done = 1
      }
      { print }
      END {
        if (!done) {
          print ""
          print "## " version " — " date
          print ""
          print "### Added"
          print ""
          print "- TODO: describe the changes in this release"
        }
      }
    ' "$ROOT/CHANGELOG.md" > "$eof_tmp"
  fi
  cat "$eof_tmp" > "$ROOT/CHANGELOG.md"
}

cmd_bump() {
  [ "$#" -eq 1 ] || die "usage: scripts/release.sh bump <X.Y.Z>"
  local version
  version="$(normalize_version "$1")"
  command -v cargo >/dev/null 2>&1 || die "cargo is not installed (needed to refresh Cargo.lock)"
  command -v perl >/dev/null 2>&1 || die "perl is not installed (needed for in-place Cargo.toml edits)"

  NEWVER="$version" perl -i -pe '
    BEGIN { $new = $ENV{NEWVER} }
    if (/^\[workspace\.package\][ \t]*$/) { $ws = 1; $dep = 0 }
    elsif (/^\[workspace\.dependencies\][ \t]*$/) { $dep = 1; $ws = 0 }
    elsif (/^\[/) { $ws = 0; $dep = 0 }
    if ($ws && s/^version[ \t]*=[ \t]*"[^"]*"/version = "$new"/) { }
    elsif ($dep && /^gry-[a-z-]+[ \t]*=/ && s/(version[ \t]*=[ \t]*")[^"]*"/${1}$new"/) { }
  ' "$ROOT/Cargo.toml"

  bump_changelog "$version"

  (cd "$ROOT" && { cargo update --workspace --offline 2>/dev/null || cargo update --workspace; })

  cmd_check "$version"
  log "bumped workspace to $version; review the diff, commit, then: scripts/release.sh tag $version --push"
}

# --- tag -------------------------------------------------------------------

cmd_tag() {
  local version="" push=0 arg
  for arg in "$@"; do
    case "$arg" in
      --push) push=1 ;;
      -h|--help) die "usage: scripts/release.sh tag [X.Y.Z] [--push]" ;;
      -*) die "unknown option '$arg'; usage: scripts/release.sh tag [X.Y.Z] [--push]" ;;
      *) [ -z "$version" ] || die "unexpected extra argument '$arg'"; version="$arg" ;;
    esac
  done
  if [ -z "$version" ]; then
    version="$(workspace_version)"
  fi
  version="$(normalize_version "$version")"

  command -v git >/dev/null 2>&1 || die "git is not installed"
  git -C "$ROOT" rev-parse --git-dir >/dev/null 2>&1 || die "not a git checkout: $ROOT"

  cmd_check "$version"
  cmd_notes "$version" >/dev/null

  local dirty
  dirty="$(git -C "$ROOT" status --porcelain)"
  [ -z "$dirty" ] || die "working tree is not clean; commit or stash these changes first:
$dirty"

  if git -C "$ROOT" rev-parse "refs/tags/v$version" >/dev/null 2>&1; then
    die "tag v$version already exists locally"
  fi
  if [ "$push" -eq 1 ] && git -C "$ROOT" ls-remote --tags origin "refs/tags/v$version" | grep -q .; then
    die "tag v$version already exists on origin"
  fi

  git -C "$ROOT" tag -a "v$version" -m "gry v$version"
  log "created tag v$version (matches Cargo workspace version $version)"
  if [ "$push" -eq 1 ]; then
    git -C "$ROOT" push origin "v$version"
    log "pushed v$version; the release workflow will verify the tag, publish the GitHub release, and publish the crates to crates.io"
  else
    log "push it with: git push origin v$version"
  fi
}

# --- dispatch ----------------------------------------------------------------

usage() {
  sed -n '2,17p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
}

[ "$#" -ge 1 ] || { usage >&2; exit 2; }
subcommand="$1"; shift
case "$subcommand" in
  check) cmd_check "$@" ;;
  bump) cmd_bump "$@" ;;
  notes) cmd_notes "$@" ;;
  tag) cmd_tag "$@" ;;
  -h|--help|help) usage ;;
  *) printf 'release: error: unknown subcommand %s\n' "$subcommand" >&2; usage >&2; exit 2 ;;
esac
