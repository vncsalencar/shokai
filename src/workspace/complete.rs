//! Completions in the SQL editors: keywords, schemas, tables, and the
//! columns of the tables a statement names. Each connection's tables come
//! from the sidebar's listing; a table's columns are asked for the first
//! time they're wanted, and kept.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use gpui_kit::component::input::{CompletionProvider, Rope};
use gpui_kit::*;
use lsp_types::{
    CompletionContext, CompletionItem, CompletionItemKind, CompletionResponse, CompletionTextEdit,
    Position, Range, TextEdit,
};

use crate::db::{DriverKind, Relation};
use crate::session::SharedConnection;

const KEYWORDS: &[&str] = &[
    "SELECT",
    "FROM",
    "WHERE",
    "AND",
    "OR",
    "NOT",
    "NULL",
    "IS",
    "IN",
    "LIKE",
    "ILIKE",
    "BETWEEN",
    "EXISTS",
    "JOIN",
    "LEFT",
    "RIGHT",
    "INNER",
    "OUTER",
    "FULL",
    "CROSS",
    "ON",
    "USING",
    "GROUP",
    "BY",
    "ORDER",
    "ASC",
    "DESC",
    "HAVING",
    "LIMIT",
    "OFFSET",
    "DISTINCT",
    "AS",
    "CASE",
    "WHEN",
    "THEN",
    "ELSE",
    "END",
    "UNION",
    "ALL",
    "INTERSECT",
    "EXCEPT",
    "WITH",
    "INSERT",
    "INTO",
    "VALUES",
    "UPDATE",
    "SET",
    "DELETE",
    "RETURNING",
    "CREATE",
    "TABLE",
    "VIEW",
    "INDEX",
    "ALTER",
    "DROP",
    "ADD",
    "COLUMN",
    "PRIMARY",
    "KEY",
    "FOREIGN",
    "REFERENCES",
    "DEFAULT",
    "UNIQUE",
    "CHECK",
    "CONSTRAINT",
    "TRUNCATE",
    "BEGIN",
    "COMMIT",
    "ROLLBACK",
    "EXPLAIN",
    "ANALYZE",
    "COUNT",
    "SUM",
    "AVG",
    "MIN",
    "MAX",
    "COALESCE",
    "CAST",
    "TRUE",
    "FALSE",
];

const REDIS_COMMANDS: &[&str] = &[
    "GET",
    "SET",
    "DEL",
    "UNLINK",
    "EXISTS",
    "EXPIRE",
    "TTL",
    "PTTL",
    "PERSIST",
    "TYPE",
    "KEYS",
    "SCAN",
    "RENAME",
    "INCR",
    "DECR",
    "INCRBY",
    "MGET",
    "MSET",
    "APPEND",
    "STRLEN",
    "HGET",
    "HSET",
    "HDEL",
    "HGETALL",
    "HKEYS",
    "HVALS",
    "HLEN",
    "HSCAN",
    "LPUSH",
    "RPUSH",
    "LPOP",
    "RPOP",
    "LRANGE",
    "LLEN",
    "LINDEX",
    "LREM",
    "SADD",
    "SREM",
    "SMEMBERS",
    "SCARD",
    "SISMEMBER",
    "SSCAN",
    "ZADD",
    "ZREM",
    "ZRANGE",
    "ZRANGEBYSCORE",
    "ZSCORE",
    "ZCARD",
    "ZINCRBY",
    "ZSCAN",
    "XADD",
    "XRANGE",
    "XLEN",
    "XREAD",
    "PUBLISH",
    "INFO",
    "DBSIZE",
    "SELECT",
    "FLUSHDB",
    "PING",
    "CONFIG",
    "CLIENT",
    "MEMORY",
    "OBJECT",
    "JSON.GET",
    "JSON.SET",
];

struct Entry {
    kind: DriverKind,
    relations: Vec<Relation>,
    connection: SharedConnection,
    /// Columns by table, once asked for; `None` while being fetched.
    columns: HashMap<String, Option<Vec<String>>>,
}

