//! Key columns the user chose for tables that have no key of their own,
//! kept in `row_keys.json` in the config directory, by connection and
//! table, so they apply every time the table opens.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use crate::db::Relation;

/// Connection id → `schema.table` → columns.
type Keys = BTreeMap<String, BTreeMap<String, Vec<String>>>;

fn path() -> Option<PathBuf> {
    crate::paths::config_dir().map(|dir| dir.join("row_keys.json"))
}

fn table(relation: &Relation) -> String {
    match &relation.schema {
        Some(schema) => format!("{schema}.{}", relation.name),
        None => relation.name.clone(),
    }
}

fn load() -> Keys {
    path()
        .and_then(|path| fs::read_to_string(path).ok())
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

/// The columns chosen for a table, if any were.
pub fn get(connection: &str, relation: &Relation) -> Option<Vec<String>> {
    load()
        .get(connection)?
        .get(&table(relation))
        .filter(|columns| !columns.is_empty())
        .cloned()
}

/// Remembers the columns chosen for a table, or forgets them with none.
pub fn set(connection: &str, relation: &Relation, columns: &[String]) {
    let mut keys = load();
    let tables = keys.entry(connection.to_string()).or_default();
    if columns.is_empty() {
        tables.remove(&table(relation));
    } else {
        tables.insert(table(relation), columns.to_vec());
    }
    keys.retain(|_, tables| !tables.is_empty());
    let Some(path) = path() else {
        return;
    };
    let written = serde_json::to_string_pretty(&keys)
        .map_err(anyhow::Error::from)
        .and_then(|json| {
            if let Some(dir) = path.parent() {
                fs::create_dir_all(dir)?;
            }
            let temp = path.with_extension("json.tmp");
            fs::write(&temp, json)?;
            fs::rename(&temp, &path)?;
            Ok(())
        });
    if let Err(error) = written {
        tracing::warn!(%error, "couldn't save the chosen key columns");
    }
}
