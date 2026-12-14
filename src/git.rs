//! Git repository traversal using [`gix`].
//!
//! Walks the commit graph from the given revision (defaulting to `HEAD`),
//! skipping merge commits, and yields per-commit statistics one at a time:
//! author date and time, line insertions, line deletions, and files changed.
//!
//! ```no_run
//! use inceptool_git_stats::args::Args;
//! use inceptool_git_stats::git::History;
//! use clap::Parser;
//!
//! let args = Args::try_parse_from(["inceptool-git-stats"]).unwrap();
//! let history = History::open(&args).unwrap();
//! for commit in history.commits().unwrap() {
//!     let commit = commit.unwrap();
//!     assert!(commit.files_changed > 0 || commit.insertions == 0);
//! }
//! ```

use chrono::{DateTime, FixedOffset, NaiveDate, Offset as _, Utc};
use gix::bstr::ByteSlice;
use gix::date::ZonedDateTime;
use gix::diff::blob;
use gix::object::tree::diff::ChangeDetached;
use gix::revision::plumbing::Spec;
use gix::revision::walk::Sorting;
use gix::traverse::commit::simple::CommitTimeOrder;

use crate::args::Args;
use crate::error::{Error, GitError};

use std::path::{Component, Path};

/// How far into a file git looks for a NUL byte before calling it binary.
const BINARY_SNIFF_LEN: usize = 8_000;

/// Raw per-commit statistics extracted from the repository.
///
/// One value is produced for each non-merge commit that passes the date and
/// path filters of a [`History`].  The diff counts reflect only the files
/// that match `args.path` (all files when `args.path` is `None`).
///
/// # Examples
///
/// ```
/// use inceptool_git_stats::git::CommitStat;
///
/// let s = CommitStat {
///     authored: "2024-06-01T14:30:00+02:00".parse().unwrap(),
///     insertions: 42,
///     deletions: 7,
///     files_changed: 3,
/// };
/// assert_eq!(s.insertions - s.deletions, 35);
/// ```
#[derive(Debug, Clone, Copy)]
pub struct CommitStat {
    /// When the commit was authored, in the author's own UTC offset.
    pub authored: DateTime<FixedOffset>,
    /// Lines inserted by this commit.
    pub insertions: u32,
    /// Lines deleted by this commit.
    pub deletions: u32,
    /// Number of files changed by this commit.
    pub files_changed: u32,
}

/// The commits selected by the command-line arguments, read on demand.
///
/// # Examples
///
/// ```no_run
/// use inceptool_git_stats::args::Args;
/// use inceptool_git_stats::git::History;
/// use clap::Parser;
///
/// let args = Args::try_parse_from(["inceptool-git-stats", "--since", "2024-01-01"]).unwrap();
/// let history = History::open(&args).unwrap();
/// ```
#[derive(Debug)]
pub struct History {
    repo: gix::Repository,
    tip: gix::ObjectId,
    hidden: Option<gix::ObjectId>,
    since: Option<NaiveDate>,
    until: Option<NaiveDate>,
    path_filter: Vec<u8>,
}

impl History {
    /// Open the repository described by `args` and resolve its filters.
    ///
    /// If `args.revision` is set the walk starts from that rev-spec, and for a
    /// range `A..B` it covers the commits reachable from `B` but not from `A`;
    /// otherwise it starts from `HEAD`.  If `args.path` is set only file
    /// changes at or under that path are counted, and commits with none are
    /// left out; it is relative to the repository root.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Git`] if the repository cannot be opened, `args.since`
    /// or `args.until` is not a date, `args.path` is absolute or contains `..`,
    /// or the revision cannot be resolved.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use inceptool_git_stats::args::Args;
    /// use inceptool_git_stats::git::History;
    /// use clap::Parser;
    ///
    /// let args = Args::try_parse_from(["inceptool-git-stats", "v1.0.0..HEAD"]).unwrap();
    /// let history = History::open(&args).unwrap();
    /// ```
    pub fn open(args: &Args) -> Result<Self, Error> {
        let repo = gix::discover(&args.repo).map_err(GitError::Open)?;
        let (tip, hidden) = resolve_revision(&repo, args)?;

        // Resolve both bounds against the same instant.
        let now = ZonedDateTime::now();
        let since = args
            .since
            .as_deref()
            .map(|input| parse_day("--since", input, &now))
            .transpose()?;
        let until = args
            .until
            .as_deref()
            .map(|input| parse_day("--until", input, &now))
            .transpose()?;

        // Convert the path filter once, outside the commit loop.
        let path_filter = args
            .path
            .as_deref()
            .map(normalise_path)
            .transpose()?
            .unwrap_or_default();

        Ok(Self {
            repo,
            tip,
            hidden,
            since,
            until,
            path_filter,
        })
    }

