//! How the command line prints: aligned tables for reading, JSON and the
//! export formats for other programs.

use std::io::{IsTerminal as _, Write as _};

use anyhow::Result;
use serde::Serialize;
use unicode_width::{UnicodeWidthChar as _, UnicodeWidthStr as _};

use super::Format;
use crate::db::QueryResult;
use crate::workspace::export::{self, RowWriter};

/// The widest a column of a table gets in a terminal; longer values end in
/// an ellipsis. Piped output keeps values whole.
const MAX_WIDTH: usize = 60;

pub fn print_json<T: Serialize + ?Sized>(value: &T) -> Result<()> {
    let mut out = std::io::stdout().lock();
    serde_json::to_writer_pretty(&mut out, value)?;
    writeln!(out)?;
    Ok(())
}

/// Columns of text, padded to line up.
pub struct Table {
    header: Vec<String>,
    rows: Vec<Vec<String>>,
}

impl Table {
    pub fn new<const N: usize>(header: [&str; N]) -> Self {
        Self {
            header: header.iter().map(|h| h.to_string()).collect(),
            rows: Vec::new(),
        }
    }

    pub fn push<const N: usize>(&mut self, row: [String; N]) {
        self.rows.push(row.into());
    }

    /// Plain columns, as `ls -l` or `kubectl get` print them.
    pub fn print(&self) {
        let widths = widths(&self.header, &self.rows, usize::MAX);
        let mut out = std::io::stdout().lock();
        for row in std::iter::once(&self.header).chain(&self.rows) {
            let line: Vec<String> = row
                .iter()
                .zip(&widths)
                .map(|(cell, width)| pad(cell, *width))
                .collect();
            writeln!(out, "{}", line.join("  ").trim_end()).ok();
        }
    }
}

fn widths(header: &[String], rows: &[Vec<String>], max: usize) -> Vec<usize> {
    let mut widths: Vec<usize> = header.iter().map(|h| h.width()).collect();
    for row in rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.width().min(max));
        }
    }
    widths
}

fn pad(cell: &str, width: usize) -> String {
    let cell = truncate(cell, width);
    let fill = width.saturating_sub(cell.width());
    format!("{cell}{}", " ".repeat(fill))
}

/// Cuts text to a display width, ending in `…` when it was longer.
fn truncate(text: &str, width: usize) -> String {
    if text.width() <= width {
        return text.to_string();
    }
    let mut kept = String::new();
    let mut used = 0;
    for c in text.chars() {
        let w = c.width().unwrap_or(0);
        if used + w + 1 > width {
            break;
        }
        kept.push(c);
        used += w;
    }
    kept.push('…');
    kept
}

/// One line of a value, for a table cell: line breaks and tabs show as
/// spaces, so a row stays one line.
fn one_line(value: &str) -> String {
    value
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// A query's result in the chosen format, then a summary on standard error
/// so piped output stays clean.
pub fn print_result(result: &QueryResult, format: Format) -> Result<()> {
    if result.columns.is_empty() {
        match result.affected {
            Some(count) => eprintln!("{count} rows affected ({} ms).", result.elapsed.as_millis()),
            None => eprintln!("Done ({} ms).", result.elapsed.as_millis()),
        }
        return Ok(());
    }
    match format {
        Format::Table => print_grid(result),
        format => {
            let format = match format {
                Format::Csv => export::Format::Csv,
                Format::Tsv => export::Format::Tsv,
                Format::Json => export::Format::Json,
                Format::Jsonl => export::Format::JsonLines,
                Format::Markdown | Format::Table => export::Format::Markdown,
            };
            let out = std::io::BufWriter::new(std::io::stdout().lock());
            let mut writer = RowWriter::new(format, result.columns.clone(), None, out)?;
            for row in &result.rows {
                let values: Vec<Option<&str>> = row.values().collect();
                writer.row(&values)?;
            }
            writer.finish()?;
        }
    }
    let rows = result.rows.len();
    eprintln!(
        "{rows} row{}{} ({} ms).",
        if rows == 1 { "" } else { "s" },
        if result.truncated {
            ", cut short at --max-rows"
        } else {
            ""
        },
        result.elapsed.as_millis()
    );
    Ok(())
}

/// Rows in a box, as psql prints them.
fn print_grid(result: &QueryResult) {
    let max = if std::io::stdout().is_terminal() {
        MAX_WIDTH
    } else {
        usize::MAX
    };
    let rows: Vec<Vec<String>> = result
        .rows
        .iter()
        .map(|row| {
            row.values()
                .map(|v| v.map_or_else(|| "NULL".to_string(), one_line))
                .collect()
        })
        .collect();
    let widths = widths(&result.columns, &rows, max);
    let mut out = std::io::BufWriter::new(std::io::stdout().lock());
    let line = |cells: &[String]| {
        let cells: Vec<String> = cells
            .iter()
            .zip(&widths)
            .map(|(cell, width)| pad(cell, *width))
            .collect();
        format!(" {}", cells.join(" │ ")).trim_end().to_string()
    };
    writeln!(out, "{}", line(&result.columns)).ok();
    let rule: Vec<String> = widths.iter().map(|w| "─".repeat(w + 2)).collect();
    writeln!(out, "{}", rule.join("┼")).ok();
    for row in &rows {
        writeln!(out, "{}", line(row)).ok();
    }
    out.flush().ok();
}
