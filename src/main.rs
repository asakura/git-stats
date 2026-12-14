//! Command-line entry point for `inceptool-git-stats`.
//!
//! Parses the arguments, runs the pipeline from the library crate and reports
//! errors, with their causes, on stderr.
//!
//! ```sh
//! inceptool-git-stats --since 2024-01-01
//! ```

use inceptool_git_stats::{args::Args, error::Error, git, render::Renderer, stats};

use clap::Parser;

use std::{io::Write as _, process::ExitCode};

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        // The reader has all it wanted, e.g. `inceptool-git-stats | head`.
        Err(e) if is_broken_pipe(&e) => ExitCode::SUCCESS,
        Err(e) => {
            let mut stderr = anstream::stderr();
            let _ = writeln!(stderr, "error: {e:#}");

            ExitCode::FAILURE
        }
    }
}

/// Whether the failure is only that the reader closed the pipe.
fn is_broken_pipe(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<Error>()
        .is_some_and(Error::is_broken_pipe)
}

fn run() -> anyhow::Result<()> {
    let args = Args::parse();

    let commit_stats = git::collect_stats(&args)?;
    let rows = stats::daily_rows(&commit_stats)?;
    let dist = stats::hour_distribution(&commit_stats);

    let renderer = Renderer::new(args.flavour);
    let mut out = anstream::stdout();

    renderer.render(&mut out, &rows, &dist)?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Error, is_broken_pipe};

    use rstest::rstest;

    use std::io::ErrorKind;

    mod is_broken_pipe {
        use super::*;

        #[rstest]
        #[case::closed_reader(ErrorKind::BrokenPipe, true)]
        #[case::other_io_error(ErrorKind::PermissionDenied, false)]
        fn sees_through_anyhow(#[case] kind: ErrorKind, #[case] expected: bool) {
            let error = anyhow::Error::from(Error::from(std::io::Error::from(kind)));

            assert_eq!(is_broken_pipe(&error), expected);
        }
    }
}