/// Every open connection's tables and the columns fetched so far.
#[derive(Default, Clone)]
pub struct Catalog(Rc<RefCell<HashMap<String, Entry>>>);

impl Global for Catalog {}

impl Catalog {
    fn global(cx: &mut App) -> Catalog {
        if cx.try_global::<Catalog>().is_none() {
            cx.set_global(Catalog::default());
        }
        cx.global::<Catalog>().clone()
    }

    /// What the sidebar lists for a connection. Columns fetched before are
    /// dropped, since the tables may have changed with the reload.
    pub fn set(
        id: &str,
        kind: DriverKind,
        relations: Vec<Relation>,
        connection: SharedConnection,
        cx: &mut App,
    ) {
        Self::global(cx).0.borrow_mut().insert(
            id.to_string(),
            Entry {
                kind,
                relations,
                connection,
                columns: HashMap::new(),
            },
        );
    }

    pub fn remove(id: &str, cx: &mut App) {
        Self::global(cx).0.borrow_mut().remove(id);
    }
}

/// Completions for one editor, on whichever connection it runs on.
pub struct SqlCompletions {
    source: Rc<RefCell<String>>,
}

impl SqlCompletions {
    /// The provider, and a handle to point it at another connection.
    pub fn new(source: &str) -> (Rc<Self>, Rc<RefCell<String>>) {
        let source = Rc::new(RefCell::new(source.to_string()));
        (
            Rc::new(Self {
                source: source.clone(),
            }),
            source,
        )
    }
}

/// A name's key in the column cache: `schema.table`, or `table`.
fn table_key(relation: &Relation) -> String {
    match &relation.schema {
        Some(schema) => format!("{schema}.{}", relation.name).to_lowercase(),
        None => relation.name.to_lowercase(),
    }
}

/// The identifier being typed before `offset`: `part` after the last dot,
/// and what came before the dot, if anything.
fn word_before(text: &str, offset: usize) -> (Option<String>, String, usize) {
    let before = &text[..offset];
    let start = before
        .char_indices()
        .rev()
        .take_while(|(_, c)| c.is_alphanumeric() || *c == '_' || *c == '.' || *c == '"')
        .last()
        .map_or(offset, |(i, _)| i);
    let word = &before[start..];
    match word.rsplit_once('.') {
        Some((qualifier, part)) => (
            Some(qualifier.trim_matches('"').to_string()),
            part.trim_matches('"').to_string(),
            offset - part.len(),
        ),
        None => (None, word.trim_matches('"').to_string(), start),
    }
}

/// The statement around the cursor: from the `;` before it to the one after.
fn statement_at(text: &str, offset: usize) -> &str {
    let start = text[..offset].rfind(';').map_or(0, |i| i + 1);
    let end = text[offset..].find(';').map_or(text.len(), |i| offset + i);
    &text[start..end]
}

/// The tables a statement reads, with their aliases: `FROM a x`, `JOIN b AS y`.
fn tables_in(statement: &str) -> Vec<(String, Option<String>)> {
    let words: Vec<&str> = statement
        .split(|c: char| c.is_whitespace() || c == ',' || c == '(' || c == ')')
        .filter(|w| !w.is_empty())
        .collect();
    let mut found = Vec::new();
    for (i, word) in words.iter().enumerate() {
        let upper = word.to_ascii_uppercase();
        if !matches!(upper.as_str(), "FROM" | "JOIN" | "UPDATE" | "INTO") {
            continue;
        }
        let Some(table) = words.get(i + 1) else {
            continue;
        };
        let table = table.replace(['"', '`', '[', ']'], "");
        let alias = match words.get(i + 2).map(|w| w.to_ascii_uppercase()) {
            Some(next) if next == "AS" => words.get(i + 3).map(|w| w.to_string()),
            Some(next) if !KEYWORDS.contains(&next.as_str()) => {
                words.get(i + 2).map(|w| w.to_string())
            }
            _ => None,
        };
        found.push((table, alias));
    }
    found
}

