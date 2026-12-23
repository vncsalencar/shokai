//! Notebooks as they are kept on disk, apart from the window that edits
//! them, so the MCP server can read, add to and run them too. Each is a
//! JSON file per connection: its cells, and each cell's last runs with
//! their rows.

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};

use crate::db::{QueryResult, Row};

/// Runs kept per cell.
pub const MAX_RUNS: usize = 20;
/// Rows kept per run, on disk and for diffs. The app's grid shows the whole
/// result until it restarts.
pub const MAX_ROWS: usize = 200;

/// One execution of a cell, and what came back.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Run {
    pub sql: String,
    /// Seconds since the Unix epoch.
    pub at: u64,
    pub elapsed_us: u64,
    #[serde(default)]
    pub columns: Vec<String>,
    /// At most `MAX_ROWS` rows.
    #[serde(default)]
    pub rows: Vec<Vec<Option<String>>>,
    /// How many rows the query returned, which may be more than are kept.
    #[serde(default)]
    pub total_rows: usize,
    #[serde(default)]
    pub affected: Option<u64>,
    #[serde(default)]
    pub error: Option<String>,
}

impl Run {
    /// A run of `sql` and what came back, keeping at most `MAX_ROWS` rows.
    pub fn new(sql: String, outcome: &anyhow::Result<QueryResult>) -> Self {
        match outcome {
            Ok(result) => Run {
                sql,
                at: now(),
                elapsed_us: result.elapsed.as_micros() as u64,
                columns: result.columns.clone(),
                rows: result.rows.iter().take(MAX_ROWS).map(Row::to_vec).collect(),
                total_rows: result.rows.len(),
                affected: result.affected,
                error: None,
            },
            Err(error) => Run {
                sql,
                at: now(),
                elapsed_us: 0,
                columns: Vec::new(),
                rows: Vec::new(),
                total_rows: 0,
                affected: None,
                error: Some(format!("{error:#}")),
            },
        }
    }

    /// `12 rows`, `3 affected` or `Error`, for a status line.
    pub fn summary(&self) -> String {
        if self.error.is_some() {
            "Error".into()
        } else if let Some(affected) = self.affected {
            format!("{affected} affected")
        } else {
            format!("{} rows", self.total_rows)
        }
    }

    pub fn first_line(&self) -> String {
        let line = self
            .sql
            .lines()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("")
            .trim();
        let mut text: String = line.chars().take(90).collect();
        if text.len() < line.len() {
            text.push('…');
        }
        text
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct SavedCell {
    pub sql: String,
    /// Oldest first, at most `MAX_RUNS`.
    #[serde(default)]
    pub runs: Vec<Arc<Run>>,
}

impl SavedCell {
    /// Keeps a run, dropping the oldest past `MAX_RUNS`.
    pub fn push_run(&mut self, run: Run) {
        self.runs.push(Arc::new(run));
        if self.runs.len() > MAX_RUNS {
            self.runs.remove(0);
        }
    }
}

/// A notebook as it is saved: `<config>/notebooks/<connection>/<id>.json`.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct NotebookFile {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub cells: Vec<SavedCell>,
}

/// A notebook on disk: its file stem and the name inside.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotebookInfo {
    pub id: String,
    pub name: String,
}

/// The folder a connection's notebooks live in.
pub fn folder(session_id: &str) -> Option<PathBuf> {
    crate::paths::config_dir().map(|dir| dir.join("notebooks").join(session_id))
}

/// The connection's notebooks, by name.
pub fn list(session_id: &str) -> Vec<NotebookInfo> {
    let Some(dir) = folder(session_id) else {
        return Vec::new();
    };
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut notebooks: Vec<NotebookInfo> = entries
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                return None;
            }
            let id = path.file_stem()?.to_str()?.to_string();
            let name = fs::read_to_string(&path)
                .ok()
                .and_then(|text| serde_json::from_str::<NotebookFile>(&text).ok())
                .map(|file| file.name)
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| id.clone());
            Some(NotebookInfo { id, name })
        })
        .collect();
    notebooks.sort_by_key(|n| n.name.to_lowercase());
    notebooks
}

/// A new, unused notebook id: the time in milliseconds, or the next one free,
/// since an assistant can make two notebooks within one.
pub fn new_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or_default();
    let last = LAST
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |last| {
            Some(now.max(last + 1))
        })
        .unwrap_or_default();
    format!("{:x}", now.max(last + 1))
}

/// Rows that differ between two runs, compared as whole rows of text.
pub struct Diff {
    pub added: Vec<Vec<Option<String>>>,
    pub removed: Vec<Vec<Option<String>>>,
    pub unchanged: usize,
    pub columns_changed: bool,
}

pub fn diff(old: &Run, new: &Run) -> Diff {
    let mut counts: HashMap<&Vec<Option<String>>, usize> = HashMap::new();
    for row in &old.rows {
        *counts.entry(row).or_default() += 1;
    }
    let mut added = Vec::new();
    let mut unchanged = 0;
    for row in &new.rows {
        match counts.get_mut(row) {
            Some(count) if *count > 0 => {
                *count -= 1;
                unchanged += 1;
            }
            _ => added.push(row.clone()),
        }
    }
    let removed = old
        .rows
        .iter()
        .filter(|row| {
            let count = counts.get_mut(*row).expect("counted above");
            if *count > 0 {
                *count -= 1;
                true
            } else {
                false
            }
        })
        .cloned()
        .collect();
    Diff {
        added,
        removed,
        unchanged,
        columns_changed: old.columns != new.columns,
    }
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default()
}

/// Where a notebook is kept.
pub fn path(connection: &str, id: &str) -> Option<PathBuf> {
    folder(connection).map(|dir| dir.join(format!("{id}.json")))
}

/// Reads a notebook.
pub fn load(connection: &str, id: &str) -> Result<NotebookFile> {
    let path = path(connection, id).context("no config directory")?;
    let text = fs::read_to_string(&path).with_context(|| format!("no notebook {id}"))?;
    serde_json::from_str(&text).with_context(|| format!("couldn't read {}", path.display()))
}

/// Writes a notebook to a temporary file and renames it over the old one,
/// so a crash mid-write never leaves half a notebook. Blocks.
pub fn save(connection: &str, id: &str, file: &NotebookFile) -> Result<()> {
    let path = path(connection, id).context("no config directory")?;
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let json = serde_json::to_string(file)?;
    let temp = path.with_extension("json.tmp");
    fs::write(&temp, json)?;
    fs::rename(&temp, &path)?;
    Ok(())
}

/// A connection's notebook by id, or by name ignoring case.
pub fn find(connection: &str, id_or_name: &str) -> Result<NotebookInfo> {
    let notebooks = list(connection);
    if let Some(found) = notebooks.iter().find(|n| n.id == id_or_name) {
        return Ok(found.clone());
    }
    let wanted = id_or_name.to_lowercase();
    let named: Vec<_> = notebooks
        .iter()
        .filter(|n| n.name.to_lowercase() == wanted)
        .collect();
    match named.as_slice() {
        [one] => Ok((*one).clone()),
        [] => bail!("no notebook “{id_or_name}” on this connection"),
        _ => bail!("several notebooks are named “{id_or_name}”; use the id"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_made_at_once_differ() {
        let ids: std::collections::HashSet<_> = (0..1000).map(|_| new_id()).collect();
        assert_eq!(ids.len(), 1000);
    }
}
