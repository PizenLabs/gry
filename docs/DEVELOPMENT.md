# Development and verification

This guide covers building, testing, benchmarking and releasing gry.

## Workspace layout

```
crates/
  gry-core/    domain model, QN, language table, config, MinHash, Nomic vectors
  gry-store/   SQLite schema, CRUD, FTS, traversal, coverage/traces/ADR, artifact
  gry-parse/   grammars, extraction, docs/config/infra analyzers
  gry-index/   discovery, pipeline, delta indexing, resolution, jobs, watcher
  gry-query/   search, snippets, trace, architecture, Cypher, impact, test impact
  gry-mcp/     JSON-RPC transport, tool schemas, handlers, prompts, rendering
  gry-cli/     package `gry`: the binary and its commands
docs/          architecture, capabilities, benchmarks, this guide
tests/         differential fixture and helper scripts
scripts/       benchmark and one-line installer helpers
third_party/   Nomic vectors, license and attribution
```

## Requirements

- Rust 1.85+ (edition 2021)
- A C toolchain for tree-sitter grammars and bundled SQLite
- Git, for change-impact and history-coupling features
- Optional: `codebase-memory-mcp` (`cbm`) on `PATH` for the differential check

## Build

```bash
cargo build --release
./target/release/gry --version
```

Install the published release from crates.io:

```bash
cargo install gry --locked
```

Or install the current checkout:

```bash
cargo install --path crates/gry-cli
```

Development builds use `opt-level = 1` for the workspace and `opt-level = 2` for dependencies.

## Test suite

```bash
cargo test --workspace
```

Current result: **186 tests pass across 10 test binaries plus doc-tests** (`cargo test --workspace`, 2026-10-27).

| Area | Coverage |
|---|---|
| `gry-core` | QN, language detection, configuration, MinHash, Nomic vectors, settings |
| `gry-store` | schema/publication, search, traversal, ADR/traces, artifact |
| `gry-parse` | grammar registry, extraction (Rust/Python/JS/C), docs, config, infra, lexical fallback |
| `gry-index` | full/delta indexing, deletion, artifact round-trip, cross-repo linking, Git-history coupling, failed/cancelled generation preservation, incremental-vs-clean consistency (Rust and C, late imports/config/docs) |
| `gry-query` | search/snippets/outlines, Cypher (including snapshot cursors), trace, schema, coverage, compare, architecture, ADR, traces, bounded context, scout/auditor, lifecycle hooks |
| `gry-mcp` | all 18 tools, prompts, profiles, errors, context budgets |
| `gry` | index/search/search-code/status/config/delete/context/hook, doctor, compact `--json`, memory budget, generic tool, stdio server, install/uninstall, async, test-impact select/publish |

Test counts by crate: core 23, store 9, parse 40, index 11 unit + 14 integration, query 58 unit +
5 integration, mcp 11 unit + 2 contract, cli 13.

## Verification checklist

