//! Terminal output rendering with Catppuccin colours.
//!
//! Uses [`anstream`] for ANSI-aware output (auto-strips on non-TTY) and
//! [`catppuccin`] for the colour palette.  The flavour is selected at runtime
//! from [`crate::args::Args::flavour`].
//!
//! ```
//! use inceptool_git_stats::render::Renderer;
//! use inceptool_git_stats::args::Flavour;
//!
//! let renderer = Renderer::new(Flavour::Mocha);
//! assert!(format!("{renderer:?}").contains("Renderer"));
//! ```

use std::io::Write;

use anstyle::{AnsiColor, Color, RgbColor, Style};

use crate::args::Flavour;
use crate::error::Error;
use crate::stats::{self, DayRow, analysis};

/// Bar chart width in characters for the hour distribution.
const BAR_WIDTH: usize = 40;

/// Standard deviation threshold for anomaly detection.
const ANOMALY_SIGMA: f64 = 2.0;

/// Whether `hour` lies in the peak window that begins at `start`, which may
/// wrap past midnight.
const fn in_window(hour: u32, start: u32) -> bool {
    (hour + 24 - start) % 24 < stats::PEAK_WINDOW
}

/// Drives all terminal output for a single run.
#[derive(Debug)]
pub struct Renderer {
    flavour: catppuccin::Flavor,
    truecolor: bool,
}

impl Renderer {
    /// Create a renderer for the given Catppuccin flavour.
    ///
    /// Colours are 24-bit when `COLORTERM` is `truecolor` or `24bit`,
    /// otherwise the nearest of the 16 ANSI colours.
    ///
    /// # Examples
    ///
    /// ```
    /// use inceptool_git_stats::render::Renderer;
    /// use inceptool_git_stats::args::Flavour;
    ///
    /// let r = Renderer::new(Flavour::Mocha);
    /// let _ = format!("{r:?}");
    /// ```
    #[must_use]
    pub fn new(flavour: Flavour) -> Self {
        Self {
            flavour: catppuccin::Flavor::from(flavour),
            truecolor: anstyle_query::truecolor(),
        }
    }

    /// Render the full stats table, hour distribution, and analysis footer.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Render`] on any IO error.
    ///
    /// # Examples
    ///
    /// ```
    /// use inceptool_git_stats::render::Renderer;
    /// use inceptool_git_stats::args::Flavour;
    /// use inceptool_git_stats::stats::{daily_rows, hour_distribution};
    ///
    /// let rows = daily_rows(&[]).unwrap();
    /// let dist = hour_distribution(&[]);
    ///
    /// let mut buf = Vec::new();
    /// Renderer::new(Flavour::Mocha).render(&mut buf, &rows, &dist).unwrap();
    /// ```
    pub fn render<W: Write>(
        &self,
        out: &mut W,
        rows: &[DayRow],
        dist: &[(u32, u32)],
    ) -> Result<(), Error> {
        if rows.is_empty() {
            return self.render_no_data(out);
        }

        let peak = analysis::peak_hour_band(dist);

        self.render_table(out, rows)?;
        self.render_hour_chart(out, dist, peak)?;
        self.render_analysis(out, rows, peak)?;

        Ok(())
    }

    /// Render a "no data" message.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Render`] on any IO error.
    ///
    /// # Examples
    ///
    /// ```
    /// use inceptool_git_stats::render::Renderer;
    /// use inceptool_git_stats::args::Flavour;
    ///
    /// let mut buf = Vec::new();
    /// Renderer::new(Flavour::Mocha).render_no_data(&mut buf).unwrap();
    /// assert!(!buf.is_empty());
    /// ```
    pub fn render_no_data<W: Write>(&self, out: &mut W) -> Result<(), Error> {
        let style = self.style_overlay();

        write!(
            out,
            "{style}No commits found in the specified range.{style:#}"
        )?;
        writeln!(out)?;

        Ok(())
    }

