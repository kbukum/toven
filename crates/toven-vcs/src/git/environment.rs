//! Refusal to run the git CLI while git repository variables are set.
//!
//! libgit2 ignores them, but rskit-git's CLI backend inherits them, so `git`
//! would act on the repository they name instead of the one being operated on.

use rskit_errors::{AppError, AppResult};
use toven_ports::REPOSITORY_ENV_VARS;

/// Fail closed when an inherited variable would redirect a `git` child.
pub(super) fn refuse_inherited_repository() -> AppResult<()> {
    let set: Vec<&str> = REPOSITORY_ENV_VARS
        .into_iter()
        .filter(|name| std::env::var_os(name).is_some())
        .collect();
    if set.is_empty() {
        return Ok(());
    }
    Err(AppError::invalid_input(
        "git.environment",
        format!(
            "refusing to run git with {} set, which would act on another repository; unset it (in a hook: `unset $(git rev-parse --local-env-vars)`)",
            set.join(", ")
        ),
    ))
}