Run the complete local verification set before a release:

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings   # when available
cargo test --workspace
cargo build --release --bin gry
./target/release/gry --version
./target/release/gry doctor --json
tests/differential.sh                                    # optional
```

The checklist covers:

1. **Unit tests** for QN, language detection, tokenization, MinHash, AST profile, Cypher
   expressions, policy rules, config edits and output budgeting.
2. **Integration tests** with real SQLite and temporary repositories: full/incremental index, graph
   semantics, search, snippets, traversal, coverage, traces, ADR, artifact round-trip.
3. **Regression tests** for every defect fixed and every accepted limit.
4. **Incremental consistency**: add/edit/delete/rename sequences compared with a clean full rebuild.
5. **MCP contract tests**: initialize, tools/list, each tool success and representative failures,
   prompts, JSON-RPC errors, pagination, cancellation, context budgets and unknown-project errors.
6. **CLI tests**: first-class commands, generic tool invocation, install/uninstall, async jobs.
7. **Context and hooks**: target resolution, deduplication, provenance, hard budget/truncation,
   stale/timeout/not-indexed contracts, scout/auditor output, hook cache invalidation and recursion
   guard.
8. **Infrastructure integrity**: Compose/Kubernetes/Terraform extraction, cross-file resolution,
   malformed-manifest isolation, and incremental-versus-clean graph equivalence.
9. **Clean build/install**: release build from a clean checkout, `--version`, index a fixture, serve
   MCP, and run with no network access at runtime.
10. **Scope audit**: no viewer/browser UI dependency or asset in the binary.

## Manual end-to-end smoke

```bash
export GRY_CACHE_DIR=/tmp/gry-smoke
gry index /path/to/repo --name smoke
gry status smoke --diagnostics summary
gry doctor
gry search smoke handler --label Function
gry query smoke "MATCH (f:Function)-[:CALLS]->(g) RETURN f.name, g.name LIMIT 10"
gry cli get_architecture --project smoke --aspect overview
printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"tools/list"}' | gry serve
# edit one file, then (unchanged files must not be parsed):
gry index /path/to/repo --name smoke
```

## Benchmarks

See [BENCHMARKS.md](BENCHMARKS.md) for the measured environment, workloads, commands and results.
Re-run with `/usr/bin/time -l` on macOS or `/usr/bin/time -v` on Linux and record the same fields.
`scripts/benchmark.sh` reproduces the full/unchanged and query portions.

## Differential check

`tests/differential.sh` indexes a Rust fixture with gry and with `codebase-memory-mcp` 0.11.0,
normalizes the project prefix, and compares code nodes and `CALLS` edges. It is an optional
compatibility check for the shared graph contract, not an acceptance requirement.

```bash
tests/differential.sh
# or:
CBM_BIN=/path/to/cbm tests/differential.sh
```

Expected output:

```
differential: nodes common=23 gry_only=0 cbm_only=0
differential: CALLS common=3 gry_only=1 cbm_only=0
differential: PASS (code symbols preserved)
```

The one extra `CALLS` edge is the test-body call (`test_parse → Engine.parse`), which the reference
records as `USAGE`. gry also emits `TESTS` from it; this is intentional for test impact.

The check is skipped with a clear message when the reference binary is not installed.

## Release process

The git tag is the release identity: `vX.Y.Z` must match the Cargo workspace
version in `Cargo.toml`, every internal `gry-*` dependency version,
`Cargo.lock`, and the `## X.Y.Z` section in `CHANGELOG.md`.
`scripts/release.sh` is the single tool that enforces and produces that sync
(also exposed as `make version-check`, `make bump-version`, and
`make release-tag`):

1. Add entries under `## Unreleased` in `CHANGELOG.md`, then bump the
   version (`make bump-version V=1.1.0`). This rewrites the workspace
   version and internal dependency versions in `Cargo.toml`, refreshes
   `Cargo.lock`, renames `## Unreleased` to `## 1.1.0 — <date>`, and leaves a
   fresh `## Unreleased` section. Commit the result.
2. Run the verification checklist on a clean checkout, including
   `make version-check TAG=v1.1.0`.
3. Confirm `docs/CAPABILITIES.md` still matches the implementation and that every known limit is
   listed.
4. Build with `cargo build --release --bin gry` and record the binary size.
5. Tag the release from the clean, committed tree
   (`make release-tag V=1.1.0`, or `PUSH=1` to push the tag immediately).
   `scripts/release.sh tag` re-runs the sync check, requires non-empty
   CHANGELOG notes for the version, and refuses a dirty tree or an existing
   tag. The [release workflow](../.github/workflows/release.yml) then:

   - fails in its `verify` job, before any build, if the tag does not match
     the Cargo workspace version;
   - builds and attaches:

     - `gry-aarch64-apple-darwin.tar.gz`
     - `gry-x86_64-apple-darwin.tar.gz`
     - `gry-x86_64-unknown-linux-gnu.tar.gz`
     - `gry-aarch64-unknown-linux-gnu.tar.gz`
     - `gry-x86_64-unknown-linux-musl.tar.gz`
     - `gry-aarch64-unknown-linux-musl.tar.gz`
     - `gry-x86_64-pc-windows-gnu.tar.gz`
     - `SHA256SUMS` and `install.sh`

     All targets are cross-compiled on `ubuntu-latest`; no macOS or Windows
     runners are used.

     The attached `install.sh` is served at
     `https://github.com/PizenLabs/gry/releases/latest/download/install.sh` and is the
     canonical one-line install link.

   - creates the GitHub release for the tag with the `## X.Y.Z` section of
     `CHANGELOG.md` (extracted by `scripts/release.sh notes`) as its body.

