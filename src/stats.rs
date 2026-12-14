//! Statistics computation via [`polars`].
//!
//! Takes raw per-commit data from [`crate::git`] and produces one [`DayRow`]
//! per active day, sorted by date.  Polars stays inside this module.
//!
//! ```
//! use inceptool_git_stats::stats::daily_rows;
//! assert!(daily_rows(&[]).unwrap().is_empty());
//! ```

// polars re-exports a web of interconnected traits (.lazy(), Series::new, …);
// the glob is the idiomatic import style and avoids fragile per-trait listings.
use chrono::{NaiveDate, Timelike as _};
use polars::prelude::*;

use crate::error::{Error, StatsError};
use crate::git::CommitStat;

/// Rolling-window width used by [`build_frame`] and documented in the `roll7` column.
const ROLLING_WINDOW_DAYS: usize = 7;

/// Peak-hour window width shared with [`crate::render`].
pub const PEAK_WINDOW: u32 = 3;

/// Column extractor: casts a [`DataFrame`] column to `$dtype` and collects it
/// into a `Vec<$T>`, rejecting nulls.
macro_rules! get_col {
    ($df:expr, $name:expr, $dtype:ident, $accessor:ident, $T:ty) => {{
        let name: &str = $name;
        $df.column(name)
            .map_err(StatsError::Polars)?
            .cast(&polars::prelude::DataType::$dtype)
            .map_err(StatsError::Polars)?
            .$accessor()
            .map_err(StatsError::Polars)?
            .iter()
            .map(|v| {
                v.ok_or_else(|| Error::Stats(StatsError::MissingColumn(name.to_owned()).into()))
            })
            .collect::<Result<Vec<$T>, Error>>()
    }};
}

/// Totals for one active day.
///
/// # Examples
///
/// ```
/// use inceptool_git_stats::git::CommitStat;
/// use inceptool_git_stats::stats::daily_rows;
///
/// let rows = daily_rows(&[CommitStat {
///     authored: "2024-01-15T10:00:00+00:00".parse().unwrap(),
///     insertions: 120,
///     deletions: 30,
///     files_changed: 5,
/// }])
/// .unwrap();
/// assert_eq!(rows[0].total, 90); // 120 - 30
/// ```
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DayRow {
    /// Calendar date, as the authors saw it.
    pub date: NaiveDate,
    /// Non-merge commit count.
    pub commits: u32,
    /// Lines inserted.
    pub ins: u32,
    /// Lines deleted.
    pub del: u32,
    /// Net line delta (`ins - del`).
    pub total: i64,
    /// File-change events.
    pub files: u32,
    /// Average lines touched per commit.
    pub avg_lc: f64,
    /// Deletion-to-insertion ratio × 100.
    pub churn_pct: f64,
    /// Rolling 7-active-day average of `total`.
    pub roll7: f64,
    /// Cumulative insertions.
    pub cum_ins: i64,
    /// Cumulative deletions.
    pub cum_del: i64,
    /// Cumulative net delta.
    pub cum_total: i64,
}

/// Aggregate raw commit statistics into one [`DayRow`] per day, oldest first.
///
/// # Errors
///
/// Returns [`Error::Stats`] on any Polars error.
///
/// # Examples
///
/// ```
/// use inceptool_git_stats::git::CommitStat;
/// use inceptool_git_stats::stats::daily_rows;
///
/// let stats = vec![CommitStat {
///     authored: "2024-01-15T10:00:00+00:00".parse().unwrap(),
///     insertions: 120,
///     deletions: 30,
///     files_changed: 5,
/// }];
/// let rows = daily_rows(&stats).unwrap();
/// assert_eq!(rows.len(), 1);
/// ```
pub fn daily_rows(stats: &[CommitStat]) -> Result<Vec<DayRow>, Error> {
    if stats.is_empty() {
        return Ok(Vec::new());
    }

    let df = build_frame(stats)?;

    let dates = get_date_col(&df, "date")?;
    let commits = get_col!(df, "commits", UInt32, u32, u32)?;
    let ins = get_col!(df, "ins", UInt32, u32, u32)?;
    let del = get_col!(df, "del", UInt32, u32, u32)?;
    let total = get_col!(df, "total", Int64, i64, i64)?;
    let files = get_col!(df, "files", UInt32, u32, u32)?;
    let avg_lc = get_col!(df, "avg_lc", Float64, f64, f64)?;
    let churn_pct = get_col!(df, "churn_pct", Float64, f64, f64)?;
    let roll7 = get_col!(df, "roll7", Float64, f64, f64)?;
    let cum_ins = get_col!(df, "cum_ins", Int64, i64, i64)?;
    let cum_del = get_col!(df, "cum_del", Int64, i64, i64)?;
    let cum_total = get_col!(df, "cum_total", Int64, i64, i64)?;

    Ok(dates
        .iter()
        .enumerate()
        .map(|(i, &date)| DayRow {
            date,
            commits: commits[i],
            ins: ins[i],
            del: del[i],
            total: total[i],
            files: files[i],
            avg_lc: avg_lc[i],
            churn_pct: churn_pct[i],
            roll7: roll7[i],
            cum_ins: cum_ins[i],
            cum_del: cum_del[i],
            cum_total: cum_total[i],
        })
        .collect())
}

