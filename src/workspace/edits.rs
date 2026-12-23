//! A table's loaded rows and the edits waiting to be committed. Kept free of
//! UI so the rules for turning edits into statements can be tested alone.

use anyhow::{Result, bail};

use crate::db::{self, ColumnValue, RowChange, RowKey};

/// A cell's value as text, `None` for NULL.
pub type Value = Option<String>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    /// Read from the database.
    Loaded,
    /// Added in the grid and not yet inserted.
    Added,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub origin: Origin,
    /// The values as loaded. All NULL for added rows.
    original: db::Row,
    /// The engine's id for the row, for tables edited by it.
    row_id: Option<String>,
    /// Cells the user changed, by column. Few rows have any, so most rows
    /// carry none of the cost.
    edits: Vec<(usize, Value)>,
    pub deleted: bool,
}

impl Row {
    fn loaded(values: db::Row, row_id: Option<String>) -> Self {
        Self {
            original: values,
            row_id,
            edits: Vec::new(),
            origin: Origin::Loaded,
            deleted: false,
        }
    }

    fn added(width: usize) -> Self {
        Self {
            original: (0..width).map(|_| None::<&str>).collect(),
            row_id: None,
            edits: Vec::new(),
            origin: Origin::Added,
            deleted: false,
        }
    }

    fn edit(&self, col: usize) -> Option<&Value> {
        self.edits.iter().find(|(c, _)| *c == col).map(|(_, v)| v)
    }

    /// The value shown in the grid: the edit if there is one.
    pub fn value(&self, col: usize) -> Option<&str> {
        match self.edit(col) {
            Some(value) => value.as_deref(),
            None => self.original.get(col),
        }
    }

    /// The value as loaded.
    pub fn original(&self, col: usize) -> Option<&str> {
        self.original.get(col)
    }

    /// Whether the shown value is only the start of a longer one.
    pub fn is_cut(&self, col: usize) -> bool {
        self.edit(col).is_none() && self.original.is_cut(col)
    }

    pub fn is_edited(&self, col: usize) -> bool {
        self.edit(col).is_some()
    }

    fn has_edits(&self) -> bool {
        !self.edits.is_empty()
    }

    fn is_pending(&self) -> bool {
        match self.origin {
            Origin::Added => true,
            Origin::Loaded => self.deleted || self.has_edits(),
        }
    }
}

#[derive(Debug, Default)]
pub struct EditableRows {
    width: usize,
    rows: Vec<Row>,
    /// How many rows came from the database. They come first; added rows
    /// follow them.
    loaded: usize,
}

