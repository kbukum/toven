PACKAGE_VERSION := $(shell sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)

# Git hooks export variables that point every git command at the hook's
# repository, so no recipe, nor any test it runs, may inherit them.
unexport GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_OBJECT_DIRECTORY GIT_ALTERNATE_OBJECT_DIRECTORIES GIT_COMMON_DIR GIT_GRAFT_FILE GIT_SHALLOW_FILE GIT_IMPLICIT_WORK_TREE GIT_PREFIX

# nextest profile (see .config/nextest.toml). Local runs use `default`
# (fail-fast, no retries); CI overrides this to `ci` (retries + slow-timeout for
# the real-subprocess integration tests) by exporting NEXTEST_PROFILE=ci. The
# value is read by nextest itself, so it flows through the `toven`-driven test
# gate unchanged.
export NEXTEST_PROFILE ?= default

# Dogfood: the mapped task, coverage, affected, and release gates run through the
# freshly built `toven` binary. CI-strength flags (`-D warnings`, `--all-targets`,
# `--release`, `--no-deps`) are supplied at the gate as passthrough after `--`,
# spliced verbatim at each task's `{args}` — the emitted task table stays minimal
# and gate strength lives with the gate, not the config. Override to an installed
# binary for speed with `make TOVEN=toven check`.
TOVEN ?= cargo run --quiet --locked -p toven --

.PHONY: check doctor fmt fmt-check lint test test-nextest doctest structure doc docs-serve docs-build deny audit coverage affected repo-checks hooks mutants smoke smoke-repo benchmark golden bless verify-release-platform release-dry-run release-plan act-ci check-static

# Canonical local/CI gate for the virtual workspace. Every non-exempt gate
# resolves through Toven (see docs/self-hosting.md); `fmt-check` (a single fast
# workspace rustfmt pass) and `repo-checks` (pre-commit, which pins its own
# tools) are the documented native exceptions.
check: check-static audit repo-checks test

# The Rust gates except the advisory audit and the nextest/doctest suite. CI runs
# this per toolchain while the other jobs run `audit`, `repo-checks`, and the
# sharded nextest suite (`cargo nextest ... --partition`).
check-static: fmt-check lint structure doc deny release-dry-run

# Repository hygiene: secrets, workflows, shell, Markdown, links, and the agent
# guard, run by the same pinned pre-commit hooks as `make hooks` installs.
repo-checks:
	SKIP=cargo-fmt pre-commit run --all-files --show-diff-on-failure
	pre-commit run --all-files --hook-stage manual gitleaks-history

# Install the git hooks (commit: fast checks and staged secret scan; push:
# history scan, lint, structure, deny, audit, tests).
hooks:
	pre-commit install --install-hooks

# RustSec advisory audit through Toven's `vuln` task; policy in .cargo/audit.toml.
audit:
	$(TOVEN) run vuln

# Whole-graph tool audit: report every tool the resolved task graph needs and
# fail closed if any is missing (never installs). This is the single source of
# truth CI provisions against — it spans the full declared surface (cargo,
# ast-grep, mdbook), not just the `check` subset, so it is a standalone gate
# rather than a `check` prerequisite that would over-demand tools `check` never
# runs (e.g. mdbook for docs-build).
doctor:
	$(TOVEN) doctor --ensure

# rustfmt is intentionally native: `make check` gates the whole workspace in a
# single fast rustfmt pass; the per-module `format`/`format-check` tasks remain
# available through `toven`.
fmt:
	cargo fmt --all

fmt-check:
	cargo fmt --all --check

# Toven-driven clippy. The passthrough carries the CI-strength target/feature
# selection and the `-- -D warnings` deny level that the emitted `lint` task argv
# deliberately does not encode.
lint:
	$(TOVEN) lint -- --all-targets --all-features -- -D warnings

# Tests run via the Toven `test` task (nextest, fast, globally parallel). nextest
# does not execute doctests, so they run separately through the Toven-driven
# `doctest` task (the `toven-rust` adapter default) rather than a native recipe.
test: test-nextest doctest

test-nextest:
	$(TOVEN) test -- --all-targets --all-features

# Toven-driven doctests. The `doctest` task is a `toven-rust` adapter default
# (`cargo test --doc`) reusing the Test kind; the passthrough carries the same
# CI-strength feature selection as the nextest gate.
doctest:
	$(TOVEN) run doctest -- --all-features

# Toven-driven declare-only aggregator guard (ast-grep). The command-ecosystem
# `structure` task owns the argv; its toolchain probe (or `make doctor`) covers
# the tool-presence check that the native `command -v` guard used to do.
structure:
	$(TOVEN) run structure

# Toven-driven rustdoc. RUSTDOCFLAGS supplies the deny-warnings gate and the
# passthrough supplies `--all-features` (gate rustdoc across every feature); the
# `doc` task already documents only the local crates (`--no-deps` is the
# baked-in default), so it is not repeated here.
doc:
	RUSTDOCFLAGS="-D warnings" $(TOVEN) doc -- --all-features

