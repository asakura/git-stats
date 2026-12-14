//! Error hierarchy of the `inceptool-git-stats` library.
//!
//! All fallible operations surface one of the top-level variants of [`Error`].
//! Each sub-domain owns a dedicated error type; git and stats errors are
//! heap-allocated in the top-level enum so `Error` stays pointer-sized.
//!
//! A message names only its own layer. The cause is reached through
//! [`std::error::Error::source`].
//!
//! ```
//! use inceptool_git_stats::error::{Error, GitError};
//! use std::error::Error as _;
//!
//! let err = Error::from(GitError::Timestamp(0));
//! assert_eq!(err.to_string(), "git");
//! assert_eq!(err.source().unwrap().to_string(), "timestamp 0 is out of range");
//! ```

/// Repository-layer errors produced by [`crate::git`].
#[derive(Debug, thiserror::Error)]
pub enum GitError {
    /// `gix` failed to open the repository.
    #[error("failed to open repository")]
    Open(#[source] gix::Error),

    /// Setting up the revision walk failed.
    #[error("revision walk setup failed")]
    Walk(#[source] gix::Error),

    /// Iterating commits during the revision walk failed.
    #[error("commit iteration failed")]
    WalkIter(#[source] gix::Error),

    /// Reading a single object from the ODB failed.
    #[error("failed to read object")]
    Object(#[source] gix::Error),

    /// Decoding a commit's fields (author, tree id, …) failed.
    #[error("failed to decode commit")]
    Decode(#[source] gix::Error),

    /// The `--path` filter was not relative to the repository root.
    #[error("invalid --path '{}': give a path from the repository root, without '..'", .0.display())]
    PathFilter(std::path::PathBuf),

    /// The value of `--since` or `--until` was not a date.
    #[error("invalid {flag} date '{value}'")]
    Date {
        /// The option that was given the value.
        flag: &'static str,
        /// The value as given.
        value: String,
    },

    /// A commit or date option named an instant no calendar date exists for.
    #[error("timestamp {0} is out of range")]
    Timestamp(i64),

    /// HEAD reference could not be resolved.
    #[error("could not resolve HEAD")]
    Head(#[source] gix::Error),

    /// A revision specifier could not be parsed.
    #[error("could not parse revision")]
    RevSpec(#[source] gix::Error),

    /// A revision specifier of a kind that is not handled.
    #[error("unsupported revision '{0}': give a single revision or a range A..B")]
    UnsupportedRevSpec(String),

    /// An object turned out to be a different kind than expected (e.g. a blob
    /// where a commit was required).
    #[error("unexpected object kind")]
    ObjectKind(#[source] gix::Error),

    /// Computing the diff between two trees failed.
    #[error("tree diff failed")]
    TreeDiff(#[source] gix::Error),

    /// Accessing a commit's tree object failed.
    #[error("could not read commit tree")]
    Tree(#[source] gix::Error),
}

/// Statistics-layer errors produced by [`crate::stats`].
#[derive(Debug, thiserror::Error)]
pub enum StatsError {
    /// Polars returned an unexpected error.
    #[error("polars error")]
    Polars(#[from] polars::error::PolarsError),

    /// The data frame was missing an expected column.
    #[error("missing column '{0}'")]
    MissingColumn(String),
}

/// Top-level error type of the library.
///
/// Git and stats errors are heap-allocated so `Error` stays pointer-sized.
/// IO errors are stored directly — `std::io::Error` is already pointer-sized.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A git operation failed.
    #[error("git")]
    Git(#[source] Box<GitError>),

    /// A statistics computation failed.
    #[error("stats")]
    Stats(#[source] Box<StatsError>),

    /// An IO error occurred while writing output.
    #[error("io")]
    Render(#[source] std::io::Error),
}

impl Error {
    /// Whether writing the output failed because the reader closed the pipe,
    /// as `head` does once it has read enough.
    ///
    /// # Examples
    ///
    /// ```
    /// use inceptool_git_stats::error::Error;
    /// use std::io::{self, ErrorKind};
    ///
    /// let err = Error::from(io::Error::from(ErrorKind::BrokenPipe));
    /// assert!(err.is_broken_pipe());
    /// ```
    #[must_use]
    pub fn is_broken_pipe(&self) -> bool {
        matches!(self, Self::Render(e) if e.kind() == std::io::ErrorKind::BrokenPipe)
    }
}

impl From<GitError> for Error {
    fn from(e: GitError) -> Self {
        Self::Git(Box::new(e))
    }
}

impl From<StatsError> for Error {
    fn from(e: StatsError) -> Self {
        Self::Stats(Box::new(e))
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Self::Render(e)
    }
}

#[cfg(test)]
mod tests {
    use super::Error;

    use rstest::rstest;

    use std::io::ErrorKind;

    mod is_broken_pipe {
        use super::*;

        #[rstest]
        #[case::closed_reader(ErrorKind::BrokenPipe, true)]
        #[case::other_io_error(ErrorKind::PermissionDenied, false)]
        fn only_for_a_closed_pipe(#[case] kind: ErrorKind, #[case] expected: bool) {
            let err = Error::from(std::io::Error::from(kind));

            assert_eq!(err.is_broken_pipe(), expected);
        }
    }
}
