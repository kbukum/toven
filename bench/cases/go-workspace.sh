#!/usr/bin/env bash
# Benchmark case: compare Toven orchestration against native `go test` over a Go
# workspace (`go.work`) that has its own `toven.toml`.
#
# Required: TARGET_REPO, GO_BENCH_LEAF_SOURCE (a source file few modules import),
# and GO_BENCH_SHARED_SOURCE (a source file many modules import), both relative
# to TARGET_REPO. The case runs `git reset --hard` and `git clean` in
# TARGET_REPO, so point it at a disposable clone.
#
# Sourced by scripts/benchmark.sh, which provides $ROOT, $TOVEN_BIN, and the
# per-iteration BENCH_* environment. The case declares the approaches (the
# commands under comparison), the scenarios (repository states), and the hooks
# that reset/mutate the target repo between iterations.
#
# Where the rskit case measures the Rust `Batchable` collapse (one cargo
# invocation cargo parallelizes internally), this case measures the Go
# `PerModule` fan-out: Toven spawns one `go` process per module and parallelizes
# them across its own worker pool. That shape is where global compute-budget
# oversubscription shows up: left unbounded, every spawned `go` defaults its
# `GOMAXPROCS` to the full core count, so parallel modules times per-process
# parallelism approaches cores squared.
#
# `compute_budget = "auto"` (the default) splits a host-sized thread budget
# across the running units and injects each share as `GOMAXPROCS`. The A/B that
# isolates its effect is the default against an explicit opt-out:
#
#   toven_test           default `compute_budget = "auto"` (bounded)
#   toven_test_inherit   `--compute-budget inherit`, unbounded (A/B)
#   toven_test_budget    `--compute-budget <N>`, explicit fixed total budget
#   toven_test_jobs      Toven worker pool narrowed via `--jobs`
#
# The budget is injected as an environment variable, never added to argv.
# Changed-module selection is the global `--base <ref>` baseline; `toven <task>`
# without a baseline plans every module.

CASE_NAME="go-workspace"
: "${TARGET_REPO:?set TARGET_REPO to a disposable clone of a go.work repository with a toven.toml}"
: "${GO_BENCH_LEAF_SOURCE:?set GO_BENCH_LEAF_SOURCE to a .go file few modules import}"
: "${GO_BENCH_SHARED_SOURCE:?set GO_BENCH_SHARED_SOURCE to a .go file many modules import}"
BASE_REF="${BASE_REF:-HEAD}"
OUTPUT_DIR="${OUTPUT_DIR:-$ROOT/bench/out/go-workspace}"
WARMUPS="${WARMUPS:-1}"
ITERATIONS="${ITERATIONS:-3}"
GO_BENCH_SHARED_INPUT="${GO_BENCH_SHARED_INPUT:-go.work}"
GO_BENCH_TOVEN_CONFIG="${GO_BENCH_TOVEN_CONFIG:-toven.toml}"
GO_BENCH_JOBS="${GO_BENCH_JOBS:-4}"
GO_BENCH_BUDGET="${GO_BENCH_BUDGET:-12}"

APPROACHES=(
  go_test_modules
  toven_test
  toven_test_inherit
  toven_test_budget
  toven_test_jobs
  toven_test_changed
)

SCENARIOS=(
  cold
  warm
  leaf_source_change
  shared_dependency_change
  shared_input_change
  toven_config_change
  cache_clean
)

reset_target_repo() {
  git -C "$TARGET_REPO" reset --quiet --hard HEAD
  git -C "$TARGET_REPO" clean --quiet -fd
}

require_target_file() {
  local path="$1"
  if [[ ! -f "$TARGET_REPO/$path" ]]; then
    echo "error: benchmark scenario requires '$TARGET_REPO/$path'" >&2
    exit 2
  fi
}

preflight_case() {
  require_target_file "$GO_BENCH_LEAF_SOURCE"
  require_target_file "$GO_BENCH_SHARED_SOURCE"
  require_target_file "$GO_BENCH_SHARED_INPUT"
  if [[ ! -f "$TARGET_REPO/$GO_BENCH_TOVEN_CONFIG" ]]; then
    echo "error: go-workspace benchmark requires '$TARGET_REPO/$GO_BENCH_TOVEN_CONFIG'" >&2
    echo "hint: run 'toven init' in the target repository first" >&2
    exit 2
  fi
  if ! command -v go >/dev/null 2>&1; then
    echo "error: go-workspace benchmark requires the 'go' toolchain on PATH" >&2
    exit 2
  fi

  # An inherited `GOMAXPROCS` wins over the injected budget share, which would
  # make the `auto` and `inherit` approaches measure the same thing.
  unset GOMAXPROCS
}

