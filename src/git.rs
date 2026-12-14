//! Git repository traversal using [`gix`].
//!
//! Walks the commit graph from the given revision (defaulting to `HEAD`),
//! skipping merge commits, and collects per-commit statistics: author date,
//! hour, line insertions, line deletions, and files changed.
//!
//! ```no_run
//! use inceptool_git_stats::args::Args;
//! use inceptool_git_stats::git::collect_stats;
//! use clap::Parser;
//!
//! let args = Args::try_parse_from(["inceptool-git-stats"]).unwrap();
//! let stats = collect_stats(&args).unwrap();
//! assert!(stats.iter().all(|s| s.files_changed > 0 || s.insertions == 0));
//! ```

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

const SECS_PER_DAY: i64 = 86_400;
const SECS_PER_HOUR: i64 = 3_600;

/// How far into a file git looks for a NUL byte before calling it binary.
const BINARY_SNIFF_LEN: usize = 8_000;

/// Raw per-commit statistics extracted from the repository.
///
/// One value is produced for each non-merge commit that passes the date and
/// path filters in [`collect_stats`].  The diff counts reflect only the files
/// that match `args.path` (all files when `args.path` is `None`).
///
/// # Examples
///
/// ```
/// use inceptool_git_stats::git::CommitStat;
///
/// let s = CommitStat {
///     date: "2024-06-01".into(),
///     hour: 14,
///     insertions: 42,
///     deletions: 7,
///     files_changed: 3,
/// };
/// assert_eq!(s.insertions - s.deletions, 35);
/// ```
#[derive(Debug, Clone)]
pub struct CommitStat {
    /// Author date in `YYYY-MM-DD` format.
    pub date: String,
    /// Author local hour of day (`0`–`23`).
    pub hour: u8,
    /// Lines inserted by this commit.
    pub insertions: u32,
    /// Lines deleted by this commit.
    pub deletions: u32,
    /// Number of files changed by this commit.
    pub files_changed: u32,
}

/// Collect per-commit statistics from the repository described by `args`.
///
/// Merge commits (more than one parent) are skipped.  If `args.revision` is
/// set the walk starts from that rev-spec, and for a range `A..B` it covers the
/// commits reachable from `B` but not from `A`; otherwise it starts from `HEAD`.
/// If `args.path` is set only file changes at or under that path are counted,
/// and commits with none are left out; it is relative to the repository root.
///
/// # Errors
///
/// Returns [`Error::Git`] if the repository cannot be opened, `args.since` or
/// `args.until` is not a date, `args.path` is
/// absolute or contains `..`, the revision cannot be resolved, or the commit
/// graph cannot be walked.
///
/// # Examples
///
/// ```no_run
/// use inceptool_git_stats::args::Args;
/// use inceptool_git_stats::git::collect_stats;
/// use clap::Parser;
///
/// let args = Args::try_parse_from(["inceptool-git-stats", "--since", "2024-01-01"]).unwrap();
/// let stats = collect_stats(&args).unwrap();
///
/// for s in &stats {
///     assert!(s.date.as_str() >= "2024-01-01");
/// }
/// ```
pub fn collect_stats(args: &Args) -> Result<Vec<CommitStat>, Error> {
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

    let walk = repo
        .rev_walk([tip])
        .sorting(Sorting::ByCommitTime(CommitTimeOrder::NewestFirst))
        .with_hidden(hidden)
        .all()
        .map_err(GitError::Walk)?;

    let mut stats = Vec::new();

    for info in walk {
        let info = info.map_err(GitError::WalkIter)?;
        let commit = repo
            .find_object(info.id)
            .map_err(GitError::Object)?
            .try_into_commit()
            .map_err(GitError::ObjectKind)?;

        // Collect parent IDs in one pass to avoid decoding the commit twice.
        let parent_ids: Vec<gix::ObjectId> = commit.parent_ids().map(gix::Id::detach).collect();

        if parent_ids.len() > 1 {
            continue; // skip merge commits
        }

        let author = commit.author().map_err(GitError::Decode)?;
        let time = author.time().map_err(GitError::Decode)?;
        // Shift by the author's UTC offset to get their wall-clock time.
        let (date, hour) = format_time(time.seconds + i64::from(time.offset));

        if !date_in_range(&date, since.as_deref(), until.as_deref()) {
            continue;
        }

        let new_tree = commit.tree().map_err(GitError::Tree)?;

        let old_tree = parent_ids
            .first()
            .copied()
            .map(|pid| -> Result<gix::Tree<'_>, Error> {
                let tree = repo
                    .find_object(pid)
                    .map_err(GitError::Object)?
                    .try_into_commit()
                    .map_err(GitError::ObjectKind)?
                    .tree()
                    .map_err(GitError::Tree)?;
                Ok(tree)
            })
            .transpose()?;

        let changes = repo
            .diff_tree_to_tree(old_tree.as_ref(), Some(&new_tree), None)
            .map_err(GitError::TreeDiff)?;

        let (files_changed, insertions, deletions) = count_changes(&repo, &changes, &path_filter)?;

        if !path_filter.is_empty() && files_changed == 0 {
            continue;
        }

        stats.push(CommitStat {
            date,
            hour,
            insertions,
            deletions,
            files_changed,
        });
    }

    Ok(stats)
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

