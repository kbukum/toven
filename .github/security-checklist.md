# Security checklist

Security properties of the Toven CLI, its GitHub Action, and its release pipeline, each with the check or test that proves it. **Review** means nothing proves it automatically, so the reviewer must. The [threat model](../SECURITY.md#threat-model) and [runtime rules](../docs/engineering.md#security-and-runtime-correctness) own the requirements.

## Untrusted input

| Property | Proof |
| --- | --- |
| Passthrough argv reaches the tool verbatim | `passthrough_args_reach_argv_verbatim` in `toven-ports` |
| Resolved placeholder values are never expanded again | `resolved_values_are_never_re_templated` in `toven-ports` |
| Template, `package.json`, coverage-report, and selector parsers do not panic | Property tests in `toven-ports`, `toven-js`, `toven-engine`, and `toven-model` |
| Unknown config keys are rejected | `git_section_rejects_unknown_keys` and `unknown_group_key_is_rejected` in `toven-core` |
| Module and output paths cannot escape their root | `repo_path_rejects_absolute_and_traversal` (`toven-model`), `validate_rejects_outputs_outside_the_module` and `member_prefix_rejects_a_root_outside_the_umbrella` (`toven-core`) |
| Shell execution only when the config asks for it | Review |
| Planning refuses config that picks a program unless `--trust-config` is passed | `a_declared_toolchain_program_needs_trust` and `driver_path_pins_need_trust_in_members_too` (`apps/toven`) |

Planning is not a sandbox: ecosystem tools still honor repository files (a `rust-toolchain.toml` `path`, a Yarn `yarnPath`) while Toven probes and discovers. Nothing proves that planning an untrusted repository is safe.

## Processes and secrets

| Property | Proof |
| --- | --- |
| Child processes are spawned only by `toven-exec` | `make structure`, rule `single-exec-home` |
| Cancellation stops runs, and shutdown reaps process groups | `toven-exec/tests/cancellation.rs` and `supervisor_reap.rs` |
| Oversized captured output is truncated and fails closed | `an_overflowing_capture_is_reported_as_truncated_and_fails_closed` in `toven-exec` |
| Secrets are not logged or passed in argv or URLs | Review |
| No secrets are committed | `gitleaks` in git hooks and `make repo-checks` |

## Release and distribution

| Property | Proof |
| --- | --- |
| A real release needs explicit confirmation | `real_release_requires_explicit_confirmation` in `toven-cli` |
| Publishing waits for approval | `release` environment on the publishing jobs; required reviewers are a repository setting |
| Download verification fails closed on a bad signature or checksum | `download_verify_aborts_before_checksum_on_bad_signature` and `download_verify_fails_closed_on_tampered_checksum` in `toven-release` |
| Provenance subjects match the file digest | `file_digest_check_accepts_a_matching_file_and_rejects_a_mismatch` in `toven-release` |
| Releases carry signed checksums, an SBOM, and provenance | The `publish` and `verify` jobs in `release.yml` |
| Install scripts check the checksum, and the signature when `cosign` is present | Review of `scripts/install.sh` and `install.ps1`; `action-canary.yml` exercises the action install |

## Supply chain and automation

| Property | Proof |
| --- | --- |
| No known-vulnerable or disallowed dependency | `make deny` and `make audit`; exceptions are listed with reasons in `deny.toml` and `.cargo/audit.toml` |
| Actions are pinned by SHA and checkout does not persist credentials | `zizmor` in `make repo-checks` |
| Workflow jobs have least-privilege permissions | `zizmor` in `make repo-checks`, plus review |
| Agents cannot force-push or bypass hooks, and are prompted before publishing | `.github/hooks/test_guard.py` |