/// Build the per-day aggregated [`DataFrame`] from raw commit statistics.
///
/// `stats` must not be empty.
fn build_frame(stats: &[CommitStat]) -> Result<DataFrame, Error> {
    // Single pass over stats to build the four input columns.
    let capacity = stats.len();
    let mut ins = Vec::<u32>::with_capacity(capacity);
    let mut del = Vec::<u32>::with_capacity(capacity);
    let mut files = Vec::<u32>::with_capacity(capacity);

    for s in stats {
        ins.push(s.insertions);
        del.push(s.deletions);
        files.push(s.files_changed);
    }

    let mut raw = df!(
        "ins"   => &ins,
        "del"   => &del,
        "files" => &files,
    )
    .map_err(StatsError::Polars)?;
    let dates = stats.iter().map(|s| s.authored.date_naive());
    raw.with_column(date_column(dates))
        .map_err(StatsError::Polars)?;

    // Aggregate by date.
    let by_day = raw
        .lazy()
        .group_by([col("date")])
        .agg([
            col("ins").sum().alias("ins"),
            col("del").sum().alias("del"),
            col("files").sum().alias("files"),
            col("ins").count().alias("commits"),
        ])
        .sort(["date"], SortMultipleOptions::default())
        .collect()
        .map_err(StatsError::Polars)?;

    // Derived columns — cast to Int64 before subtraction to avoid u32 underflow.
    let with_derived = by_day
        .lazy()
        .with_columns([
            (col("ins").cast(DataType::Int64) - col("del").cast(DataType::Int64)).alias("total"),
            ((col("ins").cast(DataType::Float64) + col("del").cast(DataType::Float64))
                / col("commits").cast(DataType::Float64))
            .alias("avg_lc"),
            (col("del").cast(DataType::Float64) * lit(100.0_f64)
                / col("ins")
                    .cast(DataType::Float64)
                    .clip(lit(1.0_f64), lit(f64::MAX)))
            .alias("churn_pct"),
        ])
        .collect()
        .map_err(StatsError::Polars)?;

    // Rolling active-day average (over active days, not calendar days).
    let roll7 = rolling_mean_active_days(&with_derived, "total", ROLLING_WINDOW_DAYS)?;

    // Cumulative columns — Int64 to avoid overflow on large repos.
    let mut with_cum = with_derived
        .lazy()
        .with_columns([
            col("ins")
                .cast(DataType::Int64)
                .cum_sum(false)
                .alias("cum_ins"),
            col("del")
                .cast(DataType::Int64)
                .cum_sum(false)
                .alias("cum_del"),
            col("total")
                .cast(DataType::Int64)
                .cum_sum(false)
                .alias("cum_total"),
        ])
        .collect()
        .map_err(StatsError::Polars)?;

    with_cum
        .with_column(Series::new("roll7".into(), roll7).into())
        .map_err(StatsError::Polars)?;

    Ok(with_cum)
}