/// Turn the value of `--since` or `--until` into a `YYYY-MM-DD` day.
///
/// Relative forms are resolved against `now`; a timestamp with its own offset
/// gives the day in that offset.
///
/// # Errors
///
/// Returns [`GitError::Date`] if `input` is not a date.
fn parse_day(flag: &'static str, input: &str, now: &ZonedDateTime) -> Result<String, Error> {
    let time = gix::date::parse(input, Some(now.clone())).map_err(|_| GitError::Date {
        flag,
        value: input.to_owned(),
    })?;

    Ok(format_time(time.seconds + i64::from(time.offset)).0)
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

/// Format seconds since the Unix epoch into `(YYYY-MM-DD, hour)`.
///
/// The date is in the Gregorian calendar and the hour is 0–23.  No time zone is
/// applied: for wall-clock time somewhere else, add its UTC offset in seconds
/// to the timestamp first, as [`collect_stats`] does with the author's.
///
/// # Examples
///
/// ```
/// use inceptool_git_stats::git::format_time;
///
/// assert_eq!(format_time(0), ("1970-01-01".into(), 0u8));
/// assert_eq!(format_time(1_705_328_920), ("2024-01-15".into(), 14u8));
///
/// // Last second of 1970-01-01
/// let (date, hour) = format_time(86399);
/// assert_eq!(date, "1970-01-01");
/// assert_eq!(hour, 23u8);
/// ```
#[must_use]
pub fn format_time(unix_secs: i64) -> (String, u8) {
    let hour = (unix_secs.rem_euclid(SECS_PER_DAY) / SECS_PER_HOUR) as u8;
    let (y, m, d) = days_to_ymd(unix_secs.div_euclid(SECS_PER_DAY) as i32);

    (format!("{y:04}-{m:02}-{d:02}"), hour)
}

/// Convert days since Unix epoch (1970-01-01) to `(year, month, day)`.
///
/// Algorithm: <https://howardhinnant.github.io/date_algorithms.html#civil_from_days>.
const fn days_to_ymd(z: i32) -> (i32, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u32;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i32 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };

    (y, m, d)
}

/// Return `true` if `date` (YYYY-MM-DD) falls within the optional
/// `[since, until]` window.
///
/// Comparison is purely lexicographic, which is correct for ISO 8601 date
/// strings.  Both bounds are inclusive.  A `None` bound means unbounded.
///
/// # Examples
///
/// ```
/// use inceptool_git_stats::git::date_in_range;
///
/// assert!( date_in_range("2024-06-15", None, None));
/// assert!( date_in_range("2024-01-01", Some("2024-01-01"), None));
/// assert!(!date_in_range("2023-12-31", Some("2024-01-01"), None));
/// assert!( date_in_range("2024-12-31", None, Some("2024-12-31")));
/// assert!(!date_in_range("2025-01-01", None, Some("2024-12-31")));
/// assert!( date_in_range("2024-06-15", Some("2024-01-01"), Some("2024-12-31")));
/// assert!(!date_in_range("2023-01-01", Some("2024-01-01"), Some("2024-12-31")));
/// ```
#[must_use]
pub fn date_in_range(date: &str, since: Option<&str>, until: Option<&str>) -> bool {
    if let Some(s) = since
        && date < s
    {
        return false;
    }

    if let Some(u) = until
        && date > u
    {
        return false;
    }

    true
}

#[cfg(test)]
mod tests {
    use super::{collect_stats, date_in_range, days_to_ymd, format_time, parse_day};

    use crate::{args::Args, error::Error, testing::TestRepo};

    use clap::Parser;
    use color_eyre::Result;
    use gix::date::ZonedDateTime;
    use rstest::rstest;

    use std::{error::Error as _, fs};

    /// `(files_changed, insertions, deletions)` per commit, newest first.
    fn collect(repo: &TestRepo, extra: &[&str]) -> Result<Vec<(u32, u32, u32)>> {
        let mut args = Args::try_parse_from(std::iter::once(&"inceptool-git-stats").chain(extra))?;
        args.repo = repo.path().to_path_buf();

        Ok(collect_stats(&args)?
            .iter()
            .map(|s| (s.files_changed, s.insertions, s.deletions))
            .collect())
    }

    mod collect_stats {
        use super::*;