docs-serve:
	@command -v mdbook >/dev/null 2>&1 || { echo "docs-serve: mdbook not found — install with 'cargo install mdbook --locked'"; exit 1; }
	@command -v mdbook-mermaid >/dev/null 2>&1 || { echo "docs-serve: mdbook-mermaid not found — install with 'cargo install mdbook-mermaid --locked'"; exit 1; }
	mdbook serve docs --open

# Toven-driven documentation build (mdbook). The command-ecosystem `docs-build`
# task owns the argv; its per-task toolchain probe (or `make doctor`) covers the
# mdbook/mdbook-mermaid presence check the native `command -v` guards did.
docs-build:
	$(TOVEN) run docs-build

# Scenario-driven golden matrix: every `scenario.yaml` under
# `apps/toven/tests/golden/` is one reported case (zero per-case code; see
# docs/testing.md). The matrix also runs inside the canonical gate — `make
# check` → `test` → nextest `--all-targets` picks up the `golden` harness — so
# this target is the focused inner loop.
golden:
	cargo nextest run --profile $(NEXTEST_PROFILE) --locked -p toven --test golden

# Regenerate goldens from live output (RSKIT_BLESS=1), then run the matrix in
# check mode to prove the regenerated tree is clean and deterministic.
bless:
	RSKIT_BLESS=1 cargo nextest run --profile $(NEXTEST_PROFILE) --locked -p toven --test golden
	$(MAKE) golden

# Representative release go/no-go: the release engine and fixture matrix, then
# the Rust + Go CLI release scenarios. Each run uses `--no-tests=fail`, so a
# renamed scenario that leaves the filter matching nothing fails instead of
# passing green, and TOVEN_GOLDEN_REQUIRE_TOOLS=1 fails a scenario skipped for a
# missing toolchain. Not part of `check`: the same tests already run in `test`.
RELEASE_SCENARIOS ?= publish-train/release-
verify-release-platform:
	cargo nextest run --profile $(NEXTEST_PROFILE) --locked --no-tests=fail -p toven-release -p toven-ports -E 'package(toven-release) | binary(release_fixture_matrix)'
	TOVEN_GOLDEN_REQUIRE_TOOLS=1 cargo nextest run --profile $(NEXTEST_PROFILE) --locked --no-tests=fail -p toven --test golden -E 'test(~$(RELEASE_SCENARIOS))'

# Toven-driven cargo-deny gate. The repo-declared rust `deny` task
# (`[ecosystems.rust.tasks.deny]`) owns the argv; `deny.toml` is one of its
# shared inputs so a policy edit re-runs the gate.
deny:
	$(TOVEN) run deny

# Toven owns coverage aggregation and gates the emitted profiles against the
# `[ecosystems.rust.coverage]` thresholds (line 80 / function 80 in toven.toml).
coverage:
	$(TOVEN) coverage

# Affected-only planning: exercise Toven's change-based module selection against
# the configured base ref without running anything.
affected:
	$(TOVEN) affected test

# In-tree app smoke: drive the freshly-built app binaries over the committed
# fixtures via the `apps/*/tests` integration tests — `toven-rs` runs a full
# PLAN+APPLY, the umbrella `toven` a read-only PLAN cut, `toven-js` offline
# discovery and graph, and `toven-go` the real driver handshake
# (`federation_smoke`). The same tests run under `make test`.
# Offline.
smoke:
	cargo nextest run --profile $(NEXTEST_PROFILE) -p toven -p toven-rs -p toven-go-app -p toven-js-app -E 'binary(/smoke$$/)'

# Binary smoke over an arbitrary real repository: drive the umbrella `toven`
# binary through `modules` + a PLAN cut (read-only, no APPLY). The repo must
# carry its own toven.toml. Example: make smoke-repo REPO=./rskit TASK=test
smoke-repo:
	./scripts/smoke-repo.sh "$(REPO)" "$(TASK)"

# Release-readiness benchmark: compare Toven orchestration against the native
# commands it runs, using the installed `toven` binary. Performance claims
# require this evidence. Example: make benchmark CASE=bench/cases/rskit.sh
benchmark:
	./scripts/benchmark.sh "$(CASE)"

# Every crate is currently an unpublished, path-dependent library, so there is
# nothing to publish yet. Validate workspace metadata and a Toven-driven release
# build instead.
release-dry-run:
	cargo metadata --format-version 1 --no-deps >/dev/null
	$(TOVEN) build -- --release --all-features

# Mutation-free release preview: the version cascade, readiness preflight, SBOM,
# and dependency graphs Toven would produce. Read-only, safe to run anywhere.
release-plan:
	$(TOVEN) release plan
	$(TOVEN) release status
	$(TOVEN) release readiness
	$(TOVEN) release sbom --out-dir target/toven/release/sbom
	$(TOVEN) release depgraphs --out-dir target/toven/release/depgraphs

act-ci:
	act pull_request -W .github/workflows/ci.yml

# Mutation testing for security-relevant modules (scope in .cargo/mutants.toml).
# Slow; not part of `check`. CI runs it weekly and on demand.
mutants:
	cargo mutants --no-shuffle