    fn render_table<W: Write>(&self, out: &mut W, rows: &[DayRow]) -> Result<(), Error> {
        let header = self.style_header();
        let sep = self.style_separator();
        let pos = self.style_positive();
        let neg = self.style_negative();
        let dim = self.style_dim();

        writeln!(
            out,
            "{header}{:<12} {:>7} {:>8} {:>8} {:>8} {:>6} {:>8} {:>7} {:>8} {:>10} {:>10} {:>10}{header:#}",
            "date",
            "commits",
            "+lines",
            "-lines",
            "total",
            "files",
            "avg_l/c",
            "churn%",
            "roll7",
            "cum+",
            "cum-",
            "cum_total"
        )?;

        writeln!(
            out,
            "{sep}{:<12} {:>7} {:>8} {:>8} {:>8} {:>6} {:>8} {:>7} {:>8} {:>10} {:>10} {:>10}{sep:#}",
            "----",
            "-------",
            "------",
            "------",
            "-----",
            "-----",
            "-------",
            "------",
            "-----",
            "----",
            "----",
            "---------"
        )?;

        for row in rows {
            let tot = row.total;
            let roll = row.roll7;
            let cum_t = row.cum_total;

            let ts = if tot >= 0 { pos } else { neg };
            let rs = if roll >= 0.0 { pos } else { neg };
            let cs = if cum_t >= 0 { pos } else { neg };

            write!(out, "{dim}{:<12}{dim:#} ", row.date.to_string())?;
            write!(out, "{:>7} {:>8} {:>8} ", row.commits, row.ins, row.del)?;
            write!(out, "{ts}{tot:>+8}{ts:#} ")?;
            write!(
                out,
                "{:>6} {:>8} {:>6}% ",
                row.files, row.avg_lc as u32, row.churn_pct as u32
            )?;
            write!(out, "{rs}{roll:>+8.0}{rs:#} ")?;
            write!(out, "{:>10} {:>10} ", row.cum_ins, row.cum_del)?;
            write!(out, "{cs}{cum_t:>+10}{cs:#}")?;

            writeln!(out)?;
        }

        Ok(())
    }

    fn render_hour_chart<W: Write>(
        &self,
        out: &mut W,
        dist: &[(u32, u32)],
        peak: Option<(u32, u32)>,
    ) -> Result<(), Error> {
        let header = self.style_header();

        let slots = stats::hours_to_slots(dist);
        let max_count = slots.iter().copied().max().unwrap_or(1).max(1);

        let bar_style = self.style_bar();
        let peak_style = self.style_positive();
        let dim = self.style_dim();

        writeln!(out)?;
        writeln!(
            out,
            "{header}Commit hour distribution (author local time):{header:#}"
        )?;

        for h in 0u32..24 {
            let count = slots[h as usize];
            let bar_len = (count as usize * BAR_WIDTH) / max_count as usize;
            let bar = "#".repeat(bar_len);
            let in_peak = peak.is_some_and(|(start, _)| in_window(h, start));
            let style = if in_peak { peak_style } else { bar_style };

            write!(
                out,
                "  {dim}{h:02}{dim:#}  {style}{bar:<40}{style:#} {dim}{count}{dim:#}"
            )?;

            writeln!(out)?;
        }

        Ok(())
    }

    fn render_analysis<W: Write>(
        &self,
        out: &mut W,
        rows: &[DayRow],
        peak: Option<(u32, u32)>,
    ) -> Result<(), Error> {
        let header = self.style_header();
        let pos = self.style_positive();
        let neg = self.style_negative();
        let dim = self.style_dim();

        writeln!(out)?;
        writeln!(out, "{header}Analysis:{header:#}")?;

        if let Some((start, count)) = peak {
            let end = (start + stats::PEAK_WINDOW - 1) % 24;

            writeln!(
                out,
                "  {dim}Peak coding window:{dim:#} \
                 {pos}{start:02}:00–{end:02}:59{pos:#} \
                 ({dim}{count} commits{dim:#})"
            )?;
        }

        match analysis::anomalous_days(rows, ANOMALY_SIGMA) {
            Ok(a) if !a.is_empty() => {
                writeln!(
                    out,
                    "  {dim}Anomalous days (>2σ):{dim:#} {neg}{}{neg:#}",
                    a.len()
                )?;
            }
            Ok(_) => writeln!(out, "  {dim}Anomalous days (>2σ):{dim:#} {pos}none{pos:#}")?,
            Err(e) => {
                let mut stderr = anstream::stderr();
                let _ = writeln!(
                    stderr,
                    "  {dim}warning: anomaly analysis skipped: {e}{dim:#}"
                );
            }
        }

        match analysis::weekly_summary(rows) {
            Ok(w) if !w.is_empty() => {
                writeln!(out, "  {dim}Active weeks:{dim:#} {pos}{}{pos:#}", w.len())?;
            }
            Ok(_) => {}
            Err(e) => {
                let mut stderr = anstream::stderr();
                let _ = writeln!(stderr, "  {dim}warning: weekly summary skipped: {e}{dim:#}");
            }
        }

        Ok(())
    }

    // colour helpers

    fn style_header(&self) -> Style {
        self.fg(&self.flavour.colors.lavender).bold()
    }

    fn fg(&self, color: &catppuccin::Color) -> Style {
        catppuccin_fg(color, self.truecolor)
    }

    fn style_separator(&self) -> Style {
        self.fg(&self.flavour.colors.overlay0)
    }

    fn style_positive(&self) -> Style {
        self.fg(&self.flavour.colors.green)
    }