/// Build per-hour commit counts as `Vec<(hour, count)>` sorted by hour.
///
/// Uses a simple 24-slot counter — no Polars involved.  Only hours with at
/// least one commit are included in the result.
///
/// # Examples
///
/// ```
/// use inceptool_git_stats::stats::hour_distribution;
/// assert!(hour_distribution(&[]).is_empty());
/// ```
#[must_use]
pub fn hour_distribution(stats: &[CommitStat]) -> Vec<(u32, u32)> {
    let mut slots = [0u32; 24];

    for s in stats {
        slots[s.authored.hour() as usize] += 1;
    }

    slots
        .into_iter()
        .enumerate()
        .filter(|(_, c)| *c > 0)
        .map(|(h, c)| (h as u32, c))
        .collect()
}

/// Map a `(hour, count)` distribution into a 24-slot array.
///
/// Hours outside `0..24` are silently ignored.  Used by both
/// [`analysis::peak_hour_band`] and [`crate::render`].
///
/// # Examples
///
/// ```
/// use inceptool_git_stats::stats::hours_to_slots;
///
/// let slots = hours_to_slots(&[(10, 5), (24, 1)]);
/// assert_eq!(slots[10], 5);
/// assert_eq!(slots.iter().sum::<u32>(), 5);
/// ```
#[must_use]
pub fn hours_to_slots(dist: &[(u32, u32)]) -> [u32; 24] {
    let mut slots = [0u32; 24];

    for &(h, c) in dist {
        if (h as usize) < 24 {
            slots[h as usize] = c;
        }
    }

    slots
}

/// Compute a rolling mean over the last `window` *active* rows.
fn rolling_mean_active_days(
    df: &DataFrame,
    col_name: &str,
    window: usize,
) -> Result<Vec<f64>, Error> {
    let values: Vec<i64> = df
        .column(col_name)
        .map_err(StatsError::Polars)?
        .cast(&DataType::Int64)
        .map_err(StatsError::Polars)?
        .i64()
        .map_err(StatsError::Polars)?
        .iter()
        .map(|v| v.unwrap_or(0))
        .collect();

    Ok(values
        .iter()
        .enumerate()
        .map(|(i, _)| {
            let start = i.saturating_sub(window - 1);
            let slice = &values[start..=i];

            slice.iter().sum::<i64>() as f64 / slice.len() as f64
        })
        .collect())
}

/// A `date` column of Polars' own date type.
fn date_column(dates: impl Iterator<Item = NaiveDate>) -> Column {
    DateChunked::from_naive_date("date".into(), dates).into_column()
}

/// Date column extractor, rejecting nulls.
fn get_date_col(df: &DataFrame, name: &str) -> Result<Vec<NaiveDate>, Error> {
    df.column(name)
        .map_err(StatsError::Polars)?
        .date()
        .map_err(StatsError::Polars)?
        .as_date_iter()
        .map(|v| v.ok_or_else(|| Error::Stats(StatsError::MissingColumn(name.to_owned()).into())))
        .collect()
}

/// Extension points for future statistical analysis.
///
/// Each function takes the rows produced by [`daily_rows`] and returns a
/// derived result.
pub mod analysis {
    use super::DayRow;

    use crate::error::{Error, StatsError};

    use polars::prelude::*;

    use std::cmp::Reverse;

    /// Totals for one ISO week.
    ///
    /// # Examples
    ///
    /// ```
    /// use inceptool_git_stats::stats::analysis::WeekRow;
    ///
    /// let week = WeekRow {
    ///     year: 2024,
    ///     week: 3,
    ///     commits: 1,
    ///     ins: 2,
    ///     del: 0,
    ///     total: 2,
    /// };
    /// assert_eq!(week.total, 2);
    /// ```
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct WeekRow {
        /// ISO week-numbering year.
        pub year: i32,
        /// ISO week number (1–53).
        pub week: u32,
        /// Non-merge commit count.
        pub commits: u32,
        /// Lines inserted.
        pub ins: u32,
        /// Lines deleted.
        pub del: u32,
        /// Net line delta (`ins - del`).
        pub total: i64,
    }