append_mutation() {
  local path="$1"
  local comment="#"
  require_target_file "$path"
  # Go source and module files use `//` comments; only the TOML config uses `#`.
  case "$path" in
    *.go | */go.work | go.work | */go.mod | go.mod) comment="//" ;;
    *) comment="#" ;;
  esac
  printf '\n%s toven benchmark mutation: %s %s %s %s\n' \
    "$comment" \
    "$BENCH_SCENARIO" "$BENCH_APPROACH" "$BENCH_PHASE" "$BENCH_ITERATION" \
    >>"$TARGET_REPO/$path"
}

clean_toven_cache() {
  (
    cd "$TARGET_REPO"
    if [[ -f "$GO_BENCH_TOVEN_CONFIG" ]]; then
      "$TOVEN_BIN" cache clean >/dev/null
    else
      rm -rf .toven/cache
    fi
  )
}

# Per-approach Go build cache so the `cold` scenario starts from an empty
# compiler cache.
bench_gocache_dir() {
  printf '%s/gocache/%s/%s' "$BENCH_RUN_DIR" "$BENCH_SCENARIO" "$BENCH_APPROACH"
}

clean_go_cache() {
  rm -rf "$(bench_gocache_dir)"
}

prepare_cold() {
  reset_target_repo
}

before_iteration_cold() {
  reset_target_repo
  clean_toven_cache
  clean_go_cache
}

restore_cold() {
  reset_target_repo
}

prepare_warm() {
  reset_target_repo
}

restore_warm() {
  reset_target_repo
}

prepare_leaf_source_change() {
  reset_target_repo
}

before_iteration_leaf_source_change() {
  reset_target_repo
  append_mutation "$GO_BENCH_LEAF_SOURCE"
}

restore_leaf_source_change() {
  reset_target_repo
}

prepare_shared_dependency_change() {
  reset_target_repo
}

before_iteration_shared_dependency_change() {
  reset_target_repo
  append_mutation "$GO_BENCH_SHARED_SOURCE"
}

restore_shared_dependency_change() {
  reset_target_repo
}

prepare_shared_input_change() {
  reset_target_repo
}

before_iteration_shared_input_change() {
  reset_target_repo
  append_mutation "$GO_BENCH_SHARED_INPUT"
}

restore_shared_input_change() {
  reset_target_repo
}

prepare_toven_config_change() {
  reset_target_repo
  require_target_file "$GO_BENCH_TOVEN_CONFIG"
}

before_iteration_toven_config_change() {
  reset_target_repo
  append_mutation "$GO_BENCH_TOVEN_CONFIG"
}

restore_toven_config_change() {
  reset_target_repo
}

prepare_cache_clean() {
  reset_target_repo
}

before_iteration_cache_clean() {
  reset_target_repo
  clean_toven_cache
}

restore_cache_clean() {
  reset_target_repo
}

# Every module in the workspace's `use` list, so the native baseline tests
# exactly what `toven test` fans out over.
go_workspace_modules() {
  (cd "$TARGET_REPO" && go work edit -json) \
    | sed -n 's/.*"DiskPath": *"\([^"]*\)".*/\1/p'
}

run_go_test_modules() {
  (
    cd "$TARGET_REPO"
    while IFS= read -r module; do
      [[ -n "$module" ]] || continue
      GOCACHE="$(bench_gocache_dir)/go" \
        go -C "$module" test ./...
    done < <(go_workspace_modules)
  )
}

run_toven_test() {
  (
    cd "$TARGET_REPO"
    GOCACHE="$(bench_gocache_dir)/go" \
      "$TOVEN_BIN" test
  )
}

run_toven_test_inherit() {
  (
    cd "$TARGET_REPO"
    GOCACHE="$(bench_gocache_dir)/go" \
      "$TOVEN_BIN" test --compute-budget inherit
  )
}

run_toven_test_budget() {
  (
    cd "$TARGET_REPO"
    GOCACHE="$(bench_gocache_dir)/go" \
      "$TOVEN_BIN" test --compute-budget "$GO_BENCH_BUDGET"
  )
}

run_toven_test_jobs() {
  (
    cd "$TARGET_REPO"
    GOCACHE="$(bench_gocache_dir)/go" \
      "$TOVEN_BIN" test --jobs "$GO_BENCH_JOBS"
  )
}

run_toven_test_changed() {
  (
    cd "$TARGET_REPO"
    GOCACHE="$(bench_gocache_dir)/go" \
      "$TOVEN_BIN" test --base "$BASE_REF" --output jsonl
  )
}