6. Publish the same version to crates.io automatically from the tagged commit
   via the release workflow's `publish-crates` job (`scripts/publish.sh`; see
   [crates.io publishing](#cratesio-publishing)). It uses the
   `CARGO_REGISTRY_TOKEN` repository secret, re-runs the tag/Cargo sync check
   first, and refuses to upload if the tag does not match the workspace
   version. The job runs only on tag pushes, after the GitHub release is
   created; `workflow_dispatch` never publishes to crates.io.

`gry update` is implemented in `crates/gry-cli/src/update.rs`. It uses the public
GitHub Releases assets (`releases/latest` plus the release redirect, with the public
API as a fallback), verifies the downloaded archive against `SHA256SUMS`, extracts
only the expected binary, and replaces the running executable with an atomic rename
on Unix (rename-aside on Windows). It never contacts a hosted update service and
does not run during indexing, querying, or MCP serving. Package-manager installs are
detected and refused unless `--force` is passed. `--check`, `--version`, `--dry-run`
and `--insecure` cover reporting, pinning, previewing and the explicit opt-out of
checksum verification. `GRY_REPO`, `GRY_RELEASES_URL`, `GRY_UPDATE_API_URL` and
`GRY_VERSION` extend the installer's override environment.

## crates.io publishing

The published packages are `gry-core`, `gry-store`, `gry-parse`, `gry-index`, `gry-query`,
`gry-mcp`, and `gry`. They are released together at the workspace version and must be published in
that dependency order. Repository, readme, keywords, categories, and `rust-version` are
inherited from `[workspace.package]`; each crate adds its own description. A separate `homepage`
is not set because it would duplicate `repository`. Internal dependencies
carry both `path` and `version` in `[workspace.dependencies]`, so Cargo rewrites them to registry
requirements when packaging.

Validate everything locally without uploading:

```bash
make publish-dry-run
```

The dry run validates each package's contents and metadata with `cargo package`. A true
`cargo publish --dry-run` resolves sibling crates from crates.io, so it only succeeds for `gry-core`
before the first publish and for later crates once their dependencies are live.

Publishing happens automatically in the release workflow on a `vX.Y.Z` tag push
(requires the repository secret `CARGO_REGISTRY_TOKEN`). For a local manual
publish (requires a crates.io token in `CARGO_REGISTRY_TOKEN`, or `cargo login`):

```bash
CONFIRM=yes make publish
```

`scripts/publish.sh` publishes each crate with its own `cargo publish -p <crate>` invocation in
dependency order, retries transient failures, and skips versions that are already published. When a
publish fails because a sibling crate is still missing from the registry index, it waits (up to
`WAIT_TIMEOUT` seconds) for that dependency and retries. Do not run a bare `cargo publish` at the
workspace root: Cargo then waits for every uploaded crate to appear in the index with a short
built-in timeout, and a crates.io backlog aborts the remaining crates.
Override the poll interval and retry delay with `PUBLISH_DELAY` (seconds, default 20), the
per-dependency index wait with `WAIT_TIMEOUT` (seconds, default 900), and the attempt count with
`MAX_ATTEMPTS` (default 3). Pass `--no-verify` to skip the per-crate verification build. If a run is
interrupted or times out mid-way, rerun the same command: crates that are already on crates.io are
skipped and the remaining ones continue.

The release workflow publishes crates.io from the tagged commit (step 6 above),
and `scripts/publish.sh` checks the tag against the workspace version before
uploading, so the crates.io version, the Cargo workspace version, and the
GitHub release cannot diverge. A manual `CONFIRM=yes make publish` remains
available for recovery or republishing a missing crate.

Note that crates.io does not allow wildcard (`*`) dependency requirements, which is why the
tree-sitter grammars in `gry-parse` are pinned to resolved versions.

If crates.io accepts an upload but the version never appears in the registry index
(`https://index.crates.io/<ab>/<cd>/<crate>`), dependent crates fail with `no matching package
named ...` or `failed to select a version`. Compare the latest commit time of
[`rust-lang/crates.io-index`](https://github.com/rust-lang/crates.io-index/commits/master); if it
is many minutes old, the index is stalled on crates.io's side, regardless of what
`https://status.crates.io` reports. `scripts/publish.sh` treats "uploaded but not indexed" as a
blocker rather than a success, and `verify_index` fails the run with the missing crate names. Wait
for the index to resume and rerun the same command: versions already accepted by the API are
skipped while missing index entries are waited on, so nothing needs to be republished.

## Documentation conventions

- [README.md](../README.md) is the product front door: what gry is, install, quick start, MCP setup.
- [ARCHITECTURE.md](ARCHITECTURE.md) explains how the system works and its contracts.
- [CAPABILITIES.md](CAPABILITIES.md) is the coverage matrix and the single place for known limits.
- [BENCHMARKS.md](BENCHMARKS.md) is the single place for measured numbers.
- [CONTRIBUTING.md](../CONTRIBUTING.md) is the contributor workflow and pull-request checklist.
- [SECURITY.md](../SECURITY.md) is the vulnerability reporting policy and threat scope.
- [CODE_OF_CONDUCT.md](../CODE_OF_CONDUCT.md) is the community behavior standard.
- This guide is the single place for build, test and release procedure.

When behavior changes, update the capability matrix and the changelog together. Keep measured claims
in `BENCHMARKS.md` and link to them rather than copying numbers into other documents.