    /// Walk the selected commits, newest first.  Merge commits (more than one
    /// parent) are skipped.
    ///
    /// Each commit is read and diffed when the iterator reaches it, so nothing
    /// is held for the commits already yielded or still to come.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Git`] if the walk cannot be set up.  An item is an
    /// error if its commit cannot be read or compared with its parent.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use inceptool_git_stats::args::Args;
    /// use inceptool_git_stats::git::History;
    /// use clap::Parser;
    ///
    /// let args = Args::try_parse_from(["inceptool-git-stats", "--since", "2024-01-01"]).unwrap();
    /// let history = History::open(&args).unwrap();
    /// let since: chrono::NaiveDate = "2024-01-01".parse().unwrap();
    ///
    /// for commit in history.commits().unwrap() {
    ///     assert!(commit.unwrap().authored.date_naive() >= since);
    /// }
    /// ```
    pub fn commits(&self) -> Result<impl Iterator<Item = Result<CommitStat, Error>>, Error> {
        let walk = self
            .repo
            .rev_walk([self.tip])
            .sorting(Sorting::ByCommitTime(CommitTimeOrder::NewestFirst))
            .with_hidden(self.hidden)
            .all()
            .map_err(GitError::Walk)?;

        Ok(walk.filter_map(|info| {
            info.map_err(|e| Error::from(GitError::WalkIter(e)))
                .and_then(|info| self.stat(info.id))
                .transpose()
        }))
    }

    /// Statistics of the commit `id`, or `None` if the filters leave it out.
    fn stat(&self, id: gix::ObjectId) -> Result<Option<CommitStat>, Error> {
        let commit = self
            .repo
            .find_object(id)
            .map_err(GitError::Object)?
            .try_into_commit()
            .map_err(GitError::ObjectKind)?;

        // Collect parent IDs in one pass to avoid decoding the commit twice.
        let parent_ids: Vec<gix::ObjectId> = commit.parent_ids().map(gix::Id::detach).collect();

        if parent_ids.len() > 1 {
            return Ok(None); // skip merge commits
        }

        let author = commit.author().map_err(GitError::Decode)?;
        let time = author.time().map_err(GitError::Decode)?;
        let authored = local_time(time)?;
        let date = authored.date_naive();

        if self.since.is_some_and(|since| date < since)
            || self.until.is_some_and(|until| date > until)
        {
            return Ok(None);
        }

        let new_tree = commit.tree().map_err(GitError::Tree)?;

        let old_tree = parent_ids
            .first()
            .copied()
            .map(|pid| -> Result<gix::Tree<'_>, Error> {
                let tree = self
                    .repo
                    .find_object(pid)
                    .map_err(GitError::Object)?
                    .try_into_commit()
                    .map_err(GitError::ObjectKind)?
                    .tree()
                    .map_err(GitError::Tree)?;
                Ok(tree)
            })
            .transpose()?;

        let changes = self
            .repo
            .diff_tree_to_tree(old_tree.as_ref(), Some(&new_tree), None)
            .map_err(GitError::TreeDiff)?;

        let (files_changed, insertions, deletions) =
            count_changes(&self.repo, &changes, &self.path_filter)?;

        if !self.path_filter.is_empty() && files_changed == 0 {
            return Ok(None);
        }

        Ok(Some(CommitStat {
            authored,
            insertions,
            deletions,
            files_changed,
        }))
    }
}

