# Initialize a repository

Preview the generated configuration:

```bash
toven init --print
```

`toven init` detects supported ecosystems and creates or extends `toven.toml`.

## Syntax

```text
toven init [--root <PATH>] [--force <ID>] [--non-interactive] [--print]
```

## Write `toven.toml`

```bash
toven init
```

On a terminal, Toven asks ecosystem-specific questions and previews the configuration before writing it atomically. Without a terminal, questions resolve to defaults and the command does not block.

Typical stderr:

```text
detected: rust
written: toven.toml
```

## Print without writing

```bash
toven init --print
```

stdout contains the generated TOML:

```toml
[project]
name = "example"
root = "."
base_ref = "origin/main"

[ecosystems.rust]
manifests = "auto"
```

Diagnostics remain on stderr:

```bash
toven init --print > toven.toml
```

## Run without prompts

```bash
toven init --non-interactive
```

`--non-interactive` selects declared defaults without prompting. It cannot authorize a release mutation. Real releases require `--yes` on `toven release tag` or `toven release publish`.

## Re-run and regenerate

Re-running adds missing ecosystem sections. Existing sections, comments, and formatting are preserved.

```bash
toven init --force rust
```

`--force` replaces only `[ecosystems.rust]`.

## Detection

The umbrella binary detects linked ecosystems:

- Rust: Cargo manifests and workspaces
- Go: `go.mod` and `go.work`
- JavaScript and TypeScript: `package.json` roots, with the package manager detected from the pin and lockfile

`manifests = "auto"`, `modules = "auto"`, and `roots = "auto"` repeat discovery during each plan. Use explicit lists when the managed set must stay fixed.

## Options

| Option | Effect |
| --- | --- |
| `--root <PATH>` | Inspect another repository root; default `.` |
| `--force <ID>` | Regenerate one ecosystem section |
| `--non-interactive` | Use defaults without prompting |
| `--print` | Write generated TOML to stdout and do not modify the repository |

Continue with the [configuration guide](../config/README.md), then run the [inspection sequence](inspect.md).
