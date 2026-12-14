# inceptool-git-stats

Library and binary crate: per-day git commit statistics (gix + polars).

## Code quality standards

### Documentation

- Every module (`mod.rs` or named file) must have a `//!` doc comment with
  at least one runnable `/// ``` ... ```` example.
- Every public function, method, and trait impl must have a doc comment with
  an `# Examples` section containing a runnable example.

#### Numeric expected values in doc examples

Never write a numeric literal in an `assert_eq!` doc example from memory or
estimation. Every concrete value — floating-point, integer, or string
containing one — must be obtained by running the code first:

```
cargo test --doc 2>&1 | grep 'left\|right'
```

Use that output to copy the actual value into the assertion. A plausible-
looking number that was not run is indistinguishable from a fabricated one and
will silently mis-specify the behaviour.

When the expected value is derived from a formula, add a brief inline comment
showing the computation so a future reader can verify it without running the
binary:

```rust
// 100_000 / (996.0 kg/m³ × 9.80665 m/s²)
assert_eq!(env.water_density(), MetersPerBar::new(10.238_114_588_131_81));
```

### Tests

- Tests are colocated (`#[cfg(test)] mod tests { ... }` in the same file).
- Every test function uses `#[rstest]`, even single-case tests with no
  parameters.
- Nest tests in submodules named after the item under test
  (`mod display { ... }`, `mod from_str { ... }`), in source order.
- Within a submodule: happy path first, then error/edge cases.
- No duplicate tests: don't re-assert behaviour already covered by a
  lower-level unit.
- `Option` → `Result` in tests: `opt.ok_or_else(|| eyre!("..."))` with `?`.
  No `.unwrap()` on `Option`.
- `Result` in tests: use `?` directly. For `()` error types, return
  `Result<()>` (not the `color_eyre::Result` alias). Never `.ok()` a
  `Result`.

### Error handling

- No `.unwrap()`, `.expect()`, or panicking variants in library code —
  propagate with `?`.
- Every fallible public API returns `Result<T, E>` with a concrete error type
  (not `Box<dyn Error>` or `anyhow::Error`).
- Error types use `thiserror::Error`. Each module boundary owns one error enum
  consolidating its errors (see `src/error.rs`).
- Errors form a tree: module-level enums wrap lower-level errors via `#[from]`
  or `map_err`, so each layer imports one type.
- `.unwrap()` is allowed only in doc examples (`/// ``` ... ````) where panic
is the right signal. Unit tests (`#[cfg(test)]`) must use
`?`or explicit
`assert!(result.is_ok())`/`assert_eq!(result, Err(...))`— never `.unwrap()`.

### `mod` and `use` organisation

**Module declarations** (`mod foo;`, `pub mod foo;`) come first, before all
`use` statements.

**Re-exports** (`pub use self::…`) follow module declarations, before private
imports.

**Import groups** — separate each group with one blank line, in this order:

1. `use super::…` — parent-module items
2. `use crate::…` — crate-internal items
3. Third-party crates
4. `use std::…` — standard library

**Compaction** — multiple `use` statements sharing the same leading path are
merged into one braced form:

```rust
// good
use super::{ActionError, error::ParseError};
use std::{fmt, str::FromStr};

// bad — unmerged
use super::ActionError;
use super::error::ParseError;
```

Use `self::` on every `pub use` re-export (`pub use self::foo::Bar`).

**Inside `mod tests`** — follow the same four-group order. Place group-level
imports at the top of `mod tests` rather than repeating them in every
submodule. Each submodule only re-imports via `use super::*;`.

## Crate-specific notes

- Never compute dates or times by hand. Use `chrono`, which Polars takes
  directly; `gix` timestamps are converted once, in `git::local_time`.
- Errors: `thiserror` in the library, `anyhow` in the binary only. A library
  error message never repeats its cause; mark the cause `#[source]` and the
  binary prints the chain.
- The crate has a library (`src/lib.rs`) and a thin binary (`src/main.rs`).
  Logic belongs in the library so that doc examples and tests reach it.
- `std::process::exit` is denied by the `exit` clippy lint; use
  `main() -> std::process::ExitCode` instead.
- `eprintln!` / `println!` are denied; write to `anstream::stdout()` /
  `anstream::stderr()` via `writeln!`.
- The `Error` enum boxes its inner variants (`Box<GitError>` etc.) to satisfy
  the `result_large_err` clippy lint. Use `From<SubError> for Error`
  (already implemented) so `?` handles boxing automatically.