/// Resolve `args.revision` to the commit to walk from and, for a range `A..B`,
/// the commit whose history is left out.
///
/// Falls back to `HEAD` when no revision is given.  Annotated tags are followed
/// to the commits they name.
///
/// # Errors
///
/// Returns [`Error::Git`] wrapping [`GitError::RevSpec`],
/// [`GitError::UnsupportedRevSpec`] or [`GitError::Head`].
fn resolve_revision(
    repo: &gix::Repository,
    args: &Args,
) -> Result<(gix::ObjectId, Option<gix::ObjectId>), Error> {
    let Some(rev) = &args.revision else {
        return Ok((repo.head_commit().map_err(GitError::Head)?.id, None));
    };

    let spec = repo
        .rev_parse(rev.as_str())
        .map_err(GitError::RevSpec)?
        .detach();

    match spec {
        Spec::Include(id) => Ok((peel_to_commit(repo, id)?, None)),
        Spec::Range { from, to } => {
            Ok((peel_to_commit(repo, to)?, Some(peel_to_commit(repo, from)?)))
        }
        Spec::Exclude(_)
        | Spec::Merge { .. }
        | Spec::IncludeOnlyParents(_)
        | Spec::ExcludeParents(_) => Err(GitError::UnsupportedRevSpec(rev.clone()).into()),
    }
}

/// Follow `id` through any annotated tags to a commit.
fn peel_to_commit(repo: &gix::Repository, id: gix::ObjectId) -> Result<gix::ObjectId, Error> {
    Ok(repo
        .find_object(id)
        .map_err(GitError::Object)?
        .peel_to_commit()
        .map_err(GitError::ObjectKind)?
        .id)
}

/// Turn the value of `--since` or `--until` into a day.
///
/// Relative forms are resolved against `now`; a timestamp with its own offset
/// gives the day in that offset.
///
/// # Errors
///
/// Returns [`GitError::Date`] if `input` is not a date.
fn parse_day(flag: &'static str, input: &str, now: &ZonedDateTime) -> Result<NaiveDate, Error> {
    let time = gix::date::parse(input, Some(now.clone())).map_err(|_| GitError::Date {
        flag,
        value: input.to_owned(),
    })?;

    Ok(local_time(time)?.date_naive())
}

/// Convert a git timestamp into wall-clock time at its own UTC offset.
///
/// A commit can record an offset of a day or more, which no time zone has; such
/// a time is read as UTC rather than failing the whole run.
///
/// # Errors
///
/// Returns [`GitError::Timestamp`] if the instant is beyond the calendar's
/// range.
fn local_time(time: gix::date::Time) -> Result<DateTime<FixedOffset>, Error> {
    let offset = FixedOffset::east_opt(time.offset).unwrap_or_else(|| Utc.fix());
    let instant =
        DateTime::from_timestamp(time.seconds, 0).ok_or(GitError::Timestamp(time.seconds))?;

    Ok(instant.with_timezone(&offset))
}

/// Turn `--path` into the form tree diffs use: components from the repository
/// root joined by `/`.  The root itself (`.`) becomes empty.
///
/// # Errors
///
/// Returns [`GitError::PathFilter`] for an absolute path or one with `..`.
fn normalise_path(path: &Path) -> Result<Vec<u8>, Error> {
    let mut parts = Vec::new();

    for component in path.components() {
        match component {
            Component::Normal(part) => parts.push(part.as_encoded_bytes()),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(GitError::PathFilter(path.to_path_buf()).into());
            }
        }
    }

    Ok(parts.join(&b'/'))
}

/// Return `true` if `location` is `filter` itself or lies inside it.  An empty
/// filter contains everything.
fn is_under(location: &[u8], filter: &[u8]) -> bool {
    filter.is_empty()
        || location
            .strip_prefix(filter)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(b"/"))
}