    /// Identify days where `total` deviates more than `sigma_threshold`
    /// standard deviations from the mean.
    ///
    /// Returns the anomalous rows, or an empty list when none exist.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Stats`] on any Polars error.
    ///
    /// # Examples
    ///
    /// ```
    /// use inceptool_git_stats::stats::analysis::anomalous_days;
    ///
    /// assert!(anomalous_days(&[], 2.0).unwrap().is_empty());
    /// ```
    pub fn anomalous_days(rows: &[DayRow], sigma_threshold: f64) -> Result<Vec<DayRow>, Error> {
        if rows.is_empty() {
            return Ok(Vec::new());
        }

        let totals: Vec<i64> = rows.iter().map(|r| r.total).collect();
        let series = Series::new("total".into(), totals)
            .cast(&DataType::Float64)
            .map_err(StatsError::Polars)?;
        let mean = series.mean().unwrap_or(0.0);
        let std_dev = series.std(1).unwrap_or(0.0);
        let threshold = std_dev * sigma_threshold;

        Ok(rows
            .iter()
            .filter(|r| (r.total as f64 - mean).abs() > threshold)
            .copied()
            .collect())
    }

    /// Compute weekly productivity summary grouped by ISO year and week,
    /// oldest week first.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Stats`] on any Polars error.
    ///
    /// # Examples
    ///
    /// ```
    /// use inceptool_git_stats::stats::analysis::weekly_summary;
    ///
    /// assert!(weekly_summary(&[]).unwrap().is_empty());
    /// ```
    pub fn weekly_summary(rows: &[DayRow]) -> Result<Vec<WeekRow>, Error> {
        if rows.is_empty() {
            return Ok(Vec::new());
        }

        let mut df = df!(
            "commits" => rows.iter().map(|r| r.commits).collect::<Vec<_>>(),
            "ins"     => rows.iter().map(|r| r.ins).collect::<Vec<_>>(),
            "del"     => rows.iter().map(|r| r.del).collect::<Vec<_>>(),
            "total"   => rows.iter().map(|r| r.total).collect::<Vec<_>>(),
        )
        .map_err(StatsError::Polars)?;

        df.with_column(super::date_column(rows.iter().map(|r| r.date)))
            .map_err(StatsError::Polars)?;

        let weeks = df
            .lazy()
            .with_columns([
                col("date").dt().iso_year().alias("year"),
                col("date").dt().week().alias("week"),
            ])
            .group_by([col("year"), col("week")])
            .agg([
                col("commits").sum(),
                col("ins").sum(),
                col("del").sum(),
                col("total").sum(),
            ])
            .sort(["year", "week"], SortMultipleOptions::default())
            .collect()
            .map_err(StatsError::Polars)?;

        let year = get_col!(weeks, "year", Int32, i32, i32)?;
        let week = get_col!(weeks, "week", UInt32, u32, u32)?;
        let commits = get_col!(weeks, "commits", UInt32, u32, u32)?;
        let ins = get_col!(weeks, "ins", UInt32, u32, u32)?;
        let del = get_col!(weeks, "del", UInt32, u32, u32)?;
        let total = get_col!(weeks, "total", Int64, i64, i64)?;

        Ok(year
            .iter()
            .enumerate()
            .map(|(i, &year)| WeekRow {
                year,
                week: week[i],
                commits: commits[i],
                ins: ins[i],
                del: del[i],
                total: total[i],
            })
            .collect())
    }

    /// Identify the most productive hour band (peak 3-hour window by commit
    /// count).
    ///
    /// Returns `(start_hour, total_count)` for the 3-hour window with the
    /// highest commit count, or `None` for an empty distribution. The window
    /// may wrap past midnight. Ties go to the window with more commits in its
    /// first hour, then to the earliest start.
    ///
    /// # Examples
    ///
    /// ```
    /// use inceptool_git_stats::stats::analysis::peak_hour_band;
    ///
    /// assert_eq!(peak_hour_band(&[]), None);
    ///
    /// let dist = [(10u32, 5u32), (11, 8), (12, 3)];
    /// assert_eq!(peak_hour_band(&dist).unwrap().0, 10);
    /// ```
    #[must_use]
    pub fn peak_hour_band(dist: &[(u32, u32)]) -> Option<(u32, u32)> {
        if dist.is_empty() {
            return None;
        }

        let slots = super::hours_to_slots(dist);

        (0u32..24)
            .map(|h| {
                let sum = (0..super::PEAK_WINDOW as usize)
                    .map(|offset| slots[(h as usize + offset) % 24])
                    .sum::<u32>();
                (h, sum)
            })
            .max_by_key(|&(h, sum)| (sum, slots[h as usize], Reverse(h)))
    }
}

