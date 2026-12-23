# Features

Everything querydo 0.1.0 does, and at the end what it does not. Shortcuts are those of macOS; on Linux, `⌘` is `Ctrl`. Settings › Keyboard Shortcuts lists them all. They cannot be changed yet.

## Connections

- PostgreSQL, MySQL, MariaDB, SQL Server, SQLite and Qdrant. The app and `qd` share the saved connections.
- Passwords and API keys stay in the macOS Keychain or, on Linux, in the keyring (Secret Service). They are never written to a file.
- SSH tunnels with a password, a key or the SSH agent, through one jump host, or by a name from `~/.ssh/config`, however long its chain. A new host key is shown for you to trust. Databases on the same route share one SSH session.
- TLS with a check of the server's certificate and name, your own CA file, and client certificates. A server other than this computer is checked unless you say otherwise.
- A connection that fails says what to do about it, with a button that goes there.
- Folders inside folders, moved by dragging. Duplicate copies a connection with its password.
- Environments, such as Production, Staging and Development or your own, give a connection a label, a color and its safety settings.

## Safety

- **Read-only connections.** The session is opened read-only where the database can do that, and only statements that read are sent. SQL Server has no such session, so there the check of the statement is the only guard. New connections in Production start read-only.
- **Dangerous statements ask first:** `UPDATE` and `DELETE` without `WHERE`, `DROP`, `TRUNCATE`, `ALTER … DROP`. Run Script reads the whole script before its first statement runs.
- **Manual commit.** The status bar shows the open transaction, with Commit and Rollback.
- **Edits are reviewed.** Changed cells and rows become SQL that you read before it is saved.
- The app runs a statement of yours only when you ask for it. Opening a saved query, or the app with its tabs of last time, runs nothing.

For production, use an account that cannot write as well: [Read-only accounts](read-only-accounts.md).

## SQL editor

- Tabs grouped by connection, colored for the database of the tab. Tabs and unsaved text come back after a restart.
- Run the statement at the cursor or the selection (`⌘↩`), or the whole script (`⇧⌘↩`). `⌘.` cancels on the server.
- **Checked as you type.** A second after the last key, the server is asked about the statement at the cursor without running it. The wrong word gets a red wavy line, or the lines a red bar when the server does not say where. Settings › Editor turns this off.
- Suggestions for tables, columns and keywords, quoted where the database needs it.
- Format SQL in the dialect of the tab; only white space and the case of keywords change.
- Find and Replace. `.sql` files, and queries saved in the app under their connection.
- History of every statement run in the app, searched by text, connection and time. Statements that hold a password are not kept.

## Results

- The first 200 rows at once, more as you scroll; a million rows scroll smoothly. A result stops loading at 256 MB and says so.
- Sort, filter and find in the loaded rows. Pin columns. Copy cells, rows and columns.
- Select a block of cells to see Sum, Avg, Count, Min and Max, summed exactly.
- A panel for long text, JSON and binary values.
- One tab per result. A line `-- name: Monthly sales` above a statement names its tab, and a pinned tab keeps its rows through the next runs.

## Tables

- The tree shows schemas, tables and views, and under each table its columns, constraints, foreign keys, references, indexes and triggers. Tables can show their size and be sorted by it.
- A table opens in a tab. **Data** reads it on the server with `WHERE` and `ORDER BY` boxes; a foreign key cell opens the row it points to. **Properties** shows the structure and the DDL.
- Edit cells and add, duplicate or delete rows of a table with a primary key.
- **Visual Query** builds a `SELECT` on a canvas: tables joined along their foreign keys, columns, computed columns, grouping by value, day, month or year, nested filters, sorting, subqueries up to three levels deep, and rows that have or lack related rows. Show SQL writes it in the dialect of the database; Open in Query Editor puts it in a new tab and does not run it.

## Moving data

- Export a result, or only the selected rows, to CSV, TSV, JSON, JSON Lines or `INSERT` statements; compressed, or split into files. A large export has its own connection, so the tab stays usable.
- Export Tables writes many tables to a folder.
- Import a CSV file into a table: a preview with the columns matched by name, then one transaction. A bad row leaves the table unchanged.
- Copy Tables copies tables to another connection of the same kind, and creates those that are missing. A connection in Production is never a target.

## Qdrant

Read only: querydo has no request that writes to Qdrant.

- Collections open in a tab with the payload as columns. Filter with a form or with Qdrant's JSON, sort by an indexed key, open one point with its vectors, find similar points, export.
- **Visualize** places up to 5,000 points on a map (UMAP), or up to 500 in a graph of nearest neighbors, colored by a payload key. Pick a point, select an area, find by text. The layout is computed on your computer. It needs Qdrant 1.12 or later.

## Outside the window

- [`qd`](cli.md), the command line tool.
- [An MCP server](mcp.md), so that an AI agent can write SQL against your real schema.

## Look

- Light and dark. The fonts of the interface and of the code can be chosen; eleven with open licenses come with the app.
- On macOS a menu bar; on Linux the same menus in the window.

## What it does not do

- Windows is not supported, and there is no plan for it yet.
- No databases other than those above. MongoDB is planned next; the [README](../README.md#supported-databases) says what is being considered.
- No diagrams of a whole schema, no backup and restore, no management of users and rights.
- No writing to Qdrant.
- No sync between computers, and no account.
