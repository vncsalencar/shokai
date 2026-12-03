//! Rows out to files and the clipboard, and CSV files into tables. Values
//! are text, as everywhere in the app; JSON keeps them as strings, with
//! NULL as `null`, since a client that shows values can't know which text
//! was a number.

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};

use crate::db::{DriverKind, Relation, RowChange, qualified_name};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Csv,
    Tsv,
    Json,
    JsonLines,
    Insert,
    Markdown,
}

impl Format {
    pub const ALL: [Format; 6] = [
        Format::Csv,
        Format::Tsv,
        Format::Json,
        Format::JsonLines,
        Format::Insert,
        Format::Markdown,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Format::Csv => "CSV",
            Format::Tsv => "TSV",
            Format::Json => "JSON",
            Format::JsonLines => "JSON Lines",
            Format::Insert => "SQL INSERT statements",
            Format::Markdown => "Markdown table",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Format::Csv => "csv",
            Format::Tsv => "tsv",
            Format::Json => "json",
            Format::JsonLines => "jsonl",
            Format::Insert => "sql",
            Format::Markdown => "md",
        }
    }
}

/// Where `INSERT` statements insert into.
#[derive(Clone)]
pub struct Target {
    pub kind: DriverKind,
    pub relation: Relation,
}

/// Writes rows in a format as they come, so a whole table never sits in
/// memory.
pub struct RowWriter<W: Write> {
    format: Format,
    columns: Vec<String>,
    target: Option<Target>,
    out: W,
    rows: u64,
}

impl<W: Write> RowWriter<W> {
    pub fn new(
        format: Format,
        columns: Vec<String>,
        target: Option<Target>,
        mut out: W,
    ) -> Result<Self> {
        match format {
            Format::Csv => writeln!(
                out,
                "{}",
                csv_line(columns.iter().map(|c| Some(c.as_str())))
            )?,
            Format::Tsv => writeln!(
                out,
                "{}",
                tsv_line(columns.iter().map(|c| Some(c.as_str())))
            )?,
            Format::Json => write!(out, "[")?,
            Format::Markdown => {
                writeln!(
                    out,
                    "| {} |",
                    columns
                        .iter()
                        .map(|c| markdown_cell(Some(c)))
                        .collect::<Vec<_>>()
                        .join(" | ")
                )?;
                writeln!(out, "|{}|", vec![" --- "; columns.len()].join("|"))?;
            }
            Format::JsonLines | Format::Insert => {}
        }
        Ok(Self {
            format,
            columns,
            target,
            out,
            rows: 0,
        })
    }

    pub fn row(&mut self, values: &[Option<&str>]) -> Result<()> {
        let out = &mut self.out;
        match self.format {
            Format::Csv => writeln!(out, "{}", csv_line(values.iter().copied()))?,
            Format::Tsv => writeln!(out, "{}", tsv_line(values.iter().copied()))?,
            Format::Json | Format::JsonLines => {
                let object: serde_json::Map<String, serde_json::Value> = self
                    .columns
                    .iter()
                    .zip(values)
                    .map(|(column, value)| {
                        let value = value.map_or(serde_json::Value::Null, |v| {
                            serde_json::Value::String(v.to_string())
                        });
                        (column.clone(), value)
                    })
                    .collect();
                let text = serde_json::to_string(&serde_json::Value::Object(object))?;
                if self.format == Format::JsonLines {
                    writeln!(out, "{text}")?;
                } else if self.rows == 0 {
                    write!(out, "\n  {text}")?;
                } else {
                    write!(out, ",\n  {text}")?;
                }
            }
            Format::Insert => {
                let Some(target) = &self.target else {
                    bail!("INSERT statements need a table to insert into");
                };
                let kind = target.kind;
                let columns: Vec<String> =
                    self.columns.iter().map(|c| kind.quote_ident(c)).collect();
                let values: Vec<String> = values
                    .iter()
                    .map(|v| v.map_or("NULL".to_string(), |v| kind.quote_literal(v)))
                    .collect();
                writeln!(
                    out,
                    "INSERT INTO {} ({}) VALUES ({});",
                    qualified_name(kind, &target.relation),
                    columns.join(", "),
                    values.join(", ")
                )?;
            }
            Format::Markdown => writeln!(
                out,
                "| {} |",
                values
                    .iter()
                    .map(|v| markdown_cell(*v))
                    .collect::<Vec<_>>()
                    .join(" | ")
            )?,
        }
        self.rows += 1;
        Ok(())
    }

