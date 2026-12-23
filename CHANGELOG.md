# Changelog

All notable changes to Shōkai are listed here. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow [Semantic Versioning](https://semver.org/). While the version starts with 0, a minor release may change behaviour or saved files in ways a 1.0 wouldn't.

## [Unreleased]

### Added
- A value panel beside table grids, query results and notebooks (`⌘I`), following the selection. Value mode shows the selected value in an editor that highlights, folds, searches and wraps, JSON spread out with Format and Compact and a check that says where it stops being valid. Row mode lists every column of the selected row, with long values and JSON expanding in place; a click selects the cell, a double click opens it in Value mode. A notebook has one panel, on whichever cell's result was selected last, toggled from each cell's header
- JSON values edit in the value panel, and `⇧↵` edits any value there; `⌘↵` applies, `Esc` cancels. A column declared JSON won't take invalid JSON. JSON whose layout alone changed is no edit, and changed JSON is stored on one line again when it was on one line, its numbers and key order exactly as written
- Motion: the value panel slides in and out, the pending-changes bar slides up and away, a changed cell lights up, error banners and the filter bar rise in, views and new results fade in, a working tab's icon pulses, and the sidebar's chevrons turn. All of it holds still when the system asks for reduced motion

### Changed
- Shōkai is written in [Blood](https://blood-lang.org) instead of Rust, with Blood's `ui` package in place of gpui. Connections, projects, settings, notebooks, layouts, query history, themes and saved passwords stay where they were, in the same formats.
- wgpu-native and DuckDB are libraries beside the program now, instead of parts of it. They, OpenSSL and the window's other libraries are loaded when something first needs them, so the command line starts in about half the time and memory, and runs on a server that has none of them.
- `shokai query` prints a table of many rows in half the time.
- A notebook file that can't be read is kept beside the new one, as `….json.corrupt-` and the time, instead of being replaced.
- Shōkai is open source under the MIT license.

### Removed
- Builds for macOS, Windows and Linux on ARM64. Only Linux on x86-64 is built: the code for macOS has never been compiled, Windows has only stubs for the window, and ARM64 hasn't been tried.
- The build without the window (`--no-default-features`, the flake's `shokai-cli` package and the NixOS module's `gui` option). The command line and the MCP server are in the one program.

### Fixed
- `shokai connection add --no-save-password` saves the connection on a machine with no credential store, such as a server reached over SSH.
- Editing or copying a value over 64 KB in a table without a primary key (PostgreSQL, SQLite, DuckDB) takes the whole value. The grid took the part it had loaded for all of it, so committing an edit could drop the rest.
- A comment above a statement no longer gets it past a read-only connection or one that asks before writes: `-- set …` or `-- exists …` on ClickHouse, and `-- from …`, `-- summarize …` or `-- pivot …` on DuckDB.
- Two notebooks made within a millisecond, as an assistant can through MCP, no longer overwrite each other.

## [0.1.0] - 2026-10-11

The first public release. Shōkai is a personal project, written entirely by AI (Claude, through Claude Code); see the README for what that means for support.

### Engines
- PostgreSQL, MySQL and MariaDB, SQL Server and Azure SQL, ClickHouse (over HTTP), MongoDB, and Redis with the servers that speak its protocol (Valkey, KeyDB, Dragonfly); SQLite and DuckDB files
- Each engine's values shown exactly as the server formats them: enums, arrays, JSON, extension types, DuckDB lists and structs, BSON as Extended JSON
- Redis databases as tables of keys with type, TTL and value, editable in place; MongoDB collections as tables of documents, with mongosh-style statements in the editor

### Connections
- A connections screen that fills itself from a pasted URL or connection string: libpq keyword strings, several Postgres hosts, `jdbc:` URLs, ADO.NET and ODBC strings, Go MySQL DSNs, Prisma and PlanetScale TLS parameters, `sqlite:` and `file:` paths, Redis sockets
- TLS with every mode from `disable` to `verify-full`, CA and client certificates; SSH tunnels through the system's `ssh`; Unix sockets
- Passwords and SSH secrets kept in the macOS Keychain, Windows Credential Manager or Secret Service, never on disk
- Colour tags (Local, Development, Staging, Production) and per-connection safety: confirm writes, or read-only, enforced by the server where it can be; Production confirms writes by default
- Projects: named sets of connections that open together in one window and keep their tabs and layout

### Browsing and editing
- A tree of connections, schemas, tables, views, materialized views, foreign tables, sequences, functions, procedures and triggers, with a fuzzy filter
- Tables load a page at a time, sort on the server, and filter by column, comparison and value or a hand-written condition (`⌘F`)
- Inline editing, adding, duplicating and deleting rows, committed in one transaction; each edited row must match exactly one row, or nothing is committed
- Tables without a primary key are editable too: rows are found by a unique index, by key columns you choose, by the engine's row id (Postgres `ctid`, SQLite and DuckDB `rowid`), or, in MySQL and SQL Server, by every column that compares exactly
- Structure (columns, indexes, foreign keys) and each object's `CREATE` statement; "Open referenced row" follows a foreign key
- Diagrams of a database, a schema or one table's relations: tables as boxes of columns and indexes, foreign keys as lines, laid out automatically, rearranged by dragging and remembered, zoomable, and copyable as Mermaid
- Export a table or result as CSV, TSV, JSON, JSON Lines, SQL `INSERT`s or Markdown; import CSV into a table

### Queries and notebooks
- Query tabs with syntax highlighting, completion of keywords, tables and columns (by alias too), running just the selection, and cancel
- Query history per connection (`⌘Y`); `.sql` files open and save
- Notebooks: SQL in cells, Jupyter style, every run kept with its result, and any two runs of a cell diffed row by row

### Workspace
- Tabs that drag, reorder and split; the layout and every query tab's text come back next time
- Separate connections for the table list, for table tabs (a small pool) and for each query tab and notebook, so a slow page or query holds up nothing else; a page no longer wanted is cancelled on the server
- A command palette (`⌘P`) for open tabs, tables, notebooks and commands
- Eight bundled themes plus your own, live-reloaded; separate fonts and sizes for the interface, grids and editor; UI scale
- Vim or Helix keys in every editor

### Command line and MCP
- `shokai connection`, `project`, `query`, `tables`, `describe` and `databases`, sharing the app's saved connections, projects and credential store and honouring each connection's safety; table, CSV, TSV, JSON, JSON Lines and Markdown output
- `shokai mcp`: a local MCP server for AI assistants such as Claude Code, Claude Desktop and Cursor, with tools to list connections, projects, databases and tables, describe a table, and run read-only queries, plus `execute` behind `--allow-writes`; it can be narrowed to some connections or projects, and caps rows, value sizes and statement time
- The MCP server works with notebooks too: list and read them, see a cell's run history and diff two runs, create notebooks, add and edit cells, and run them, keeping each run as the app does; and it can search a connection's query history. A notebook open in the app shows these changes as they happen
- Install the `shokai` command on the `PATH` from the app's menu, the palette or Preferences, or with `shokai install-cli`
- The connections screen picks up connections and projects saved from the command line while it is open

### Platforms
- macOS 11 or later (Apple silicon and Intel), Windows 10 or later (x64 and ARM), Linux (x86_64 and ARM64, glibc 2.35 or later)

[Unreleased]: https://github.com/vncsalencar/shokai/compare/v0.1.0...HEAD
[0.1.0]: https://github.com/vncsalencar/shokai/releases/tag/v0.1.0
