# Toven

Argv-first development and CI task planner, alpha and pre-stable. `crates/*` own capabilities; `apps/*` only wire binaries. `rskit/` is a submodule with its own workspace and rules.

[`docs/engineering.md`](../docs/engineering.md) owns the rules. Procedures are in [skills](skills/README.md); read only the one that matches.

## Non-obvious rules

- Pre-stable: fix root causes, with no compatibility shims.
- Reuse the [rskit owner](../docs/concern-owners.md) for shared concerns. Enhance rskit generically instead of forking, and never bump the submodule as a side effect.
- Dependencies point downward. Port traits live in `toven-ports`, adapters live with their consumer, and each port has one double in `toven-testkit`.
- `lib.rs` and `mod.rs` are declare-only; child processes are spawned only in `toven-exec`.
- A model change flows through schema, normalization, planner, executor, output, tests, and docs together.
- Never rewrite user argv. Shell execution is explicit opt-in. Treat config, repository files, and argv as untrusted.
- Only `toven-cli` prints. No runtime `unwrap`/`expect` or success-shaped fallbacks.
- Plans live in `tmp/<plan>/`. Committed files never link to `tmp/`. Do not hard-wrap Markdown or rustdoc.
- Commit, push, create branches, or open pull requests only when authorized.

## Commands

```bash
git submodule update --init --recursive
make doctor                              # required tools are installed
cargo nextest run -p <crate>             # scoped tests
cargo clippy -p <crate> --all-targets --all-features -- -D warnings
make repo-checks                         # secrets, workflows, shell, Markdown, links, agent guard
make check                               # full gate
```