    fn style_negative(&self) -> Style {
        self.fg(&self.flavour.colors.red)
    }

    fn style_bar(&self) -> Style {
        self.fg(&self.flavour.colors.blue)
    }

    fn style_dim(&self) -> Style {
        self.fg(&self.flavour.colors.subtext0)
    }

    fn style_overlay(&self) -> Style {
        self.fg(&self.flavour.colors.yellow)
    }
}

fn catppuccin_fg(color: &catppuccin::Color, truecolor: bool) -> Style {
    let catppuccin::Rgb { r, g, b } = color.rgb;
    let color = if truecolor {
        Color::Rgb(RgbColor(r, g, b))
    } else {
        Color::Ansi(rgb_to_nearest_ansi(r, g, b))
    };

    Style::new().fg_color(Some(color))
}

/// Map an RGB triple to the nearest ANSI 16-colour code for broad terminal
/// compatibility.
fn rgb_to_nearest_ansi(r: u8, g: u8, b: u8) -> AnsiColor {
    let bright = r.max(g).max(b) > 160;

    match (r > 120, g > 120, b > 120) {
        (true, false, false) => {
            if bright {
                AnsiColor::BrightRed
            } else {
                AnsiColor::Red
            }
        }

        (false, true, false) => {
            if bright {
                AnsiColor::BrightGreen
            } else {
                AnsiColor::Green
            }
        }

        (false, false, true) => {
            if bright {
                AnsiColor::BrightBlue
            } else {
                AnsiColor::Blue
            }
        }

        (true, true, false) => {
            if bright {
                AnsiColor::BrightYellow
            } else {
                AnsiColor::Yellow
            }
        }

        (true, false, true) => {
            if bright {
                AnsiColor::BrightMagenta
            } else {
                AnsiColor::Magenta
            }
        }

        (false, true, true) => {
            if bright {
                AnsiColor::BrightCyan
            } else {
                AnsiColor::Cyan
            }
        }

        (true, true, true) => {
            if bright {
                AnsiColor::BrightWhite
            } else {
                AnsiColor::White
            }
        }

        _ => AnsiColor::BrightBlack,
    }
}

#[cfg(test)]
mod tests {
    use super::{Renderer, catppuccin_fg, in_window};
    use crate::args::Flavour;
    use crate::stats::{daily_rows, hour_distribution};

    use anstyle::{AnsiColor, Color, RgbColor};
    use rstest::rstest;

    mod in_window {
        use super::*;

        #[rstest]
        #[case::first_hour(23, true)]
        #[case::after_midnight(1, true)]
        #[case::past_the_end(2, false)]
        #[case::before_the_start(22, false)]
        fn window_from_23(#[case] hour: u32, #[case] expected: bool) {
            assert_eq!(in_window(hour, 23), expected);
        }
    }

    mod catppuccin_fg {
        use super::*;

        #[rstest]
        #[case::truecolor(true, Color::Rgb(RgbColor(166, 227, 161)))]
        #[case::sixteen_colours(false, Color::Ansi(AnsiColor::BrightWhite))]
        fn picks_the_colour(#[case] truecolor: bool, #[case] expected: Color) {
            let green = catppuccin::PALETTE.mocha.colors.green;

            assert_eq!(
                catppuccin_fg(&green, truecolor).get_fg_color(),
                Some(expected)
            );
        }
    }

    mod render {
        use super::*;

        #[rstest]
        fn no_data_writes_message() -> Result<(), &'static str> {
            let mut buf = Vec::new();

            Renderer::new(Flavour::Mocha)
                .render_no_data(&mut buf)
                .map_err(|_| "render_no_data failed")?;

            assert!(String::from_utf8_lossy(&buf).contains("No commits found"));

            Ok(())
        }

        #[rstest]
        fn empty_frame_renders_no_data() -> Result<(), &'static str> {
            let rows = daily_rows([].as_slice()).map_err(|_| "daily_rows")?;
            let dist = hour_distribution([].as_slice());
            let mut buf = Vec::new();

            Renderer::new(Flavour::Mocha)
                .render(&mut buf, &rows, &dist)
                .map_err(|_| "render failed")?;

            assert!(String::from_utf8_lossy(&buf).contains("No commits found"));

            Ok(())
        }

        #[rstest]
        #[case(Flavour::Latte)]
        #[case(Flavour::Frappe)]
        #[case(Flavour::Macchiato)]
        #[case(Flavour::Mocha)]
        fn all_flavours_render_no_data(#[case] flavour: Flavour) -> Result<(), &'static str> {
            let mut buf = Vec::new();

            Renderer::new(flavour)
                .render_no_data(&mut buf)
                .map_err(|_| "render_no_data failed")?;

            assert_ne!(buf, [] as [u8; 0]);

            Ok(())
        }
    }
}
