//! APPLY spine: wave-driven exec, failure gating, cache recording, and
//! teardown.

mod budget;
mod entry;
mod gating;
mod options;
mod persistent;
mod pool;
mod record;
mod walk;

pub use entry::apply;
pub use options::ApplyOptions;
pub(crate) use persistent::held::goal_ids;
#[cfg(unix)]
pub use rskit_process::PtySize;
pub use toven_exec::ProcessCommandRunner;