/// Aggregate `(files_changed, insertions, deletions)` across all changes,
/// filtering to those under `path_filter` (see [`sides_under`]).
///
/// The tree diff also reports each directory that changed; only the entries
/// inside them are counted.
fn count_changes(
    repo: &gix::Repository,
    changes: &[gix::object::tree::diff::ChangeDetached],
    path_filter: &[u8],
) -> Result<(u32, u32, u32), Error> {
    let mut files_changed: u32 = 0;
    let mut insertions: u32 = 0;
    let mut deletions: u32 = 0;

    for change in changes {
        if change.entry_mode().is_tree() {
            continue;
        }

        let Some((old, new)) = sides_under(change, path_filter) else {
            continue;
        };

        let (ins, del) = count_change_lines(repo, old, new)?;

        files_changed += 1;
        insertions += ins;
        deletions += del;
    }

    Ok((files_changed, insertions, deletions))
}

/// One side of a change: the entry's mode and object, if the file exists there.
type Side = Option<(gix::object::tree::EntryMode, gix::ObjectId)>;

/// The `(old, new)` sides of `change` that lie under `filter` (see
/// [`is_under`]), or `None` if neither does.
///
/// As with `git log -- <path>`, a file moved into the path is an addition and
/// one moved out of it is a deletion.  A copy leaves its source in place.
fn sides_under(change: &ChangeDetached, filter: &[u8]) -> Option<(Side, Side)> {
    let under = |location: &gix::bstr::BString| is_under(location.as_bstr(), filter);

    match change {
        ChangeDetached::Addition {
            location,
            entry_mode,
            id,
            ..
        } => under(location).then_some((None, Some((*entry_mode, *id)))),
        ChangeDetached::Deletion {
            location,
            entry_mode,
            id,
            ..
        } => under(location).then_some((Some((*entry_mode, *id)), None)),
        ChangeDetached::Modification {
            location,
            previous_entry_mode,
            previous_id,
            entry_mode,
            id,
        } => under(location).then_some((
            Some((*previous_entry_mode, *previous_id)),
            Some((*entry_mode, *id)),
        )),
        ChangeDetached::Rewrite {
            source_location,
            source_entry_mode,
            source_id,
            location,
            entry_mode,
            id,
            copy,
            ..
        } => {
            let old = Some((*source_entry_mode, *source_id));
            let new = Some((*entry_mode, *id));

            match (under(source_location), under(location)) {
                (true, true) => Some((old, new)),
                (false, true) => Some((None, new)),
                (true, false) if !*copy => Some((old, None)),
                (true | false, false) => None,
            }
        }
    }
}

/// Count `(insertions, deletions)` between the two sides of a file change via
/// the Myers line-diff algorithm.
///
/// A change with a binary side has no lines, as in `git log --numstat`.
/// `.gitattributes` is not consulted.
fn count_change_lines(repo: &gix::Repository, old: Side, new: Side) -> Result<(u32, u32), Error> {
    let old_data = old
        .map(|(mode, id)| entry_content(repo, mode, id))
        .transpose()?
        .unwrap_or_default();

    let new_data = new
        .map(|(mode, id)| entry_content(repo, mode, id))
        .transpose()?
        .unwrap_or_default();

    if is_binary(&old_data) || is_binary(&new_data) {
        return Ok((0, 0));
    }

    let input = blob::InternedInput::new(old_data.as_slice(), new_data.as_slice());
    let diff = blob::Diff::compute(blob::Algorithm::Myers, &input);

    Ok((diff.count_additions(), diff.count_removals()))
}

/// Git's heuristic: a NUL byte near the start of the content.
fn is_binary(data: &[u8]) -> bool {
    data.iter().take(BINARY_SNIFF_LEN).any(|&byte| byte == 0)
}

/// The text `git diff` compares for one side of a change.
///
/// A submodule entry names a commit in another repository, so there is no
/// object to read here; git puts a single line naming that commit in its place.
fn entry_content(
    repo: &gix::Repository,
    mode: gix::object::tree::EntryMode,
    id: gix::ObjectId,
) -> Result<Vec<u8>, Error> {
    if mode.is_commit() {
        return Ok(format!("Subproject commit {id}\n").into_bytes());
    }

    let object = repo.find_object(id).map_err(GitError::Object)?;

    Ok(object.data.clone())
}

