---
name: release
description: "toven: Prepare or publish a release through the repository's version, validation, and supply-chain gates."
user-invocable: true
---

# Releasing Toven

Every crate is `publish = false`, so a release is a signed binary release, not a crates.io publish. The manually dispatched [`release.yml`](../../workflows/release.yml) builds the archives, SBOM, and signed `SHA256SUMS`, waits for `release` environment approval, then runs `toven release publish`, which creates the version tag and the hosted Release. The [release approval pipeline](../../../docs/self-hosting.md#release-approval-pipeline) describes each job; the release jobs in [`ci.yml`](../../workflows/ci.yml) are non-mutating previews.

The whole workspace shares the version in the root `Cargo.toml`. Follow the [supply chain rules](../../../docs/engineering.md#supply-chain-and-release) and check the release rows of the [security checklist](../../security-checklist.md#release-and-distribution).

## Prerequisites

- Listed in [`MAINTAINERS.md`](../../../MAINTAINERS.md) with push access to `kbukum/toven`.
- On `main`, clean working tree, submodules initialized (`git submodule update --init --recursive`).
- `make doctor` passes; `act` and `cosign` are needed for the local rehearsals.

## Step 1 — Full pre-release gate

A release runs the complete gates, not the affected set:

```bash
make check              # the canonical full gate, including dependency audits
make coverage
make release-plan       # non-mutating version, readiness, and SBOM preview
make act-ci             # runs .github/workflows/ci.yml via act
```

To package a native-target archive directly, drive the engine verb the workflow runs per matrix target:

```bash
host="$(rustc -vV | sed -n 's/host: //p')"
cargo build --locked --release -p toven --target "$host"
cargo run --locked -p toven -- release package --target "$host"   # writes dist/toven-<host>.<ext>
```

Also run the [review skill](../review/SKILL.md) in project mode. Green gates are necessary, not sufficient.

## Step 2 — Decide the version

```bash
git tag --sort=-v:refname | head -1
git log --oneline $(git describe --tags --abbrev=0 2>/dev/null)..HEAD
```

Pick the bump from the [stability policy](../../../docs/engineering.md#public-api-and-stability): while `0.x`, a breaking change under `[Unreleased]` bumps **MINOR**; otherwise **PATCH**.

## Step 3 — Update the CHANGELOG

`CHANGELOG.md` follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/); entries accumulate under `[Unreleased]`.

1. Replace `## [Unreleased]` with `## [vX.Y.Z] - YYYY-MM-DD`.
2. Add a fresh empty `## [Unreleased]` section above it (with the standard `### Added / Changed / …` headings).
3. If the `[vX.Y.Z]` section is empty, **refuse to release** — nothing to ship.
4. Update the link references at the bottom if present.

## Step 4 — Set the workspace version

Bump `version` in the root `Cargo.toml` (the whole workspace shares it and `PACKAGE_VERSION` derives from it), then let the build refresh the lockfile — never hand-edit `Cargo.lock`, and never `cargo update` (it would pull unreviewed dependency bumps into the release):

```bash
make release-dry-run       # rebuilds at the new version and syncs the workspace-member versions in Cargo.lock
```

Keep the resulting `Cargo.lock` committed. `[ecosystems.rust.release]` sets `strategy = "manifest"`, so this declared `Cargo.toml` version *is* the version the release cuts: the engine cuts exactly `v${Cargo.toml}` when it is strictly ahead of the last release tag and fails closed otherwise. There is no computed bump past the manifest, which is what lets successive `0.1.0-alpha.N` prereleases be cut from a curated version.

## Step 5 — Land the version commit on `main` through a reviewed PR

`main` is protected and rejects direct pushes, and `[ecosystems.rust.release]` sets `push_branch = false` for exactly this reason: the release pushes only the tag, so the version/CHANGELOG commit must reach `main` the normal way. **Do not tag by hand** — `toven release publish` creates the tag inside the gated workflow, and a manually pushed `v*` tag would race that immutable-tag preflight.

The maintainer commits the CHANGELOG + version bump on a branch and opens a PR:

```bash
git switch -c kbukum/release-vX.Y.Z
git commit -am "chore: release vX.Y.Z"
git push -u origin kbukum/release-vX.Y.Z   # then open and merge the PR into main
```

## Step 6 — Dispatch the gated Release workflow

On the merged release commit, dispatch `Release` ([`.github/workflows/release.yml`](../../workflows/release.yml)):

```bash
gh workflow run release.yml --ref main
```

The workflow builds every per-target archive (`vendored-openssl`; `aarch64-unknown-linux-gnu` via `cross`) with `toven release package`, assembles the fixed `dist/` asset set with the engine verbs (`toven release sbom | checksums | sign`: archives, `toven-sbom.cdx.json`, `SHA256SUMS`, and its keyless Sigstore bundle), and preserves a mutation-free `release-preview` for the reviewers. Approve the protected `release` environment only after reviewing that preview. On approval the `publish` job runs `toven release publish --yes`, which creates the version tag and cuts the hosted Release with the assets attached, then attests build provenance over the published `SHA256SUMS`; the `verify` job re-downloads every asset and runs `toven release verify --download`, checking the Sigstore signature on `SHA256SUMS` first, then every archive's checksum.

## Safety rules

- **Never** run destructive git commands (`reset --hard`, `checkout -- .`, `clean`) on uncommitted work without explicit permission.
- The agent prepares the CHANGELOG and version edits. Branches, commits, and pushes happen only when the maintainer authorizes them; **the maintainer merges the PR and dispatches/approves the Release workflow**. The tag is created by `toven release publish` — never tag or push a `v*` tag by hand. Open a PR only when explicitly requested, following the PR template.
- Release tags, hosted Releases, and hosted assets are immutable create-or-verify. A partially completed release is forward-fixed with a new version and a fresh approval — never by moving a tag, editing notes, or clobbering an asset.
- Do not bump wire/protocol version constants for a release while pre-stable unless the wire shape actually changed — the umbrella and drivers build from one tree.
- Reference other-repo items with full URLs, never bare `#123`.