#[cfg(test)]
mod tests {
    use super::analysis::{WeekRow, anomalous_days, peak_hour_band, weekly_summary};
    use super::{DayRow, daily_rows, hour_distribution};
    use crate::git::CommitStat;

    use chrono::NaiveDate;
    use color_eyre::Result;
    use rstest::rstest;

    fn make_stat(date: &str, hour: u8, ins: u32, del: u32, files: u32) -> Result<CommitStat> {
        Ok(CommitStat {
            authored: format!("{date}T{hour:02}:00:00+00:00").parse()?,
            insertions: ins,
            deletions: del,
            files_changed: files,
        })
    }

    fn day(date: &str) -> Result<NaiveDate> {
        Ok(date.parse()?)
    }

    mod daily_rows {
        use super::*;

        #[rstest]
        fn one_day_fills_every_column() -> Result<()> {
            let rows = daily_rows(&[
                make_stat("2024-01-15", 9, 50, 10, 2)?,
                make_stat("2024-01-15", 14, 70, 20, 3)?,
            ])?;

            assert_eq!(
                rows,
                [DayRow {
                    date: day("2024-01-15")?,
                    commits: 2,
                    ins: 120,
                    del: 30,
                    total: 90,
                    files: 5,
                    avg_lc: 75.0,    // (120 + 30) / 2
                    churn_pct: 25.0, // 30 / 120 × 100
                    roll7: 90.0,
                    cum_ins: 120,
                    cum_del: 30,
                    cum_total: 90,
                }]
            );

            Ok(())
        }

        #[rstest]
        fn days_are_sorted_and_accumulate() -> Result<()> {
            let rows = daily_rows(&[
                make_stat("2024-01-16", 9, 10, 50, 1)?,
                make_stat("2024-01-15", 14, 70, 20, 3)?,
            ])?;
            let running: Vec<_> = rows
                .iter()
                .map(|r| (r.date, r.total, r.roll7, r.cum_ins, r.cum_del, r.cum_total))
                .collect();

            assert_eq!(
                running,
                [
                    (day("2024-01-15")?, 50, 50.0, 70, 20, 50),
                    (day("2024-01-16")?, -40, 5.0, 80, 70, 10),
                ]
            );

            Ok(())
        }

        #[rstest]
        fn rolling_mean_covers_seven_active_days() -> Result<()> {
            // Eight active days adding 1, 2, … 8 lines.
            let stats: Vec<_> = (1..=8)
                .map(|day| make_stat(&format!("2024-01-{:02}", day * 3), 9, day, 0, 1))
                .collect::<Result<_>>()?;

            let rows = daily_rows(&stats)?;

            // (2 + 3 + … + 8) / 7
            assert_eq!(rows.last().map(|r| r.roll7), Some(5.0));

            Ok(())
        }

        #[rstest]
        fn churn_without_insertions_divides_by_one() -> Result<()> {
            let rows = daily_rows(&[make_stat("2024-01-15", 10, 0, 50, 1)?])?;

            assert_eq!(
                rows.iter().map(|r| r.churn_pct).collect::<Vec<_>>(),
                [5000.0]
            );

            Ok(())
        }

        #[rstest]
        fn empty_input() -> Result<()> {
            assert_eq!(daily_rows(&[])?, []);

            Ok(())
        }
    }

    mod hour_distribution {
        use super::*;

        #[rstest]
        fn empty_input() {
            assert_eq!(hour_distribution(&[]), [] as [(u32, u32); 0]);
        }

        #[rstest]
        fn single_hour_counted() -> Result<()> {
            let stats = vec![
                make_stat("2024-01-15", 10, 1, 0, 1)?,
                make_stat("2024-01-15", 10, 1, 0, 1)?,
            ];
            let dist = hour_distribution(&stats);

            assert_eq!(dist.len(), 1);
            assert_eq!(dist[0], (10, 2));

            Ok(())
        }