/// The LSP position of a byte offset: line, and UTF-16 units into it.
fn position(text: &str, offset: usize) -> Position {
    let before = &text[..offset];
    let line = before.matches('\n').count();
    let line_start = before.rfind('\n').map_or(0, |i| i + 1);
    let column: usize = before[line_start..].chars().map(char::len_utf16).sum();
    Position::new(line as u32, column as u32)
}

fn item(
    label: &str,
    kind: CompletionItemKind,
    detail: Option<String>,
    range: Range,
) -> CompletionItem {
    CompletionItem {
        label: label.to_string(),
        kind: Some(kind),
        detail,
        text_edit: Some(CompletionTextEdit::Edit(TextEdit {
            range,
            new_text: label.to_string(),
        })),
        ..Default::default()
    }
}

impl CompletionProvider for SqlCompletions {
    fn completions(
        &self,
        text: &Rope,
        offset: usize,
        _: CompletionContext,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<anyhow::Result<CompletionResponse>> {
        let source = self.source.borrow().clone();
        let full = text.to_string();
        let offset = offset.min(full.len());
        let (qualifier, part, start) = word_before(&full, offset);
        let range = Range::new(position(&full, start), position(&full, offset));
        let catalog = Catalog::global(cx);
        let Some((kind, relations, connection)) = catalog
            .0
            .borrow()
            .get(&source)
            .map(|e| (e.kind, e.relations.clone(), e.connection.clone()))
        else {
            return Task::ready(Ok(CompletionResponse::Array(Vec::new())));
        };
        let needle = part.to_lowercase();
        let matches = |name: &str| needle.is_empty() || name.to_lowercase().starts_with(&needle);

        if !kind.is_sql() {
            let commands = if kind == DriverKind::Redis {
                REDIS_COMMANDS
            } else {
                &[]
            };
            let items = commands
                .iter()
                .filter(|c| matches(c) && !needle.is_empty())
                .map(|c| item(c, CompletionItemKind::KEYWORD, None, range))
                .collect();
            return Task::ready(Ok(CompletionResponse::Array(items)));
        }

        let statement = statement_at(&full, offset);
        let used = tables_in(statement);
        // The tables whose columns are wanted: the one before the dot (by
        // name or alias), or every table the statement reads.
        let wanted: Vec<Relation> = match &qualifier {
            Some(qualifier) => {
                let named = used
                    .iter()
                    .find(|(_, alias)| {
                        alias
                            .as_deref()
                            .is_some_and(|a| a.eq_ignore_ascii_case(qualifier))
                    })
                    .map(|(table, _)| table.clone())
                    .unwrap_or_else(|| qualifier.clone());
                find_relations(&relations, &named)
            }
            None => used
                .iter()
                .flat_map(|(table, _)| find_relations(&relations, table))
                .collect(),
        };

        let mut items = Vec::new();
        match &qualifier {
            // `schema.` lists the schema's tables.
            Some(qualifier)
                if relations.iter().any(|r| {
                    r.schema
                        .as_deref()
                        .is_some_and(|s| s.eq_ignore_ascii_case(qualifier))
                }) =>
            {
                items.extend(
                    relations
                        .iter()
                        .filter(|r| {
                            r.schema
                                .as_deref()
                                .is_some_and(|s| s.eq_ignore_ascii_case(qualifier))
                                && matches(&r.name)
                        })
                        .map(|r| item(&r.name, CompletionItemKind::STRUCT, None, range)),
                );
            }
            Some(_) => {}
            None if !needle.is_empty() => {
                // Right after FROM and its like, a table is wanted.
                let previous = full[..start]
                    .split_whitespace()
                    .last()
                    .unwrap_or_default()
                    .to_ascii_uppercase();
                let wants_table = matches!(
                    previous.as_str(),
                    "FROM" | "JOIN" | "UPDATE" | "INTO" | "TABLE"
                );
                if wants_table {
                    items.extend(
                        relations
                            .iter()
                            .filter(|r| r.kind.has_rows() && matches(&r.name))
                            .map(|r| {
                                item(&r.name, CompletionItemKind::STRUCT, r.schema.clone(), range)
                            }),
                    );
                    return Task::ready(Ok(CompletionResponse::Array(items)));
                }
                items.extend(
                    KEYWORDS
                        .iter()
                        .filter(|k| matches(k))
                        .map(|k| item(k, CompletionItemKind::KEYWORD, None, range)),
                );
                let mut schemas: Vec<&str> = relations
                    .iter()
                    .filter_map(|r| r.schema.as_deref())
                    .collect();
                schemas.dedup();
                items.extend(
                    schemas
                        .into_iter()
                        .filter(|s| matches(s))
                        .map(|s| item(s, CompletionItemKind::MODULE, Some("schema".into()), range)),
                );
                items.extend(
                    relations.iter().filter(|r| matches(&r.name)).map(|r| {
                        item(&r.name, CompletionItemKind::STRUCT, r.schema.clone(), range)
                    }),
                );
            }
            None => {}
        }

        // Columns: those known now, and a fetch for the rest, which answers
        // once they arrive.
        let mut missing = Vec::new();
        {
            let mut entries = catalog.0.borrow_mut();
            let Some(entry) = entries.get_mut(&source) else {
                return Task::ready(Ok(CompletionResponse::Array(items)));
            };
            for relation in &wanted {
                match entry.columns.get(&table_key(relation)) {
                    Some(Some(columns)) => {
                        items.extend(columns.iter().filter(|c| matches(c)).map(|c| {
                            item(
                                c,
                                CompletionItemKind::FIELD,
                                Some(relation.name.clone()),
                                range,
                            )
                        }))
                    }
                    Some(None) => {}
                    None => {
                        entry.columns.insert(table_key(relation), None);
                        missing.push(relation.clone());
                    }
                }
            }
        }
        if missing.is_empty() || (needle.is_empty() && qualifier.is_none()) {
            return Task::ready(Ok(CompletionResponse::Array(items)));
        }
        let fetch = connection.run(move |connection| {
            Ok(missing
                .into_iter()
                .map(|relation| {
                    let columns = connection
                        .structure(&relation)
                        .map(|s| s.columns.into_iter().map(|c| c.name).collect())
                        .unwrap_or_default();
                    (relation, columns)
                })
                .collect::<Vec<(Relation, Vec<String>)>>())
        });
        cx.spawn(async move |_| {
            let fetched = fetch.await.unwrap_or_default();
            if let Some(entry) = catalog.0.borrow_mut().get_mut(&source) {
                for (relation, columns) in &fetched {
                    entry
                        .columns
                        .insert(table_key(relation), Some(columns.clone()));
                }
            }
            for (relation, columns) in fetched {
                items.extend(
                    columns
                        .iter()
                        .filter(|c| needle.is_empty() || c.to_lowercase().starts_with(&needle))
                        .map(|c| {
                            item(
                                c,
                                CompletionItemKind::FIELD,
                                Some(relation.name.clone()),
                                range,
                            )
                        }),
                );
            }
            Ok(CompletionResponse::Array(items))
        })
    }

    fn is_completion_trigger(&self, _: usize, new_text: &str, _: &mut App) -> bool {
        new_text == "."
            || (!new_text.is_empty() && new_text.chars().all(|c| c.is_alphanumeric() || c == '_'))
    }
}

/// The relations a name in a statement refers to: `schema.table` exactly,
/// or a bare table name in any schema.
fn find_relations(relations: &[Relation], name: &str) -> Vec<Relation> {
    let name = name.trim_matches('"').to_lowercase();
    let exact: Vec<Relation> = relations
        .iter()
        .filter(|r| table_key(r) == name)
        .cloned()
        .collect();
    if !exact.is_empty() {
        return exact;
    }
    relations
        .iter()
        .filter(|r| r.kind.has_rows() && r.name.to_lowercase() == name)
        .cloned()
        .collect()
}