        #[rstest]
        fn unknown_revision_keeps_its_cause() -> Result<()> {
            let repo = TestRepo::new()?;
            repo.commit("2024-01-15T10:00:00+00:00")?;
            let mut args = Args::try_parse_from(["inceptool-git-stats", "no-such-branch"])?;
            args.repo = repo.path().to_path_buf();

            assert!(matches!(
                collect_stats(&args),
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
        #[case("2024-01-15T23:30:00-05:00", "2024-01-15", 23)]
        #[case("2024-01-16T00:30:00+09:00", "2024-01-16", 0)]
        #[case("2024-01-15T10:45:00+05:45", "2024-01-15", 10)]
        fn date_and_hour_are_local_to_the_author(
            #[case] authored: &str,
            #[case] date: &str,
            #[case] hour: u8,
        ) -> Result<()> {
            let repo = TestRepo::new()?;
            repo.commit(authored)?;
            let mut args = Args::try_parse_from(["inceptool-git-stats"])?;
            args.repo = repo.path().to_path_buf();

            let stats = collect_stats(&args)?;

            assert_eq!(
                stats
                    .iter()
                    .map(|s| (s.date.as_str(), s.hour))
                    .collect::<Vec<_>>(),
                [(date, hour)]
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

            assert!(result.is_err_and(|e| e.to_string().contains("invalid --path")));

            Ok(())
        }

        #[rstest]
        fn repository_is_found_from_a_subdirectory() -> Result<()> {
            let repo = TestRepo::new()?;
            repo.write("src/deep/a.txt", "a\n")?;
            repo.commit("2024-01-15T10:00:00+00:00")?;
            let mut args = Args::try_parse_from(["inceptool-git-stats"])?;
            args.repo = repo.path().join("src/deep");

            assert_eq!(collect_stats(&args)?.len(), 1);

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

            assert!(result.is_err_and(|e| e.to_string().contains("unsupported revision")));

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

            assert_eq!(parse_day("--since", input, &now)?, day);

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

            assert!(result.is_err_and(|e| e.to_string().contains("invalid --since date")));

            Ok(())
        }
    }

    mod days_to_ymd {
        use super::*;

        #[rstest]
        #[case(0,     (1970, 1,  1))]
        #[case(1,     (1970, 1,  2))]
        #[case(365,   (1971, 1,  1))]
        #[case(18628, (2021, 1,  1))]
        fn known_dates(#[case] days: i32, #[case] expected: (i32, u32, u32)) {
            assert_eq!(days_to_ymd(days), expected);
        }

        #[rstest]
        fn epoch_minus_one() {
            assert_eq!(days_to_ymd(-1), (1969, 12, 31));
        }
    }

    mod format_time {
        use super::*;

        #[rstest]
        fn epoch() {
            assert_eq!(format_time(0), ("1970-01-01".into(), 0u8));
        }

        #[rstest]
        fn known_timestamp() {
            // 2024-01-15 14:32:00 UTC → 1705328920
            assert_eq!(format_time(1_705_328_920), ("2024-01-15".into(), 14u8));
        }

        #[rstest]
        fn midnight_boundary() {
            let (date, hour) = format_time(86399);
            assert_eq!(date, "1970-01-01");
            assert_eq!(hour, 23u8);
        }

        #[rstest]
        fn before_the_epoch() {
            assert_eq!(format_time(-1), ("1969-12-31".into(), 23u8));
        }
    }

    mod date_in_range {
        use super::*;

        #[rstest]
        fn no_bounds() {
            assert!(date_in_range("2024-06-01", None, None));
        }

        #[rstest]
        fn after_since() {
            assert!(date_in_range("2024-06-01", Some("2024-01-01"), None));
        }

        #[rstest]
        fn before_since_excluded() {
            assert!(!date_in_range("2023-12-31", Some("2024-01-01"), None));
        }

        #[rstest]
        fn on_since_boundary_included() {
            assert!(date_in_range("2024-01-01", Some("2024-01-01"), None));
        }

        #[rstest]
        fn before_until() {
            assert!(date_in_range("2024-06-01", None, Some("2024-12-31")));
        }

        #[rstest]
        fn after_until_excluded() {
            assert!(!date_in_range("2025-01-01", None, Some("2024-12-31")));
        }

        #[rstest]
        fn on_until_boundary_included() {
            assert!(date_in_range("2024-12-31", None, Some("2024-12-31")));
        }

        #[rstest]
        fn within_both_bounds() {
            assert!(date_in_range(
                "2024-06-15",
                Some("2024-01-01"),
                Some("2024-12-31")
            ));
        }

        #[rstest]
        fn outside_both_bounds() {
            assert!(!date_in_range(
                "2023-01-01",
                Some("2024-01-01"),
                Some("2024-12-31")
            ));
        }
    }
}
