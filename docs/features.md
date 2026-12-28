# Features

Everything querydo 0.3.0 does, and at the end what it does not. Shortcuts are those of macOS; on Linux, `⌘` is `Ctrl`. Settings › Keyboard Shortcuts lists them all. They cannot be changed yet.

## Connections

- PostgreSQL, MySQL, MariaDB, SQL Server, SQLite, MongoDB and Qdrant. The app and `qd` share the saved connections.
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

## MongoDB

The app reads collections, edits, adds and deletes documents, and updates or deletes many of them at once. It also creates and drops indexes and collections. `qd` and AI agents only read MongoDB.

- Connect to one server, to a replica set, or by a `mongodb+srv://` name. An address pasted into Host fills in the fields.
- A collection or a view opens in a tab with the keys of its documents as columns, more documents as you scroll. A key that a document does not have is a dash, apart from `NULL`.
- A click on a row number shows the whole document, as a tree or as JSON.
- Filter by typing, as in `mongosh`: `{total: {$gte: 400}, status: 'paid'}`. Key names are suggested with their types, and a mistake is shown at its place before anything is sent. Filter… in a column's menu writes the condition for you.
- Count says how many documents match. When a filter finds nothing because it compares an ObjectId with text, the app says so and corrects it with one click.
- A click on a column head sorts, `⇧` and a click add a second key. When no index can serve the sort of a large collection, a line says that the server reads all of it, and you can cancel.
- A key inside an object, such as `address.city`, becomes a column from the menu of the document's tree, without a question to the server.
- Copy for mongosh writes a value, or whole documents, as the shell reads them: `ObjectId('…')`, `ISODate('…')`.
- Pipeline, beside Data in the same tab, runs an aggregation pipeline written as in `mongosh`. Run it whole, or up to one stage to see what comes out there; the stages after it are dimmed. Nothing is sent until you press Run, and `$out` and `$merge` are never sent.
- While you type a pipeline, stages are suggested with a few words about each, and so are the keys of the documents. Start from Filter puts the filter and sort of the documents at the front of the pipeline.
- Follow an id: press `⌘↓` on a cell such as `customer_id` and the document opens in the tab of its collection, with a button back. MongoDB keeps no relations, so the first time the app asks where the key points; the connection remembers it. An array of ids opens all of its documents.
- Edit a value in the grid, as in a SQL table. It keeps its type: `150` typed over a `Decimal128` is a `Decimal128`. The type is shown beside the cell, and `⌥↓` chooses another. Remove Key and Set to NULL are two items of the menu.
- Edit any value of a document in its tree, beside the grid: inside an object, or an item of an array such as `items.0.quantity`. Add Key After puts a new key there. Changed, new and removed keys are marked until you save, and only the places that changed are sent.
- Add Row, Duplicate Row and Delete Row work as in a SQL table. A new document has only the keys you fill in, and an `ObjectId` made for it unless you type another `_id`. A copy has every key but `_id`, also those without a column. One save deletes up to 10,000 documents.
- Review & Save… shows the `insertOne`, `updateOne` and `deleteOne` commands before they are sent. querydo first reads the documents again and compares them: if another program changed a value you edited, or anything in a document you delete, nothing is saved, and Read Again shows what is there now. On a replica set all changes are saved, or none. A standalone server has no transactions, and the dialog says what that means.
- Change All, beside the filter, updates or deletes every document that the filter finds. Write the change as in `mongosh`: `{$set: {status: 'cancelled'}}`, or a pipeline. Before anything is written you see how many documents match, the first five before and after, and the command. Up to 10,000 documents are changed together or not at all; more are written in groups, with a progress bar and Cancel. On a server without transactions they are written one after another.
- When the server refuses a document, the run stops and says how many were changed. Show It opens that document, and Continue does the rest once you have corrected it. On Production, and when there is no filter, you type the name of the collection first.
- On Production, saving takes a click on Save to Production. A connection can be made read-only in its settings.
- Properties, the third part of the tab, shows about how many documents there are, the sizes, the indexes with their options, and the pipeline of a view. It reads no document.
- Create Index… in Properties takes the keys and their order, a name, unique, a condition and a time limit, and shows the command as `mongosh` takes it. While the server builds the index you see how far it is, and Stop ends it; it goes on when you close the tab or the app. When a time limit would delete documents at once, the app says how many, and you type the name of the collection.
- Drop Index… says which searches lose the index and shows the command that creates it again. On Production you type the name of the index.
- New Collection… in the menu of a database asks for a name. Drop Collection… says how many documents and indexes go, which views will be empty, and whether the database disappears with its last collection; you type the name of the collection first. Drop View… shows the command.
- After a drop, the tab of the collection keeps the documents it had loaded, so you can still copy and export them.
- Export the documents of a tab, the rows you picked, or a whole collection to CSV, TSV, JSON or JSON Lines, also with gzip. JSON has whole documents, as `mongoexport` writes them, so `mongoimport` can load them again. Documents that are not loaded yet are read from the server while you go on working.
- History keeps the filters, sorts and pipelines that ran. Open one again and its text is back in the tab, waiting for Run.
- An AI agent sees the collections, indexes and the names of the keys, never a value, and can have a filter or a pipeline checked: see [AI agents](mcp.md#mongodb).

## Outside the window

- [`qd`](cli.md), the command line tool.
- [An MCP server](mcp.md), so that an AI agent can write SQL, or a pipeline for MongoDB, against your real schema.

## Look

- Light and dark. The fonts of the interface and of the code can be chosen; eleven with open licenses come with the app.
- On macOS a menu bar; on Linux the same menus in the window.

## What it does not do

- Windows is not supported, and there is no plan for it yet.
- No databases other than those above. The [README](../README.md#supported-databases) says what is being considered.
- No diagrams of a whole schema, no backup and restore, no management of users and rights.
- No writing to Qdrant. In MongoDB, no renaming of collections and no options for a new one.
- No sync between computers, and no account.