    /// Ends the output and returns how many rows were written.
    pub fn finish(mut self) -> Result<(u64, W)> {
        if self.format == Format::Json {
            writeln!(self.out, "{}]", if self.rows == 0 { "" } else { "\n" })?;
        }
        self.out.flush()?;
        Ok((self.rows, self.out))
    }
}

/// Rows as text in a format, for the clipboard.
pub fn to_text(
    format: Format,
    columns: &[String],
    rows: &[Vec<Option<String>>],
    target: Option<Target>,
) -> Result<String> {
    let mut writer = RowWriter::new(format, columns.to_vec(), target, Vec::new())?;
    for row in rows {
        let values: Vec<Option<&str>> = row.iter().map(Option::as_deref).collect();
        writer.row(&values)?;
    }
    let (_, bytes) = writer.finish()?;
    Ok(String::from_utf8_lossy(&bytes).trim_end().to_string())
}

/// A writer for a file, buffered.
pub fn file_writer(
    format: Format,
    columns: Vec<String>,
    target: Option<Target>,
    path: &Path,
) -> Result<RowWriter<BufWriter<File>>> {
    let file = File::create(path).with_context(|| format!("couldn't create {}", path.display()))?;
    RowWriter::new(format, columns, target, BufWriter::new(file))
}

/// A file name to suggest: the table's or query's name, and the extension.
pub fn suggested_name(stem: &str, format: Format) -> String {
    let stem: String = stem
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!("{stem}.{}", format.extension())
}

/// The folder an export is suggested in: the user's downloads, or home.
pub fn export_dir() -> PathBuf {
    directories::UserDirs::new()
        .and_then(|dirs| dirs.download_dir().map(Path::to_path_buf))
        .or_else(|| directories::BaseDirs::new().map(|dirs| dirs.home_dir().to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Quoted where needed, as RFC 4180 has it; NULL is an empty field.
fn csv_line<'a>(values: impl Iterator<Item = Option<&'a str>>) -> String {
    values
        .map(|value| match value {
            None => String::new(),
            Some(v)
                if v.contains([',', '"', '\n', '\r']) || v.starts_with(' ') || v.ends_with(' ') =>
            {
                format!("\"{}\"", v.replace('"', "\"\""))
            }
            Some(v) => v.to_string(),
        })
        .collect::<Vec<_>>()
        .join(",")
}

/// Tabs and line breaks escaped, as spreadsheets paste them; NULL is `NULL`.
fn tsv_line<'a>(values: impl Iterator<Item = Option<&'a str>>) -> String {
    values
        .map(|value| match value {
            None => "NULL".to_string(),
            Some(v) => v
                .replace('\\', "\\\\")
                .replace('\t', "\\t")
                .replace('\n', "\\n")
                .replace('\r', "\\r"),
        })
        .collect::<Vec<_>>()
        .join("\t")
}

fn markdown_cell(value: Option<&str>) -> String {
    match value {
        None => "NULL".into(),
        Some(v) => v.replace('|', "\\|").replace(['\n', '\r'], " "),
    }
}

/// A CSV file read for a table: its rows as inserts of the columns the
/// header names. An empty field is NULL.
pub struct CsvImport {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Option<String>>>,
}

impl CsvImport {
    /// Reads a CSV file whose header names some of `table_columns`, matched
    /// without regard to case. A header the table doesn't have is an error,
    /// rather than data quietly left out.
    pub fn read(path: &Path, table_columns: &[String]) -> Result<Self> {
        let mut reader = csv::ReaderBuilder::new()
            .flexible(false)
            .from_path(path)
            .with_context(|| format!("couldn't open {}", path.display()))?;
        let headers = reader
            .headers()
            .context("the CSV file has no header row")?
            .clone();
        let mut columns = Vec::new();
        let mut unknown = Vec::new();
        for header in headers.iter() {
            let header = header.trim().trim_start_matches('\u{feff}');
            match table_columns
                .iter()
                .find(|c| c.eq_ignore_ascii_case(header))
            {
                Some(column) => columns.push(column.clone()),
                None => unknown.push(header.to_string()),
            }
        }
        if !unknown.is_empty() {
            bail!(
                "the table has no column{} {}",
                if unknown.len() == 1 { "" } else { "s" },
                unknown.join(", ")
            );
        }
        let mut rows = Vec::new();
        for (line, record) in reader.records().enumerate() {
            let record = record.with_context(|| format!("row {} can't be read", line + 2))?;
            rows.push(
                record
                    .iter()
                    .map(|field| (!field.is_empty()).then(|| field.to_string()))
                    .collect(),
            );
        }
        Ok(Self { columns, rows })
    }

    /// The rows as inserts, in batches.
    pub fn batches(&self, size: usize) -> impl Iterator<Item = Vec<RowChange>> + '_ {
        self.rows.chunks(size).map(|chunk| {
            chunk
                .iter()
                .map(|row| RowChange::Insert {
                    values: self
                        .columns
                        .iter()
                        .cloned()
                        .zip(row.iter().cloned())
                        .collect(),
                })
                .collect()
        })
    }
}