        #[rstest]
        fn multiple_hours_sorted() -> Result<()> {
            let stats = vec![
                make_stat("2024-01-15", 14, 1, 0, 1)?,
                make_stat("2024-01-15", 9, 1, 0, 1)?,
                make_stat("2024-01-15", 14, 1, 0, 1)?,
            ];
            let dist = hour_distribution(&stats);

            assert_eq!(dist, [(9, 1), (14, 2)]);

            Ok(())
        }

        #[rstest]
        fn zero_hours_omitted() -> Result<()> {
            let stats = vec![make_stat("2024-01-15", 5, 1, 0, 1)?];
            let dist = hour_distribution(&stats);

            assert_eq!(dist.len(), 1);
            assert_eq!(dist[0].0, 5);

            Ok(())
        }
    }

    mod anomalous_days {
        use super::*;

        #[rstest]
        fn returns_the_outlying_day() -> Result<()> {
            let stats: Vec<_> = (1..=7)
                .map(|day| {
                    let ins = if day == 4 { 100 } else { 1 };
                    make_stat(&format!("2024-01-{day:02}"), 9, ins, 0, 1)
                })
                .collect::<Result<_>>()?;

            let days = anomalous_days(&daily_rows(&stats)?, 2.0)?;
            let dates: Vec<NaiveDate> = days.iter().map(|r| r.date).collect();

            assert_eq!(dates, [day("2024-01-04")?]);

            Ok(())
        }

        #[rstest]
        fn a_single_day_is_not_anomalous() -> Result<()> {
            let rows = daily_rows(&[make_stat("2024-01-15", 9, 100, 0, 1)?])?;

            assert_eq!(anomalous_days(&rows, 2.0)?, []);

            Ok(())
        }
    }

    mod weekly_summary {
        use super::*;

        #[rstest]
        fn days_of_one_week_are_summed() -> Result<()> {
            // Monday and Sunday of one week, then the next Monday.
            let rows = daily_rows(&[
                make_stat("2024-01-15", 9, 1, 0, 1)?,
                make_stat("2024-01-21", 9, 2, 5, 1)?,
                make_stat("2024-01-22", 9, 4, 0, 1)?,
            ])?;

            assert_eq!(
                weekly_summary(&rows)?,
                [
                    WeekRow {
                        year: 2024,
                        week: 3,
                        commits: 2,
                        ins: 3,
                        del: 5,
                        total: -2,
                    },
                    WeekRow {
                        year: 2024,
                        week: 4,
                        commits: 1,
                        ins: 4,
                        del: 0,
                        total: 4,
                    },
                ]
            );

            Ok(())
        }

        #[rstest]
        fn same_week_number_in_different_years_stays_apart() -> Result<()> {
            let rows = daily_rows(&[
                make_stat("2023-01-02", 9, 1, 0, 1)?,
                make_stat("2024-01-01", 9, 2, 0, 1)?,
            ])?;

            let weeks: Vec<_> = weekly_summary(&rows)?
                .iter()
                .map(|w| (w.year, w.week))
                .collect();

            assert_eq!(weeks, [(2023, 1), (2024, 1)]);

            Ok(())
        }
    }

    mod peak_hour_band {
        use super::*;

        #[rstest]
        #[case::lone_commit(&[(0, 1)], (0, 1))]
        #[case::busiest_start_hour_wins(&[(2, 1), (3, 2), (14, 2), (15, 1)], (14, 3))]
        #[case::earliest_start_breaks_a_full_tie(&[(4, 1), (15, 1)], (4, 1))]
        #[case::window_wraps_past_midnight(&[(23, 3), (0, 1), (1, 1)], (23, 5))]
        fn picks_the_window(#[case] dist: &[(u32, u32)], #[case] expected: (u32, u32)) {
            assert_eq!(peak_hour_band(dist), Some(expected));
        }

        #[rstest]
        fn empty() {
            assert_eq!(peak_hour_band(&[]), None);
        }

        #[rstest]
        fn single_entry() {
            assert_eq!(peak_hour_band(&[(10, 5)]), Some((10, 5)));
        }

        #[rstest]
        fn best_window_selected() -> Result<(), &'static str> {
            let dist = [(10u32, 5u32), (11, 8), (12, 3), (15, 1)];

            assert_eq!(peak_hour_band(&dist).ok_or("no peak hour found")?.0, 10);

            Ok(())
        }
    }
}