#[cfg(test)]
mod tests {
    use super::{CommitStat, History, local_time, parse_day};

    use crate::{
        args::Args,
        error::{Error, GitError},
        testing::TestRepo,
    };

    use chrono::NaiveDate;
    use clap::Parser;
    use color_eyre::Result;
    use gix::date::ZonedDateTime;
    use rstest::rstest;

    use std::{error::Error as _, fs};

    /// Every commit `args` selects, newest first.
    fn walk(args: &Args) -> Result<Vec<CommitStat>, Error> {
        History::open(args)?.commits()?.collect()
    }

    /// `(files_changed, insertions, deletions)` per commit, newest first.
    fn collect(repo: &TestRepo, extra: &[&str]) -> Result<Vec<(u32, u32, u32)>> {
        let mut args = Args::try_parse_from(std::iter::once(&"inceptool-git-stats").chain(extra))?;
        args.repo = repo.path().to_path_buf();

        Ok(walk(&args)?
            .iter()
            .map(|s| (s.files_changed, s.insertions, s.deletions))
            .collect())
    }

    mod history {
        use super::*;

        #[rstest]
        fn unknown_revision_keeps_its_cause() -> Result<()> {
            let repo = TestRepo::new()?;
            repo.commit("2024-01-15T10:00:00+00:00")?;
            let mut args = Args::try_parse_from(["inceptool-git-stats", "no-such-branch"])?;
            args.repo = repo.path().to_path_buf();

            assert!(matches!(
                walk(&args),
                Err(Error::Git(e)) if e.source().is_some()
            ));

            Ok(())
        }

        #[rstest]
        fn root_commit_counts_every_line_as_added() -> Result<()> {
            let repo = TestRepo::new()?;
            repo.write("a.txt", "one\ntwo\n")?;
            repo.commit("2024-01-15T10:00:00+00:00")?;

            assert_eq!(collect(&repo, &[])?, [(1, 2, 0)]);

            Ok(())
        }

        #[rstest]
        fn edit_counts_both_sides() -> Result<()> {
            let repo = TestRepo::new()?;
            repo.write("a.txt", "one\ntwo\nthree\n")?;
            repo.commit("2024-01-15T10:00:00+00:00")?;
            repo.write("a.txt", "one\n2\nthree\nfour\n")?;
            repo.commit("2024-01-16T10:00:00+00:00")?;

            assert_eq!(collect(&repo, &[])?, [(1, 2, 1), (1, 3, 0)]);

            Ok(())
        }

        #[rstest]
        fn deletion_counts_every_line_as_removed() -> Result<()> {
            let repo = TestRepo::new()?;
            repo.write("a.txt", "one\ntwo\n")?;
            repo.commit("2024-01-15T10:00:00+00:00")?;
            repo.remove("a.txt")?;
            repo.commit("2024-01-16T10:00:00+00:00")?;

            assert_eq!(collect(&repo, &[])?, [(1, 0, 2), (1, 2, 0)]);

            Ok(())
        }

        #[rstest]
        fn merge_commit_is_skipped() -> Result<()> {
            let repo = TestRepo::new()?;
            repo.write("a.txt", "a\n")?;
            repo.commit("2024-01-15T10:00:00+00:00")?;
            repo.git(&["switch", "--quiet", "--create", "side"])?;
            repo.write("b.txt", "b\nb\n")?;
            repo.commit("2024-01-16T10:00:00+00:00")?;
            repo.git(&["switch", "--quiet", "main"])?;
            repo.write("c.txt", "c\nc\nc\n")?;
            repo.commit("2024-01-17T10:00:00+00:00")?;
            repo.git_at(
                "2024-01-18T10:00:00+00:00",
                &["merge", "--quiet", "--no-ff", "--no-edit", "side"],
            )?;

            assert_eq!(collect(&repo, &[])?, [(1, 3, 0), (1, 2, 0), (1, 1, 0)]);

            Ok(())
        }

