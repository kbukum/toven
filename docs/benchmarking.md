# Benchmarking

Use this page when you need evidence for a performance claim or want to compare Toven with the native commands it orchestrates.

## Quickstart

Toven ships two committed benchmark cases:

```bash
make benchmark CASE=bench/cases/rskit.sh

TARGET_REPO=<go.work clone> GO_BENCH_LEAF_SOURCE=<file> GO_BENCH_SHARED_SOURCE=<file> \
  make benchmark CASE=bench/cases/go-workspace.sh
```

`make benchmark` runs `scripts/benchmark.sh "$(CASE)"`. Use an installed release binary when you care about user-visible performance rather than local development overhead.

Both cases run `git reset --hard` and `git clean` in the target repository (`rskit/` by default for the first), so commit or stash its changes, or point `TARGET_REPO` at a disposable clone.

## Run a benchmark case

The case must define equivalent native and Toven operations.

The two cases cover different scheduling shapes. `rskit.sh` measures the Rust `Batchable` collapse: Toven emits a single `cargo` invocation that parallelizes internally, so it compares against native `cargo` and `cargo nextest`. `go-workspace.sh` measures the Go `PerModule` fan-out: Toven spawns one `go` process per module and parallelizes them across its own worker pool, so it compares against native per-module `go test`. It also isolates the compute-budget behavior: the default `toven_test` (`compute_budget = "auto"`, bounded) against `toven_test_inherit` (`--compute-budget inherit`), plus `toven_test_budget` (an explicit fixed total budget) and `toven_test_jobs` (a narrower worker pool via `--jobs`).

## Record the environment

Include:

- operating system and architecture
- CPU and memory
- Rust, Go, Cargo, and Toven versions
- repository commit
- module count and dependency shape
- warm or cold filesystem cache
- warm or cold Toven cache
- configured and CLI concurrency

## Compare equivalent work

Do not compare different scopes or flags. Record the exact argv for both paths.

```bash
toven explain test
```

Use `--jobs 1` when measuring scheduling overhead without parallel execution. Use the same concurrency when comparing throughput.

## Repeat measurements

Run enough iterations to expose variance. Report median and spread rather than one favorable run. Separate:

- discovery and planning
- cold execution
- warm Toven cache
- affected execution

## Output

Benchmark scripts should emit machine-readable raw measurements and a concise human summary. Store durable evidence only when it supports a documented claim.
