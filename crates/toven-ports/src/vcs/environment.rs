//! The environment variables that point git at another repository.

/// The variables that move git's repository, work tree, index, or objects.
///
/// Git exports some of them to hooks. A `git` child that inherits one acts on
/// that repository instead of the one in its working directory, so anything
/// running git against an explicit directory must drop or refuse them. The
/// config-injection variables (`GIT_CONFIG_COUNT` and friends) are deliberately
/// absent: they carry the caller's configuration, not a location.
pub const REPOSITORY_ENV_VARS: [&str; 8] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_GRAFT_FILE",
    "GIT_SHALLOW_FILE",
];