        #[rstest]
        fn directories_are_not_counted_as_files() -> Result<()> {
            let repo = TestRepo::new()?;
            repo.write("src/deep/a.txt", "one\ntwo\n")?;
            repo.commit("2024-01-15T10:00:00+00:00")?;
            repo.write("src/deep/a.txt", "one\n2\n")?;
            repo.commit("2024-01-16T10:00:00+00:00")?;

            assert_eq!(collect(&repo, &[])?, [(1, 1, 1), (1, 2, 0)]);

            Ok(())
        }

        #[rstest]
        fn submodule_counts_one_line_per_side() -> Result<()> {
            let repo = TestRepo::new()?;
            // The submodule's commits are not in this repository's object database.
            fs::create_dir(repo.path().join("sub"))?;
            let gitlink = |id: &str| {
                repo.git(&[
                    "update-index",
                    "--add",
                    "--cacheinfo",
                    &format!("160000,{id},sub"),
                ])
            };
            gitlink(&"1".repeat(40))?;
            repo.commit("2024-01-15T10:00:00+00:00")?;
            gitlink(&"2".repeat(40))?;
            repo.commit("2024-01-16T10:00:00+00:00")?;
            fs::remove_dir(repo.path().join("sub"))?;
            repo.commit("2024-01-17T10:00:00+00:00")?;

            assert_eq!(collect(&repo, &[])?, [(1, 0, 1), (1, 1, 1), (1, 1, 0)]);

            Ok(())
        }

        #[rstest]
        fn binary_file_counts_no_lines() -> Result<()> {
            let repo = TestRepo::new()?;
            repo.write("a.bin", b"\0one\ntwo\n")?;
            repo.commit("2024-01-15T10:00:00+00:00")?;
            // One binary side is enough, as in `git log --numstat`.
            repo.write("a.bin", "now\ntext\n")?;
            repo.commit("2024-01-16T10:00:00+00:00")?;

            assert_eq!(collect(&repo, &[])?, [(1, 0, 0), (1, 0, 0)]);

            Ok(())
        }

        #[rstest]
        #[case("2024-01-15T23:30:00-05:00")]
        #[case("2024-01-16T00:30:00+09:00")]
        #[case("2024-01-15T10:45:00+05:45")]
        fn date_and_hour_are_local_to_the_author(#[case] authored: &str) -> Result<()> {
            let repo = TestRepo::new()?;
            repo.commit(authored)?;
            let mut args = Args::try_parse_from(["inceptool-git-stats"])?;
            args.repo = repo.path().to_path_buf();

            let stats = walk(&args)?;

            // The offset is compared too: equal instants would not be enough.
            assert_eq!(
                stats
                    .iter()
                    .map(|s| s.authored.to_rfc3339())
                    .collect::<Vec<_>>(),
                [authored]
            );

            Ok(())
        }

        /// `src/a.txt` has one line, `src-old/b.txt` two.
        fn two_directories() -> Result<TestRepo> {
            let repo = TestRepo::new()?;
            repo.write("src/a.txt", "a\n")?;
            repo.write("src-old/b.txt", "b\nb\n")?;
            repo.commit("2024-01-15T10:00:00+00:00")?;

            Ok(repo)
        }

        #[rstest]
        #[case("src", (1, 1, 0))]
        #[case("src/", (1, 1, 0))]
        #[case("./src", (1, 1, 0))]
        #[case("src/a.txt", (1, 1, 0))]
        #[case("src-old", (1, 2, 0))]
        #[case(".", (2, 3, 0))]
        fn path_filter_matches_whole_components(
            #[case] path: &str,
            #[case] expected: (u32, u32, u32),
        ) -> Result<()> {
            let repo = two_directories()?;

            assert_eq!(collect(&repo, &["--path", path])?, [expected]);

            Ok(())
        }

        #[rstest]
        fn commit_without_a_change_under_path_is_omitted() -> Result<()> {
            let repo = two_directories()?;
            repo.write("src-old/b.txt", "b\n")?;
            repo.commit("2024-01-16T10:00:00+00:00")?;

            assert_eq!(collect(&repo, &["--path", "src"])?, [(1, 1, 0)]);

            Ok(())
        }

