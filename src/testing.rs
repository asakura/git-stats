//! Throwaway git repositories for tests, built with the `git` CLI.
//!
//! The user's and the system's git configuration are ignored, and identity and
//! dates are fixed, so every run builds the same history.
//!
//! ```text
//! let repo = TestRepo::new()?;
//! repo.write("a.txt", "one\n")?;
//! repo.commit("2024-01-15T10:00:00+00:00")?;
//! ```

use std::{fs, io, path::Path, process::Command};

/// Variables that would redirect `git` away from the test repository, for
/// example when the tests run from a git hook.
const INHERITED: [&str; 4] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
];

/// A repository in a temporary directory, removed on drop.
#[derive(Debug)]
pub struct TestRepo {
    dir: tempfile::TempDir,
}

impl TestRepo {
    /// Initialise an empty repository with `main` as its branch.
    pub fn new() -> io::Result<Self> {
        let repo = Self {
            dir: tempfile::tempdir()?,
        };
        repo.git(&["init", "--quiet", "--initial-branch=main"])?;

        Ok(repo)
    }

    /// The working tree root.
    pub fn path(&self) -> &Path {
        self.dir.path()
    }

    /// Write `contents` to `file`, creating parent directories.
    pub fn write(&self, file: &str, contents: impl AsRef<[u8]>) -> io::Result<()> {
        let path = self.path().join(file);

        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }

        fs::write(path, contents)
    }

    /// Delete `file` from the working tree.
    pub fn remove(&self, file: &str) -> io::Result<()> {
        fs::remove_file(self.path().join(file))
    }

    /// Stage everything and commit it with `date` as author and committer date.
    pub fn commit(&self, date: &str) -> io::Result<()> {
        self.git(&["add", "--all"])?;
        self.git_at(
            date,
            &["commit", "--quiet", "--allow-empty", "--message=test"],
        )
    }

    /// Run `git` with `args` in the repository.
    pub fn git(&self, args: &[&str]) -> io::Result<()> {
        self.git_at("2024-01-01T00:00:00+00:00", args)
    }

    /// Run `git` with `args`, using `date` for anything it creates.
    pub fn git_at(&self, date: &str, args: &[&str]) -> io::Result<()> {
        let mut command = Command::new("git");

        for name in INHERITED {
            command.env_remove(name);
        }

        let output = command
            .current_dir(self.path())
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_AUTHOR_DATE", date)
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_DATE", date)
            .args(args)
            .output()?;

        if output.status.success() {
            Ok(())
        } else {
            Err(io::Error::other(format!(
                "git {args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            )))
        }
    }
}
