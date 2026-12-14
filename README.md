# inceptool-git-stats

[![CI](https://github.com/asakura/git-stats/actions/workflows/ci.yml/badge.svg)](https://github.com/asakura/git-stats/actions/workflows/ci.yml)
[![Coverage](https://img.shields.io/endpoint?url=https://asakura.github.io/git-stats/coverage.json)](https://asakura.github.io/git-stats/)
[![cargo-deny](https://img.shields.io/endpoint?url=https://asakura.github.io/git-stats/cargo-deny.json)](https://asakura.github.io/git-stats/)

Per-day git commit statistics: insertions, deletions, churn, and rolling
averages — rendered with Catppuccin colours. The colours are 24-bit when
`COLORTERM` is `truecolor` or `24bit`, else the nearest of the 16 ANSI colours.

## Installation

```sh
cargo install inceptool-git-stats
```

Each [release](https://github.com/asakura/git-stats/releases) also has static
Linux binaries for x86_64 and aarch64.

The crate was published as `dps-git-stats` before 1.0.0. Remove that one with
`cargo uninstall dps-git-stats`.

## Usage

```text
USAGE: inceptool-git-stats [OPTIONS] [REVISION]

ARGS:
  [REVISION]          A revision or a range A..B [default: HEAD]

OPTIONS:
  --since <DATE>      Limit to commits authored on or after DATE: 2024-01-31,
                      an ISO 8601 timestamp, or e.g. "2 weeks ago"
  --until <DATE>      Limit to commits authored on or before DATE
  --path  <PATH>      Restrict diff counts to this file or directory, from the
                      repository root
  --repo  <DIR>       Repository, or any directory inside it [default: .]
  --flavour <NAME>    latte | frappe | macchiato | mocha  [default: mocha]
  -h, --help
  -V, --version
```

## What is counted

The numbers follow `git log --no-merges --numstat`:

- Merge commits are left out.
- A binary file is a changed file with no lines. `.gitattributes` is not
  consulted.
- A submodule update is one line removed and one added.
- A renamed file counts only the lines that changed. With `--path`, moving a
  file into the path adds its lines and moving it out deletes them.

Days are the author's local date. `--since` and `--until` compare with that date
too, while `git log` compares them with the committer date.

## Output

### Per-day table

| column    | description                                                   |
|-----------|---------------------------------------------------------------|
| date      | Author's local date (YYYY-MM-DD)                              |
| commits   | Non-merge commit count                                        |
| +lines    | Lines inserted                                                |
| -lines    | Lines deleted                                                 |
| total     | Net line delta (positive = grew, negative = shrunk)           |
| files     | File-change events                                            |
| avg_l/c   | Average lines touched per commit                              |
| churn%    | Deletion-to-insertion ratio × 100                             |
| roll7     | Rolling 7-active-day average of the net delta                 |
| cum+      | Cumulative insertions                                         |
| cum-      | Cumulative deletions                                          |
| cum_total | Cumulative net delta                                          |

### Hour distribution

Commit counts bucketed by author's local hour (00–23), scaled bar chart.
The peak 3-hour window is highlighted.

### Analysis

- **Peak coding window** — 3-hour band with most commits; it may wrap past
  midnight.
- **Anomalous days** — days with a net delta more than 2σ from the mean.
- **Active weeks** — number of ISO calendar weeks with at least one commit.

## Building

```sh
cargo build --release
```

The binary is written to `target/release/inceptool-git-stats`.

With Nix:

```sh
nix build            # native binary in result/bin/inceptool-git-stats
nix develop          # dev shell with the pinned toolchain and tools
```

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.