        #[rstest]
        #[case::moved_in("new", [(1, 3, 0)])]
        #[case::moved_out("old", [(1, 0, 3), (1, 3, 0)])]
        fn move_across_path_counts_one_side(
            #[case] path: &str,
            #[case] expected: impl AsRef<[(u32, u32, u32)]>,
        ) -> Result<()> {
            let repo = TestRepo::new()?;
            repo.write("old/a.txt", "one\ntwo\nthree\n")?;
            repo.commit("2024-01-15T10:00:00+00:00")?;
            fs::create_dir(repo.path().join("new"))?;
            repo.git(&["mv", "old/a.txt", "new/a.txt"])?;
            repo.commit("2024-01-16T10:00:00+00:00")?;

            assert_eq!(collect(&repo, &["--path", path])?, expected.as_ref());

            Ok(())
        }

        #[rstest]
        fn move_within_path_counts_no_lines() -> Result<()> {
            let repo = TestRepo::new()?;
            repo.write("src/a.txt", "one\ntwo\nthree\n")?;
            repo.commit("2024-01-15T10:00:00+00:00")?;
            repo.git(&["mv", "src/a.txt", "src/b.txt"])?;
            repo.commit("2024-01-16T10:00:00+00:00")?;

            assert_eq!(collect(&repo, &["--path", "src"])?, [(1, 0, 0), (1, 3, 0)]);

            Ok(())
        }

        #[rstest]
        fn empty_commit_is_kept_without_path() -> Result<()> {
            let repo = TestRepo::new()?;
            repo.commit("2024-01-15T10:00:00+00:00")?;

            assert_eq!(collect(&repo, &[])?, [(0, 0, 0)]);

            Ok(())
        }

        #[rstest]
        #[case("/src")]
        #[case("../src")]
        #[case("src/../src-old")]
        fn path_outside_the_root_syntax_is_rejected(#[case] path: &str) -> Result<()> {
            let repo = two_directories()?;

            let result = collect(&repo, &["--path", path]);

            assert!(result.is_err_and(|e| matches!(
                e.downcast_ref(),
                Some(Error::Git(e)) if matches!(**e, GitError::PathFilter(_))
            )));

            Ok(())
        }

        #[rstest]
        fn repository_is_found_from_a_subdirectory() -> Result<()> {
            let repo = TestRepo::new()?;
            repo.write("src/deep/a.txt", "a\n")?;
            repo.commit("2024-01-15T10:00:00+00:00")?;
            let mut args = Args::try_parse_from(["inceptool-git-stats"])?;
            args.repo = repo.path().join("src/deep");

            assert_eq!(walk(&args)?.len(), 1);

            Ok(())
        }

        #[rstest]
        #[case("--since", "16 January 2024 00:00", 1)]
        #[case("--until", "2024-1-15", 1)]
        fn bounds_accept_dates_in_other_forms(
            #[case] flag: &str,
            #[case] value: &str,
            #[case] kept: usize,
        ) -> Result<()> {
            let repo = TestRepo::new()?;
            repo.commit("2024-01-15T10:00:00+00:00")?;
            repo.commit("2024-01-16T10:00:00+00:00")?;

            assert_eq!(collect(&repo, &[flag, value])?.len(), kept);

            Ok(())
        }

        #[rstest]
        fn annotated_tag_is_a_revision() -> Result<()> {
            let repo = TestRepo::new()?;
            repo.write("a.txt", "a\n")?;
            repo.commit("2024-01-15T10:00:00+00:00")?;
            repo.git(&["tag", "--annotate", "--message=release", "v1"])?;

            assert_eq!(collect(&repo, &["v1"])?, [(1, 1, 0)]);

            Ok(())
        }

        /// `main` has commits adding 1, 2 and 4 lines; `side` forks after the
        /// first and adds 8.  `v1` is an annotated tag on the first.
        fn forked() -> Result<TestRepo> {
            let repo = TestRepo::new()?;
            repo.write("a.txt", "x\n")?;
            repo.commit("2024-01-15T10:00:00+00:00")?;
            repo.git(&["tag", "--annotate", "--message=release", "v1"])?;
            repo.git(&["switch", "--quiet", "--create", "side"])?;
            repo.write("s.txt", "x\n".repeat(8))?;
            repo.commit("2024-01-16T10:00:00+00:00")?;
            repo.git(&["switch", "--quiet", "main"])?;
            repo.write("b.txt", "x\n".repeat(2))?;
            repo.commit("2024-01-17T10:00:00+00:00")?;
            repo.write("c.txt", "x\n".repeat(4))?;
            repo.commit("2024-01-18T10:00:00+00:00")?;

            Ok(repo)
        }

