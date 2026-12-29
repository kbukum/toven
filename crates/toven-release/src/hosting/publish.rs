//! The release publish loop: registry idempotency pre-skip and bounded
//! rate-limit retry.
//!
//! The publish loop runs **after** the release commit, so a failure here never
//! rolls back history — it surfaces as a typed error. Idempotency is scoped to
//! the publish loop itself: re-attempting publish for the same module/version
//! pre-skips a version the registry already reports and treats an
//! [`AlreadyPublished`](PublishOutcome::AlreadyPublished) race as success. This
//! does not make the surrounding APPLY transaction (mutation/commit/tag/push)
//! resume-safe — rerunning the whole release is out of scope here.

use std::thread::sleep;
use std::time::{Duration, SystemTime};

use rskit_errors::{AppError, AppResult, ErrorCode};
use rskit_version::semver::Version;
use tokio_util::sync::CancellationToken;
use toven_model::Module;
use toven_ports::{Artifact, PublishOutcome, ReleaseAdapter, ReleaseCredentials, Visibility};

use crate::ReleaseStats;
use crate::execution::apply::ensure_running;

/// Hard cap on a single rate-limit wait, regardless of the registry's hint, so
/// a pathological `Retry-After` cannot stall the publish loop indefinitely. Set
/// safely above crates.io's largest legitimate cadence (the 10-minute new-crate
/// refill window) so an honest deadline is waited out in full and only an absurd
/// hint (hours/days) is clamped.
const MAX_RATE_LIMIT_WAIT: Duration = Duration::from_mins(15);

/// How often a rate-limit wait checks for an interrupt.
const CANCEL_POLL: Duration = Duration::from_millis(200);

/// One resolved unit of publish work, already ordered for deterministic
/// publish.
#[allow(clippy::redundant_pub_crate)]
pub(crate) struct PublishItem<'a> {
    /// Module to publish.
    pub(crate) module: &'a Module,
    /// Ecosystem release target for the module.
    pub(crate) target: &'a dyn ReleaseAdapter,
    /// Packaged artifact produced in the pre-commit phase.
    pub(crate) artifact: &'a Artifact,
    /// Version being released.
    pub(crate) version: &'a Version,
    /// Registry credential context resolved from this module's release
    /// settings — carries only the token env-var name, never the secret.
    pub(crate) credentials: ReleaseCredentials,
    /// Exposure the release is cut with; a public-only registry fails closed on
    /// any non-public visibility.
    pub(crate) visibility: Visibility,
}

/// Publish each item in order, accounting outcomes into `stats`.
///
/// Idempotency: an item whose `version` the registry already reports is skipped
/// without a publish attempt. `AlreadyPublished` from a live attempt (a resume
/// race) is also treated as a resume-safe skip. `RateLimited` is retried within
/// `retry_budget`; an exhausted budget surfaces as a typed error. Once `cancel`
/// fires no further attempt starts, including out of a rate-limit wait.
#[allow(clippy::redundant_pub_crate)]
pub(crate) fn run(
    items: &[PublishItem<'_>],
    retry_budget: usize,
    cancel: &CancellationToken,
    stats: &mut ReleaseStats,
) -> AppResult<()> {
    for item in items {
        ensure_running(cancel)?;
        publish_one(item, retry_budget, cancel, stats)?;
    }
    Ok(())
}

fn publish_one(
    item: &PublishItem<'_>,
    retry_budget: usize,
    cancel: &CancellationToken,
    stats: &mut ReleaseStats,
) -> AppResult<()> {
    // Idempotency pre-skip: never re-publish a version the registry already has.
    // `published_versions` is best-effort (see `VersionSource` docs): this loop
    // runs after the release commit, so a transient registry/search failure must
    // not abort APPLY. On lookup failure, fall through to a live publish attempt —
    // idempotency is preserved by the `AlreadyPublished` classification below.
    if item
        .target
        .published_versions(item.module, &item.credentials)
        .is_ok_and(|versions| versions.contains(item.version))
    {
        stats.skipped_published_modules += 1;
        return Ok(());
    }

    let mut waits = 0_usize;
    loop {
        match item.target.publish(
            item.module,
            item.artifact,
            &item.credentials,
            item.visibility,
        )? {
            PublishOutcome::Published => {
                stats.published_modules += 1;
                return Ok(());
            }
            PublishOutcome::AlreadyPublished => {
                stats.skipped_published_modules += 1;
                return Ok(());
            }
            PublishOutcome::RateLimited { retry_after } => {
                if waits >= retry_budget {
                    return Err(rate_limit_exhausted(item, waits));
                }
                waits += 1;
                stats.rate_limited_waits += 1;
                wait_until(retry_after, cancel)?;
            }
        }
    }
}

/// Sleep until `retry_after`, bounded by [`MAX_RATE_LIMIT_WAIT`] and cut short
/// by `cancel`. A `None` hint retries immediately (the engine's budget alone
/// bounds the loop), which also keeps scripted tests free of real waits.
fn wait_until(retry_after: Option<SystemTime>, cancel: &CancellationToken) -> AppResult<()> {
    let Some(at) = retry_after else {
        return Ok(());
    };
    let Ok(remaining) = at.duration_since(SystemTime::now()) else {
        return Ok(());
    };
    let mut remaining = remaining.min(MAX_RATE_LIMIT_WAIT);
    while !remaining.is_zero() {
        ensure_running(cancel)?;
        let step = remaining.min(CANCEL_POLL);
        sleep(step);
        remaining -= step;
    }
    ensure_running(cancel)
}

fn rate_limit_exhausted(item: &PublishItem<'_>, waits: usize) -> AppError {
    AppError::new(
        ErrorCode::Internal,
        format!(
            "publishing '{}@{}' exhausted the rate-limit retry budget after {waits} wait(s)",
            item.module.key(),
            item.version
        ),
    )
}