impl EditableRows {
    pub fn new(width: usize) -> Self {
        Self {
            width,
            rows: Vec::new(),
            loaded: 0,
        }
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn row(&self, ix: usize) -> &Row {
        &self.rows[ix]
    }

    /// How many rows came from the database, which is the offset of the
    /// next page.
    pub fn loaded_len(&self) -> usize {
        self.loaded
    }

    /// The last loaded row's values in these columns, as loaded: where the
    /// next page starts when pages follow the key.
    pub fn last_loaded(&self, columns: &[usize]) -> Option<Vec<String>> {
        let row = self.rows[..self.loaded].last()?;
        columns
            .iter()
            .map(|&col| row.original(col).map(String::from))
            .collect()
    }

    /// The last loaded row's id, where the next page starts when pages
    /// follow the engine's row ids.
    pub fn last_row_id(&self) -> Option<String> {
        self.rows[..self.loaded].last()?.row_id.clone()
    }

    /// Adds a page of rows from the database, before any added rows so those
    /// stay at the bottom. With `row_ids`, each row's last value is its id,
    /// which is kept apart from the values shown.
    pub fn append_loaded(&mut self, rows: impl IntoIterator<Item = db::Row>, row_ids: bool) {
        let at = self.loaded;
        let page = rows
            .into_iter()
            .map(|row| {
                if !row_ids {
                    return Row::loaded(row, None);
                }
                let (values, id) = row.split_last();
                Row::loaded(values, id)
            })
            .collect::<Vec<_>>();
        self.loaded += page.len();
        self.rows.splice(at..at, page);
    }

    pub fn set(&mut self, row: usize, col: usize, value: Value) {
        let row = &mut self.rows[row];
        row.edits.retain(|(c, _)| *c != col);
        // Typing a loaded cell's own value back is no change at all; a cut
        // value never equals its own start.
        let unchanged = row.origin == Origin::Loaded
            && !row.original.is_cut(col)
            && row.original.get(col) == value.as_deref();
        if !unchanged {
            row.edits.push((col, value));
        }
    }

    /// Marks a loaded row for deletion, or brings it back if it already is.
    /// An added row is simply dropped.
    pub fn toggle_delete(&mut self, row: usize) {
        match self.rows[row].origin {
            Origin::Added => {
                self.rows.remove(row);
            }
            Origin::Loaded => self.rows[row].deleted = !self.rows[row].deleted,
        }
    }

    /// Appends an empty row and returns its index.
    pub fn add(&mut self) -> usize {
        self.rows.push(Row::added(self.width));
        self.rows.len() - 1
    }

    /// Appends a copy of a row, leaving out the primary key so the database
    /// can assign a new one, and returns its index.
    pub fn duplicate(&mut self, row: usize, primary_key: &[usize]) -> usize {
        let mut copy = Row::added(self.width);
        for col in (0..self.width).filter(|c| !primary_key.contains(c)) {
            let value = self.rows[row].value(col).map(String::from);
            copy.edits.push((col, value));
        }
        self.rows.push(copy);
        self.rows.len() - 1
    }

    pub fn change_count(&self) -> usize {
        self.rows.iter().filter(|r| r.is_pending()).count()
    }

    pub fn discard(&mut self) {
        self.rows.retain(|r| r.origin == Origin::Loaded);
        for row in &mut self.rows {
            row.edits.clear();
            row.deleted = false;
        }
    }

    /// What finds a loaded row again, as `key` says: its key columns, its
    /// row id followed by its other values, or all its values. Values cut
    /// short for display are left out, since they'd never match.
    pub fn key_of(&self, row: usize, columns: &[String], key: &RowKey) -> Result<Vec<ColumnValue>> {
        let row = &self.rows[row];
        let whole = |col: usize| -> Option<ColumnValue> {
            (!row.original.is_cut(col))
                .then(|| (columns[col].clone(), row.original(col).map(String::from)))
        };
        match key {
            RowKey::RowId(name) => {
                let Some(id) = &row.row_id else {
                    bail!("this row's id wasn't loaded; reload and try again");
                };
                let mut values = vec![(name.clone(), Some(id.clone()))];
                values.extend((0..columns.len()).filter_map(whole));
                Ok(values)
            }
            RowKey::AllColumns => Ok((0..columns.len()).filter_map(whole).collect()),
            key => key
                .columns()
                .unwrap_or_default()
                .iter()
                .map(|name| {
                    let Some(col) = columns.iter().position(|c| c == name) else {
                        bail!("the key column {name} isn't loaded");
                    };
                    if row.original.is_cut(col) {
                        bail!("the key column {name} holds a value too long to match");
                    }
                    Ok((name.clone(), row.original(col).map(String::from)))
                })
                .collect(),
        }
    }

    /// The statements that apply the pending edits: deletions first, so a
    /// unique value freed by a deleted row can be reused, then updates, then
    /// insertions.
    pub fn changes(&self, columns: &[String], row_key: &RowKey) -> Result<Vec<RowChange>> {
        let how = row_key.matching();
        let key = |ix: usize| self.key_of(ix, columns, row_key);
        let edited = |row: &Row| -> Vec<ColumnValue> {
            let mut edits = row.edits.clone();
            edits.sort_by_key(|(col, _)| *col);
            edits
                .into_iter()
                .map(|(col, value)| (columns[col].clone(), value))
                .collect()
        };

        let mut deletes = Vec::new();
        let mut updates = Vec::new();
        let mut inserts = Vec::new();
        for (ix, row) in self.rows.iter().enumerate() {
            match row.origin {
                Origin::Loaded if row.deleted => {
                    deletes.push(RowChange::Delete { key: key(ix)?, how })
                }
                Origin::Loaded if row.has_edits() => updates.push(RowChange::Update {
                    key: key(ix)?,
                    values: edited(row),
                    how,
                }),
                Origin::Loaded => {}
                Origin::Added => inserts.push(RowChange::Insert {
                    values: edited(row),
                }),
            }
        }
        deletes.extend(updates);
        deletes.extend(inserts);
        Ok(deletes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splitting_off_the_row_id_keeps_the_cut_mark() {
        let mut builder = db::RowBuilder::new(4);
        builder.push(Some("whole"));
        builder.push(None);
        builder.push(Some("ok"));
        builder.push(Some("7"));
        let mut rows = EditableRows::new(3);
        rows.append_loaded([builder.finish()], true);

        let row = rows.row(0);
        assert_eq!(row.row_id.as_deref(), Some("7"));
        assert_eq!(
            row.original.to_vec(),
            [Some("whol".into()), None, Some("ok".into())]
        );
        assert!(row.is_cut(0));
        assert!(!row.is_cut(1) && !row.is_cut(2));

        // The start of a cut value isn't the value, so typing it is an edit.
        rows.set(0, 0, Some("whol".into()));
        assert!(rows.row(0).is_edited(0));
    }
}
