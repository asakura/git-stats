//! `inceptool-git-stats` — per-day git commit statistics.
//!
//! Walks the commit graph with [`gix`], aggregates with [`polars`], and
//! renders a coloured table plus an hour distribution chart via
//! [`anstream`].
//!
//! # Quick start
//!
//! ```rust
//! // Parse the CLI args without actually running (no real repo needed).
//! use clap::Parser;
//! use inceptool_git_stats::args::Args;
//!
//! let args = Args::try_parse_from(["inceptool-git-stats", "--since", "2024-01-01"]).unwrap();
//! assert_eq!(args.since.as_deref(), Some("2024-01-01"));
//! ```

#![cfg_attr(
    test,
    expect(
        clippy::panic_in_result_fn,
        reason = "Tests legitimately combine Result return types with panic-inducing assertions"
    )
)]

pub mod args;
pub mod error;
pub mod git;
pub mod render;
pub mod stats;

#[cfg(test)]
mod testing;