/// Rows fetched per page when exporting a whole table.
const EXPORT_PAGE: u64 = 2000;

/// Writes every row of a relation that meets the page's filters, in its
/// order, to a file, a page at a time. Runs on the connection's thread.
pub fn export_relation(
    connection: &mut dyn crate::db::Connection,
    relation: &Relation,
    mut request: crate::db::PageRequest,
    format: Format,
    path: &Path,
) -> Result<u64> {
    let target = Target {
        kind: connection.kind(),
        relation: relation.clone(),
    };
    request.offset = 0;
    request.after = None;
    request.limit = EXPORT_PAGE;
    // Whole values: a file has no cell to cut them for.
    request.cell_bytes = usize::MAX;
    let mut writer = None;
    loop {
        let page = connection.fetch_page(relation, &request)?;
        // Pages that follow the engine's row id carry it last; the file
        // doesn't.
        let row_id = (request.row_id.is_some()
            && page
                .columns
                .last()
                .is_some_and(|c| c == crate::db::ROW_ID_COLUMN))
        .then(|| page.columns.len() - 1);
        let shown = row_id.unwrap_or(page.columns.len());
        let writer = match &mut writer {
            Some(writer) => writer,
            None => writer.insert(file_writer(
                format,
                page.columns[..shown].to_vec(),
                Some(target.clone()),
                path,
            )?),
        };
        for row in &page.rows {
            let values: Vec<Option<&str>> = row.values().take(shown).collect();
            writer.row(&values)?;
        }
        let fetched = page.rows.len() as u64;
        if fetched < request.limit {
            break;
        }
        request.offset += fetched;
        if request.can_seek() {
            let last = page.rows.last().expect("a full page has rows");
            request.after = match row_id {
                Some(ix) => last.get(ix).map(|id| vec![id.to_string()]),
                None => request
                    .key
                    .iter()
                    .map(|key| {
                        let ix = page.columns.iter().position(|c| c == key)?;
                        last.get(ix).map(String::from)
                    })
                    .collect(),
            };
        }
    }
    match writer {
        Some(writer) => Ok(writer.finish()?.0),
        None => Ok(0),
    }
}
