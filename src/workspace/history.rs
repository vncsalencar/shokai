//! Every query run, per connection, so yesterday's query is a search away.
//! Kept as JSON Lines under the config folder: appending is one write, and a
//! file cut short by a crash loses one line at most.

use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// Entries kept per connection; older ones go when a file grows past it.
const KEEP: usize = 2000;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Entry {
    pub sql: String,
    /// Seconds since the Unix epoch.
    pub at: u64,
    #[serde(default)]
    pub elapsed_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rows: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Entry {
    pub fn new(sql: &str, elapsed_ms: u64, rows: Option<u64>, error: Option<String>) -> Self {
        Self {
            sql: sql.trim().to_string(),
            at: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or_default(),
            elapsed_ms,
            rows,
            error,
        }
    }

    /// The first line, shortened, for a list.
    pub fn summary(&self) -> String {
        let line = self
            .sql
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or_default();
        let mut text: String = line.chars().take(100).collect();
        if text.len() < line.len() || self.sql.lines().filter(|l| !l.trim().is_empty()).count() > 1
        {
            text.push('…');
        }
        text
    }
}

fn path(source: &str) -> Option<PathBuf> {
    let safe: String = source
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    crate::paths::config_dir().map(|dir| dir.join("history").join(format!("{safe}.jsonl")))
}

/// Adds a run. Blocks on the disk; call it off the UI thread.
pub fn append(source: &str, entry: &Entry) {
    let Some(path) = path(source) else {
        return;
    };
    let write = || -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let mut file = OpenOptions::new().create(true).append(true).open(&path)?;
        let line = serde_json::to_string(entry).map_err(std::io::Error::other)?;
        writeln!(file, "{line}")?;
        // Trim now and then, not on every run: a file twice the size kept
        // is cut back to it.
        if file.metadata()?.len() > (KEEP as u64) * 400 {
            let entries = load(source);
            if entries.len() > KEEP {
                let text: String = entries[entries.len() - KEEP..]
                    .iter()
                    .filter_map(|e| serde_json::to_string(e).ok())
                    .map(|line| line + "\n")
                    .collect();
                fs::write(&path, text)?;
            }
        }
        Ok(())
    };
    if let Err(error) = write() {
        tracing::warn!(%error, "couldn't record the query in the history");
    }
}

/// A connection's runs, oldest first. Lines that don't read are skipped.
pub fn load(source: &str) -> Vec<Entry> {
    let Some(text) = path(source).and_then(|path| fs::read_to_string(path).ok()) else {
        return Vec::new();
    };
    text.lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

/// Newest first, each query once: running the same query again moves it up
/// rather than listing it twice.
pub fn recent(source: &str, limit: usize) -> Vec<Entry> {
    let mut seen = std::collections::HashSet::new();
    load(source)
        .into_iter()
        .rev()
        .filter(|entry| seen.insert(entry.sql.clone()))
        .take(limit)
        .collect()
}

/// `5 min ago`, `yesterday`, for a list.
pub fn ago(at: u64) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default();
    match now.saturating_sub(at) {
        0..=59 => "just now".into(),
        s @ 60..=3599 => format!("{} min ago", s / 60),
        s @ 3600..=86399 => format!("{} h ago", s / 3600),
        s @ 86400..=172799 => {
            let _ = s;
            "yesterday".into()
        }
        s => format!("{} days ago", s / 86400),
    }
}
