//! `shokai query`, `tables`, `describe` and `databases`: reading a
//! database from the command line. The MCP server answers with the same
//! helpers.

use std::io::{BufRead as _, IsTerminal as _, Write as _};

use anyhow::{Context as _, Result, bail};
use serde_json::{Value, json};

use super::output::{Table, print_json, print_result};
use super::{DescribeArgs, QueryArgs, TablesArgs, Target, TargetArgs};
use crate::connections::Safety;
use crate::db::{Connection, Limits, Relation, RelationKind, TableStructure};

pub fn query(args: QueryArgs) -> Result<()> {
    let target = Target::resolve(&args.connection)?;
    let text = match (&args.sql, &args.file) {
        (Some(sql), _) => sql.clone(),
        (None, Some(path)) => std::fs::read_to_string(path)
            .with_context(|| format!("couldn't read {}", path.display()))?,
        (None, None) => super::read_stdin()?,
    };
    if text.trim().is_empty() {
        bail!("nothing to run");
    }
    let mut connection = target.connect()?;
    let safety = target.safety();
    if safety != Safety::Off && connection.writes(&text).unwrap_or(true) {
        match safety {
            Safety::ReadOnly => bail!("{} is read-only, and this would change it", target.name()),
            _ if args.yes => {}
            _ => confirm(&target.name())?,
        }
    }
    let limits = Limits {
        max_rows: args.max_rows,
        ..Limits::default()
    };
    let result = connection.execute_with(&text, limits)?;
    print_result(&result, args.format)
}

/// Asks on the terminal before running something that writes on a
/// connection that asks first. Without a terminal to ask on, `--yes` is
/// the only way through.
fn confirm(name: &str) -> Result<()> {
    if !std::io::stdin().is_terminal() || !std::io::stderr().is_terminal() {
        bail!("{name} asks before anything that writes; pass --yes to run this");
    }
    eprint!("This changes data or schema on {name}. Run it? [y/N] ");
    std::io::stderr().flush().ok();
    let mut answer = String::new();
    std::io::stdin().lock().read_line(&mut answer)?;
    if !matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
        bail!("not run");
    }
    Ok(())
}

pub fn tables(args: TablesArgs) -> Result<()> {
    let target = Target::resolve(&args.target.connection)?;
    let mut connection = target.connect()?;
    let relations: Vec<Relation> = connection
        .relations()?
        .into_iter()
        .filter(|r| args.schema.is_none() || r.schema == args.schema)
        .collect();
    if args.json.json {
        return print_json(&relations.iter().map(relation_json).collect::<Vec<_>>());
    }
    let mut table = Table::new(["SCHEMA", "NAME", "KIND"]);
    for r in relations {
        table.push([
            r.schema.clone().unwrap_or_default(),
            r.name.clone(),
            kind_name(r.kind).to_string(),
        ]);
    }
    table.print();
    Ok(())
}

pub fn describe(args: DescribeArgs) -> Result<()> {
    let target = Target::resolve(&args.target.connection)?;
    let mut connection = target.connect()?;
    let relation = find_relation(connection.as_mut(), &args.table)?;
    let structure = connection.structure(&relation)?;
    if args.json.json {
        return print_json(&structure_json(&relation, &structure));
    }
    println!("{} ({})", relation.display_name(), kind_name(relation.kind));
    let mut columns = Table::new(["COLUMN", "TYPE", "NULL", "DEFAULT", "KEY"]);
    for c in &structure.columns {
        columns.push([
            c.name.clone(),
            c.data_type.clone(),
            if c.nullable { "yes" } else { "no" }.into(),
            c.default.clone().unwrap_or_default(),
            if c.primary_key { "PK" } else { "" }.into(),
        ]);
    }
    columns.print();
    if !structure.indexes.is_empty() {
        println!();
        let mut indexes = Table::new(["INDEX", "COLUMNS", "UNIQUE"]);
        for i in &structure.indexes {
            indexes.push([
                i.name.clone(),
                i.columns.join(", "),
                if i.primary {
                    "primary"
                } else if i.unique {
                    "yes"
                } else {
                    ""
                }
                .into(),
            ]);
        }
        indexes.print();
    }
    if !structure.foreign_keys.is_empty() {
        println!();
        let mut keys = Table::new(["FOREIGN KEY", "COLUMNS", "REFERENCES"]);
        for k in &structure.foreign_keys {
            keys.push([
                k.name.clone(),
                k.columns.join(", "),
                format!(
                    "{}({})",
                    k.target().display_name(),
                    k.ref_columns.join(", ")
                ),
            ]);
        }
        keys.print();
    }
    Ok(())
}

pub fn databases(args: TargetArgs) -> Result<()> {
    let target = Target::resolve(&args.connection)?;
    let mut connection = target.connect()?;
    for name in connection.databases()? {
        println!("{name}");
    }
    Ok(())
}

pub fn kind_name(kind: RelationKind) -> &'static str {
    match kind {
        RelationKind::Table => "table",
        RelationKind::View => "view",
        RelationKind::MaterializedView => "materialized view",
        RelationKind::ForeignTable => "foreign table",
        RelationKind::Sequence => "sequence",
        RelationKind::Function => "function",
        RelationKind::Procedure => "procedure",
        RelationKind::Trigger => "trigger",
    }
}

pub fn relation_json(relation: &Relation) -> Value {
    json!({
        "schema": relation.schema,
        "name": relation.name,
        "kind": kind_name(relation.kind),
    })
}

pub fn structure_json(relation: &Relation, structure: &TableStructure) -> Value {
    json!({
        "schema": relation.schema,
        "name": relation.name,
        "kind": kind_name(relation.kind),
        "columns": structure.columns.iter().map(|c| json!({
            "name": c.name,
            "type": c.data_type,
            "nullable": c.nullable,
            "default": c.default,
            "primary_key": c.primary_key,
        })).collect::<Vec<_>>(),
        "indexes": structure.indexes.iter().map(|i| json!({
            "name": i.name,
            "columns": i.columns,
            "unique": i.unique,
            "primary": i.primary,
        })).collect::<Vec<_>>(),
        "foreign_keys": structure.foreign_keys.iter().map(|k| json!({
            "name": k.name,
            "columns": k.columns,
            "references": {
                "schema": k.ref_schema,
                "table": k.ref_table,
                "columns": k.ref_columns,
            },
        })).collect::<Vec<_>>(),
    })
}

/// A relation by `name` or `schema.name`, as the connection lists it. A
/// name in several schemas is an error naming them, unless one is the
/// engine's default schema.
pub fn find_relation(connection: &mut dyn Connection, name: &str) -> Result<Relation> {
    let relations = connection.relations()?;
    let exact: Vec<&Relation> = relations.iter().filter(|r| r.name == name).collect();
    let found = match exact.as_slice() {
        [one] => Some(*one),
        [] => name.split_once('.').and_then(|(schema, table)| {
            relations
                .iter()
                .find(|r| r.schema.as_deref() == Some(schema) && r.name == table)
        }),
        many => {
            const DEFAULTS: [&str; 4] = ["public", "dbo", "main", "default"];
            match many
                .iter()
                .find(|r| r.schema.as_deref().is_none_or(|s| DEFAULTS.contains(&s)))
            {
                Some(one) => Some(*one),
                None => bail!(
                    "“{name}” is in several schemas; name one: {}",
                    many.iter()
                        .map(|r| r.display_name())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            }
        }
    };
    found
        .cloned()
        .with_context(|| format!("no table or view named “{name}”"))
}
