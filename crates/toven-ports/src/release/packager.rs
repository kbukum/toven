//! [`Packager`] — the artifact-build phase contract (`package`).

use rskit_errors::AppResult;
use toven_model::Module;

use super::Artifact;

/// Build and verify a module's publishable artifact.
///
/// The `package` phase's ecosystem sliver. A native implementation invokes the
/// ecosystem's packaging tool argv-first; a delegated backing hands the phase to
/// an external tool while the engine keeps ownership of ordering, preview, and
/// reporting. Object-safe so the engine can hold it behind
/// [`ReleaseAdapter`](super::ReleaseAdapter).
pub trait Packager {
    /// Build and verify the publishable artifact.
    fn package(&self, module: &Module) -> AppResult<Artifact>;

    /// Build and verify every module of one release together, returning the
    /// artifacts in the order of `modules`.
    ///
    /// An ecosystem whose packaging verifies a module against its siblings
    /// overrides this so modules that depend on each other's unpublished
    /// versions can be packaged before any of them is published.
    fn package_set(&self, modules: &[&Module]) -> AppResult<Vec<Artifact>> {
        modules.iter().map(|module| self.package(module)).collect()
    }
}