        #[rstest]
        #[case("HEAD~1..HEAD", &[4])]
        #[case("v1..main", &[4, 2])]
        #[case("v1..", &[4, 2])]
        #[case("side..main", &[4, 2])]
        #[case("main..side", &[8])]
        #[case("main..main", &[])]
        fn range_excludes_what_its_start_reaches(
            #[case] range: &str,
            #[case] insertions: &[u32],
        ) -> Result<()> {
            let repo = forked()?;

            let found: Vec<u32> = collect(&repo, &[range])?.iter().map(|c| c.1).collect();

            assert_eq!(found, insertions);

            Ok(())
        }

        #[rstest]
        #[case("^v1")]
        #[case("side...main")]
        #[case("main^!")]
        #[case("main^@")]
        fn other_range_syntax_is_unsupported(#[case] revision: &str) -> Result<()> {
            let repo = forked()?;

            let result = collect(&repo, &[revision]);

            assert!(result.is_err_and(|e| matches!(
                e.downcast_ref(),
                Some(Error::Git(e)) if matches!(**e, GitError::UnsupportedRevSpec(_))
            )));

            Ok(())
        }
    }

    mod parse_day {
        use super::*;

        /// A Saturday.
        const NOW: &str = "2024-06-15T12:00:00+00:00[UTC]";

        #[rstest]
        #[case("2024-01-05", "2024-01-05")]
        #[case("2024-03-01T23:30:00-05:00", "2024-03-01")]
        #[case("yesterday", "2024-06-14")]
        #[case("last friday", "2024-06-14")]
        #[case("2 weeks ago", "2024-06-01")]
        #[case("1 month ago", "2024-05-15")]
        #[case("@0", "1970-01-01")]
        fn dates_resolve_to_a_day(#[case] input: &str, #[case] day: &str) -> Result<()> {
            let now: ZonedDateTime = NOW.parse()?;

            assert_eq!(
                parse_day("--since", input, &now)?,
                day.parse::<NaiveDate>()?
            );

            Ok(())
        }

        #[rstest]
        #[case("")]
        #[case("nonsense")]
        #[case("2024-13-01")]
        #[case("2024-02-30")]
        fn other_input_is_rejected(#[case] input: &str) -> Result<()> {
            let now: ZonedDateTime = NOW.parse()?;

            let result = parse_day("--since", input, &now);

            assert!(matches!(
                result,
                Err(Error::Git(e)) if matches!(*e, GitError::Date { flag: "--since", .. })
            ));

            Ok(())
        }
    }

    mod local_time {
        use super::*;

        #[rstest]
        #[case::utc(0, "2024-01-15T23:30:00+00:00")]
        #[case::east_into_the_next_day(3_600, "2024-01-16T00:30:00+01:00")]
        #[case::west(-28_800, "2024-01-15T15:30:00-08:00")]
        #[case::offset_of_a_whole_day_is_read_as_utc(86_400, "2024-01-15T23:30:00+00:00")]
        fn is_wall_clock_time_at_the_offset(
            #[case] offset: i32,
            #[case] expected: &str,
        ) -> Result<()> {
            // 2024-01-15 23:30:00 UTC
            let time = gix::date::Time::new(1_705_361_400, offset);

            assert_eq!(local_time(time)?.to_rfc3339(), expected);

            Ok(())
        }

        #[rstest]
        fn instant_beyond_the_calendar_is_rejected() {
            let result = local_time(gix::date::Time::new(i64::MAX, 0));

            assert!(matches!(
                result,
                Err(Error::Git(e)) if matches!(*e, GitError::Timestamp(_))
            ));
        }
    }
}
