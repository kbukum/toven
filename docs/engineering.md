# Engineering standard

This page owns the rules a Toven change follows that tooling cannot check on its own. Other documents, agent instructions, and skills link here instead of restating them. Formatting, clippy, rustdoc warnings, `unsafe`, dependency policy, workflow pinning, and Markdown links are enforced by the [gates](#gates) and are not repeated here.

## Where guidance lives

| Topic | Owner |
| --- | --- |
| What Toven is, status, quickstart | [README](https://github.com/kbukum/toven/blob/main/README.md) |
| Product concepts | [Core concepts](product.md) |
| Layers, crate roles, flows | [Architecture](architecture.md) |
| Which crate owns a shared concern | [Concern ownership](concern-owners.md) |
| Rules every change follows | This page |
| Contributor setup and pull requests | [CONTRIBUTING](https://github.com/kbukum/toven/blob/main/CONTRIBUTING.md) |
| Vulnerability reporting and threat model | [SECURITY](https://github.com/kbukum/toven/blob/main/SECURITY.md) |
| Security properties and their proof | [Security checklist](https://github.com/kbukum/toven/blob/main/.github/security-checklist.md) |
| Golden test harness | [Testing](testing.md) |
| CI and the canonical gate | [Self-hosting and CI](self-hosting.md) |
| Procedures (review, validate, release, …) | [Skills](https://github.com/kbukum/toven/blob/main/.github/skills/README.md) |

## Stance

Toven is alpha and pre-stable, so backward compatibility is not a goal.

- Fix root causes. No compatibility shims, dual code paths, or "keep the old path too" fallbacks.
- For each real defect pick **Redesign**, **Align**, **Enhance**, or **Drop**, with a one-line reason.
- A model change flows through schema, normalization, planner, executor, output, tests, and docs in the same change.

## Gates

```bash
git submodule update --init --recursive
make doctor   # fail closed if a tool the task graph needs is missing
make check    # the canonical full gate
```

The `Makefile` recipes (`check`, `check-static`, `repo-checks`) are the exact list; [self-hosting and CI](self-hosting.md#canonical-gate) explains how they run. CI's `CI Status` job requires every job in `ci.yml`. A green gate is necessary, not sufficient: the rules on this page are checked by review unless a gate is named.

## Placement and layering

[Architecture](architecture.md#workspace-layers) owns the layer map and each crate's role.

- Dependencies point downward only. Cargo rejects only upward edges that form a cycle.
- Ecosystem adapters (`toven-rust`, `toven-go`, `toven-js`, `toven-command`) depend on `toven-ports` and `toven-model` only.
- `toven-cli` never depends on a concrete adapter. Only `apps/*` wire adapters in, and they hold no capability.
- A port trait lives in `toven-ports` and references only `toven-model`, rskit, std, or port-owned values. Its production adapter lives in the consuming crate.
- Each port has exactly one shared double in `toven-testkit/src/doubles/`.
- `lib.rs` and `mod.rs` only declare and re-export, and child processes are spawned only in `toven-exec`. (Gate: `make structure`)

### Language- and tool-agnostic core

Core crates orchestrate a task graph and know nothing about cargo, go, mdbook, or ast-grep. A tool-specific gate is an adapter task or a `[ecosystems.command.tasks.*]` entry, never a hard-coded verb in core.

| Gate | Home |
| --- | --- |
| `doctest` | A `toven-rust` default task reusing `TaskKind::Test` |
| `deny`, `vuln` | Repo-declared `[ecosystems.rust.tasks.*]` tasks |
| `structure`, `docs-build` | `[ecosystems.command.tasks.*]` |
| `doctor` tool audit | Core mechanism; tool identity comes from adapter probes and task argv |

## File layout

Split by concern, not by length. Consider splitting a file that passes roughly 300–400 lines of non-test code and mixes concerns, or a module with more than about ten non-test files in loosely coupled groups. A cohesive file is fine at any size.

## Reuse rskit first

Before adding errors, configuration, validation, filesystem, Git, process, logging, or other shared infrastructure, check [concern ownership](concern-owners.md) and reuse the rskit owner.

- If rskit lacks the capability, improve it generically in the `rskit/` submodule. Never fork a Toven copy, and never make rskit depend on Toven concepts.
- Do not change the `rskit/` submodule revision as a side effect of other work.

## Security and runtime correctness

[SECURITY](https://github.com/kbukum/toven/blob/main/SECURITY.md) owns the threat model.

- Treat `toven.toml`, repository files, discovered manifests, federation frames, and passthrough argv as untrusted. Validate at every trust boundary.
- Never rewrite user argv or infer hidden flags. Generated commands are argument vectors; shell execution is an explicit opt-in.
- Keep config and discovery paths inside the workspace root; reject `..` escapes and stray absolute paths.
- Never log secrets or put tokens in argv or URLs. Secrets reach children through the environment.
- Bound input and output with hard caps.
- Every subprocess and RPC call honors cancellation, and stop signals tear down and reap in-flight process groups. `--timeout` is an opt-in per-unit ceiling; task processes have no default wall-clock limit because builds run long. Probes and other short tool calls keep fixed timeouts.
- Never block inline on an async task (process join, `blocking_send`, blocking file I/O); use `spawn_blocking` or an async API.
- Inject clients and policies. No mutable globals or import-time I/O.
- Release mutation requires explicit approval: `toven release publish` needs `--yes`, and `release.yml` runs it in the `release` environment.

## Public API and stability

- Public APIs are typed and minimal: no `Any`-style escape hatches or stringly-typed returns. Prefer `pub(crate)`.
- Errors use rskit `AppError` / `AppResult` and keep the cause. No runtime `unwrap`/`expect`, swallowed errors, or success-shaped fallbacks. Tests may unwrap.
- Public enums that may grow are `#[non_exhaustive]`.
- No production API exists only for tests.

**Stability policy.** Toven follows [Semantic Versioning](https://semver.org/spec/v2.0.0.html). While `0.x`, a breaking change bumps MINOR; otherwise PATCH. Record breaking changes in `CHANGELOG.md`. The stable contracts for tools are the JSONL event stream, the documented [exit codes](commands/README.md#exit-codes), and the strict `toven.toml` schema. Human output may change. No crate is published to crates.io, so Rust APIs carry no external stability promise.

## CLI and consumer experience

- Only `toven-cli` prints. Library crates return typed data and errors.
- stdout carries tables, projections, and JSONL; stderr carries progress, child output, warnings, summaries, and errors. See [output streams](commands/README.md#output-streams).
- A verb's `--help` shows only flags that change its behavior; never accept a silent no-op flag.
- Errors say what failed, why, and the next step, in user vocabulary (no PLAN, APPLY, or event sink). Offer a did-you-mean when a close match exists.
- `toven init` never writes config that later commands reject.

## Observability

- User-facing progress and summaries go through the reporter sinks, never ad hoc prints.
- Internal diagnostics go through rskit-logging; libraries stay silent by default.
- Every run carries a `run_id` for correlation. It is never a cache key or a path.

## Tests and proof

[Testing](testing.md) explains the golden harness and fixtures.

- Write a failing behavioral test first, including failure paths. Every bug fix has a regression test.
- Tests are deterministic and use no real network.
- Use `toven-testkit` fixtures, declarative case files, and shared port doubles instead of large inline TOML or one-off fakes.
- Assert plans, output, and errors, not internal call order unless order is the contract.
- Parsers of untrusted input have property tests.
- `make coverage` reports coverage against the thresholds in `toven.toml`. The Rust thresholds are advisory, so a reviewer judges a drop.
- A performance claim needs benchmark evidence. See [benchmarking](benchmarking.md).

## Code style

Comments explain why, not what. No plan numbers, step references, "for now" narration, or commented-out code.

## Documentation

- Stable docs live in `docs/`. `tmp/` holds active plans only and is never linked from committed files.
- One source line per Markdown paragraph; do not hard-wrap prose.
- Organize user docs by task, lead with the shortest working example, and state options, output streams, and failure cases. Examples match the current config schema and CLI.
- List every book page in `docs/SUMMARY.md` and use relative links between pages.
- Do not cite numbered sections ("principles §4"); they drift.

## Supply chain and release

- Justify new dependencies; test-only ones go in `[dev-dependencies]`.
- Pin CI tools to exact versions, and actions to commit SHAs.
- Pull request titles follow Conventional Commits; `pr-title.yml` lists the allowed types.
- Releases ship signed checksums, an SBOM, and build provenance. The [release skill](https://github.com/kbukum/toven/blob/main/.github/skills/release/SKILL.md) owns the procedure.

## Known gaps

No gate checks these yet, so review covers them.

| Rule | Why no gate yet |
| --- | --- |
| Layer direction beyond cycles | No dependency-direction check |
| No `unwrap`/`expect`, no printing in libraries | The clippy `unwrap_used`, `expect_used`, `print_stdout`, and `print_stderr` lints are not enabled |
| `#[non_exhaustive]` on growing enums | No lint expresses intent |
| One shared double per port, no inline TOML in tests | No structural rule |
| Coverage thresholds | Rust enforcement is `advisory` |
| Toolchain pin matches CI | Nothing compares `rust-toolchain.toml` with the workflow versions |
| Exact CI tool versions | `zizmor` checks action pins, not tool versions |
| Book build | `make docs-build` runs in `self-canary.yml` on `main`, not on pull requests |
| Unused dependencies | `cargo machete` is not in CI |
| Public API changes | `cargo semver-checks` is not used; nothing is published to crates.io |
| `# Errors` / `# Panics` rustdoc sections | `missing_errors_doc` and `missing_panics_doc` are allowed |

## Definition of Done

- [ ] The change sits in the right crate and layer and reuses the rskit owner for shared concerns.
- [ ] The cascade is complete: schema, normalization, planner, executor, output, tests, and docs.
- [ ] Behavior changes have tests written first, including failure paths; fixes have regression tests.
- [ ] Trust boundaries are validated, argv is untouched, I/O is bounded, and cancellation is honored.
- [ ] Public API, errors, flags, and output follow the rules above; breaking changes are in `CHANGELOG.md`.
- [ ] User docs, rustdoc, and examples match the new behavior.
- [ ] Scoped checks pass, and `make check` passes for cross-cutting or release-bound changes.
- [ ] Rules without a gate were reviewed, not assumed.
