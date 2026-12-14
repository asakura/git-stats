//! Command-line argument definitions for `inceptool-git-stats`.
//!
//! Parsed via [`clap`] with the derive API.  All fields map 1-to-1 to the
//! original shell-script flags plus additional quality-of-life options.
//!
//! # Examples
//!
//! ```
//! use inceptool_git_stats::args::Args;
//! use clap::Parser;
//!
//! // Minimal invocation — no filters, current directory.
//! let args = Args::try_parse_from(["inceptool-git-stats"]).unwrap();
//! assert!(args.since.is_none());
//! assert!(args.until.is_none());
//! assert!(args.path.is_none());
//! assert!(args.revision.is_none());
//! ```

use std::path::PathBuf;

use clap::Parser;

/// Per-day git commit statistics.
///
/// Prints a per-day activity table followed by an hour distribution chart.
/// Merge commits are always excluded.
#[derive(Debug, Parser)]
#[command(author, version, about, long_about = None)]
pub struct Args {
    /// Limit to commits on or after this date.
    ///
    /// Accepts `2024-01-31`, ISO 8601 timestamps, `@<unix-seconds>` and
    /// relative forms such as `yesterday`, `last friday` or `2 weeks ago`.
    /// Words that are not understood are ignored in relative forms.  Only the
    /// day is used, and it is compared with the author date of each commit
    /// (`git log --since` uses the committer date).
    #[arg(long, value_name = "DATE")]
    pub since: Option<String>,

    /// Limit to commits on or before this date.
    ///
    /// Same forms as `--since`.  The whole day is included.
    #[arg(long, value_name = "DATE")]
    pub until: Option<String>,

    /// Restrict diff line counts to files under this path or directory.
    ///
    /// The path is relative to the repository root and matches whole
    /// components: `src` covers `src/main.rs` but not `src-old/main.rs`.
    /// Absolute paths and `..` are rejected.  Commits that change nothing under
    /// the path are not counted.
    ///
    /// As with `git log -- <path>`, a file moved into the path counts as added
    /// and one moved out of it as deleted.
    #[arg(long, value_name = "PATH")]
    pub path: Option<PathBuf>,

    /// Git revision, branch, or range to walk from.
    ///
    /// A single revision such as `main`, `HEAD~50` or `v1.0.0`, or a range
    /// `A..B` for the commits reachable from `B` but not from `A`.  `^A` and
    /// `A...B` are not supported.  Defaults to `HEAD`.
    #[arg(value_name = "REVISION")]
    pub revision: Option<String>,

    /// Path to the git repository.
    ///
    /// May point to the working tree, any directory inside it, or a bare or
    /// `.git` directory.  Defaults to the current working directory.
    #[arg(long, value_name = "DIR", default_value = ".")]
    pub repo: PathBuf,

    /// Catppuccin colour flavour for terminal output.
    ///
    /// Colours are 24-bit when `COLORTERM` is `truecolor` or `24bit`, else the
    /// nearest of the 16 ANSI colours.  They are left out when the output is a
    /// pipe or a file.
    #[arg(long, value_name = "FLAVOUR", default_value = "mocha")]
    pub flavour: Flavour,
}

/// Catppuccin colour flavour selector.
///
/// Controls which of the four Catppuccin palettes is used when rendering
/// colours to the terminal.
///
/// # Examples
///
/// ```
/// use inceptool_git_stats::args::Flavour;
/// use clap::Parser;
/// use inceptool_git_stats::args::Args;
///
/// let args = Args::try_parse_from(["inceptool-git-stats", "--flavour", "latte"]).unwrap();
/// assert_eq!(args.flavour, Flavour::Latte);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Flavour {
    /// Catppuccin Latte — the light theme.
    Latte,
    /// Catppuccin Frappé — a soft dark theme.
    Frappe,
    /// Catppuccin Macchiato — a medium dark theme.
    Macchiato,
    /// Catppuccin Mocha — the darkest theme (default).
    Mocha,
}

impl From<Flavour> for catppuccin::Flavor {
    /// Convert a CLI [`Flavour`] selector into the corresponding
    /// [`catppuccin::Flavor`] palette value.
    ///
    /// # Examples
    ///
    /// ```
    /// use inceptool_git_stats::args::Flavour;
    ///
    /// let palette = catppuccin::Flavor::from(Flavour::Mocha);
    /// assert_eq!(palette.name, catppuccin::FlavorName::Mocha);
    /// ```
    fn from(f: Flavour) -> Self {
        match f {
            Flavour::Latte => catppuccin::PALETTE.latte,
            Flavour::Frappe => catppuccin::PALETTE.frappe,
            Flavour::Macchiato => catppuccin::PALETTE.macchiato,
            Flavour::Mocha => catppuccin::PALETTE.mocha,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Args, Flavour};

    use clap::Parser;
    use rstest::rstest;

    mod args {
        use super::*;

        #[rstest]
        fn defaults() -> Result<(), &'static str> {
            let args = Args::try_parse_from(["inceptool-git-stats"]).map_err(|_| "parse failed")?;

            assert!(args.since.is_none());
            assert!(args.until.is_none());
            assert!(args.path.is_none());
            assert!(args.revision.is_none());
            assert_eq!(args.flavour, Flavour::Mocha);

            Ok(())
        }

        #[rstest]
        fn since_and_until() -> Result<(), &'static str> {
            let args = Args::try_parse_from([
                "inceptool-git-stats",
                "--since",
                "2024-01-01",
                "--until",
                "2024-12-31",
            ])
            .map_err(|_| "parse failed")?;

            assert_eq!(args.since.as_deref(), Some("2024-01-01"));
            assert_eq!(args.until.as_deref(), Some("2024-12-31"));

            Ok(())
        }

        #[rstest]
        fn revision_positional() -> Result<(), &'static str> {
            let args = Args::try_parse_from(["inceptool-git-stats", "main"])
                .map_err(|_| "parse failed")?;

            assert_eq!(args.revision.as_deref(), Some("main"));

            Ok(())
        }
    }

    mod flavour {
        use super::*;

        #[rstest]
        #[case("latte", Flavour::Latte)]
        #[case("frappe", Flavour::Frappe)]
        #[case("macchiato", Flavour::Macchiato)]
        #[case("mocha", Flavour::Mocha)]
        fn all_flavours_parse(
            #[case] name: &str,
            #[case] expected: Flavour,
        ) -> Result<(), &'static str> {
            let args = Args::try_parse_from(["inceptool-git-stats", "--flavour", name])
                .map_err(|_| "parse failed")?;

            assert_eq!(args.flavour, expected);

            Ok(())
        }

        #[rstest]
        fn from_mocha_gives_mocha_palette() {
            let flavor = catppuccin::Flavor::from(Flavour::Mocha);

            assert_eq!(flavor.name, catppuccin::FlavorName::Mocha);
        }

        #[rstest]
        fn from_latte_gives_latte_palette() {
            let flavor = catppuccin::Flavor::from(Flavour::Latte);

            assert_eq!(flavor.name, catppuccin::FlavorName::Latte);
        }
    }
}
