//! Command-line entry point for `inceptool-git-stats`.
//!
//! Parses the arguments, runs the pipeline from the library crate and reports
//! errors on stderr.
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
        Err(e) if e.is_broken_pipe() => ExitCode::SUCCESS,
        Err(e) => {
            let mut stderr = anstream::stderr();
            let _ = writeln!(stderr, "error: {e}");

            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Error> {
    let args = Args::parse();

    let commit_stats = git::collect_stats(&args)?;
    let rows = stats::daily_rows(&commit_stats)?;
    let dist = stats::hour_distribution(&commit_stats);

    let renderer = Renderer::new(args.flavour);
    let mut out = anstream::stdout();

    renderer.render(&mut out, &rows, &dist)?;

    Ok(())
}
