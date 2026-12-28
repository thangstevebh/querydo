# Changelog

What changes for people who use querydo, newest first. Contributors are named beside their changes.

querydo is a beta until version 1.0. Until then a new version may change a file format or a command; the entry says so, and what to do.

## 0.3.0 (2026-12-28)

querydo updates or deletes many MongoDB documents at once, and creates and drops indexes and collections.

No file changes its format, and there is nothing to do when you update. Going back is safe too: 0.2.0 opens the tabs and the history that this version saves.

- MongoDB: Change All, beside the filter of a collection, updates or deletes every document that the filter finds. The number of documents, the first five before and after, and the command are shown before anything is written. A run can be cancelled, and it says how many documents were changed. When the server refuses one, correct it and press Continue for the rest. [How it works](docs/features.md#mongodb)
- MongoDB: Create Index… and Drop Index… in the Properties of a collection and in the sidebar. The command is shown first, a build shows its progress and can be stopped, and an index with a time limit says how many documents the server will delete at once. [How it works](docs/features.md#mongodb)
- MongoDB: New Collection…, Drop Collection… and Drop View… in the sidebar. Before a drop you see how many documents and indexes go and which views will be empty, and you type the name of the collection. Its open tab keeps the documents it had loaded. [How it works](docs/features.md#mongodb)
- MongoDB: the message that refuses `$out` and `$merge` says that a pipeline only reads. Before, it said that querydo only reads from MongoDB, though the app edits documents too.
- SQLite: Cancel or Disconnect right after Run always stops the statement. Before, the cancel was sometimes lost and the statement ran to its end.

## 0.2.0 (2026-12-26)

querydo reads and edits MongoDB, its first document database.

No file changes its format, and there is nothing to do when you update. Going back is safe too: 0.1.0 does not show MongoDB connections and their tabs, and leaves them in the files.

- `qd` reads MongoDB: saved connections, `qd schema`, and the new `qd documents` for a filter or a pipeline written as in `mongosh`, printed as a table or exported to CSV, TSV, JSON and JSON Lines. [How to use it](docs/cli.md#mongodb)
- The app reads MongoDB, one server or a replica set: databases, collections and indexes in the sidebar, and a tab for each collection with its keys as columns. A click on a row number shows the whole document as a tree or as JSON. A filter is typed as in `mongosh`, with suggestions of keys, or made from a column's menu. A click on a column head sorts, with a warning when no index can serve the sort of a large collection. A key inside an object can be shown as a column, and Copy for mongosh writes values as the shell reads them. A Pipeline part beside the documents runs an aggregation pipeline, whole or up to a stage, with suggestions of stages and keys, and can start from the filter. An id that a document holds opens the document it is of: the app asks once which collection the key points at, and remembers it. Properties shows the sizes and indexes of a collection, and the pipeline of a view. The documents of a tab, or a whole collection, are exported to CSV, TSV, JSON and JSON Lines, and History opens a filter or a pipeline again. A `mongodb://` or `mongodb+srv://` address pasted into Host fills in the fields.
- The app edits, adds, duplicates and deletes MongoDB documents, in the grid and in the tree of a whole document, where values inside objects and arrays are too and keys can be added or removed. A typed value keeps its type, which is shown beside the cell and can be changed. Review & Save… shows the commands first, and nothing is saved when another program changed a value you edited or a document you delete. A MongoDB connection can be made read-only, and a new one in Production starts that way. [How it works](docs/features.md#mongodb)
- The MCP server takes MongoDB: an AI agent sees collections, indexes, validators and the names of the keys inside documents, never a value, and can have a filter or a pipeline checked without running it. To learn the names, up to 200 documents of a collection are read on your computer. [What leaves your computer](docs/mcp.md#mongodb)
- A mistake in `connections.toml` is shown in the sidebar, with the line and the reason, instead of "No connections yet." or a connection that is missing without a word.
- `qd`: a second Ctrl+C while an export stops leaves no hidden `.qd-tmp` file behind. Before, it sometimes left one.
- Cancel closes a connection that is still being opened, also when the server never answers.
- A whole address in Host, such as `postgres://user:password@host/db`, is refused with a message. Before, "Save Without Testing" wrote it, password included, to `connections.toml`. If you saved a connection that way, edit it and enter only the host name.
- Copy in the right-click menu of the grid copies the cell you clicked. Before, it copied the cell selected elsewhere, or nothing.
- A table or a Qdrant collection read up to the memory limit of its tab reads that far again when you run it again or change its filter or sort. Before, it stopped after 200 rows.
- Export, Import CSV, History, Settings and the preview of a save fit a low window: their middle scrolls and the buttons stay in sight. Before, the buttons were below the edge of a window less than about 740 points high.
- The value panel takes at most half of the results as soon as the window gets narrower. Before, it could keep its old width until you moved the pointer.
- With a new row above it, a row has the same number in the value panel as in the grid. Before, the panel counted the new row too.
- Settings: `Tab` reaches the list of pages and the list of environments, and the arrow keys go on from the row you clicked.
- Refresh in the menu bar and its key work on a Qdrant collection in the sidebar.
- Qdrant: opening the condition of a range that leaves out an end, `> 1 and < 5`, and pressing Apply keeps it. Before, the range took in both ends.
- Qdrant: the server's refusal of a filter stays when you change between Form and JSON; the notes over a graph wrap in a narrow window; the value panel asks for a point on a map.

## 0.1.0 (2026-12-23)

The first public version.

- Desktop app and the `qd` command line tool, together in one download: macOS on Intel and Apple silicon, Ubuntu, Debian and Fedora on x86_64 and arm64.
- PostgreSQL, MySQL, MariaDB, SQL Server and SQLite, read and write; Qdrant, read only.
- SSH tunnels, jump hosts and names from `~/.ssh/config`; TLS with your own CA and client certificates.
- Statements checked by the server before they run; read-only connections; a question before dangerous statements; manual commit.
- Visual Query, and Visualize for Qdrant collections.
- CSV import, export to five formats, and table copies between connections.
- An MCP server that shows an AI agent the structure of your databases, never a row.

[Features](docs/features.md) has the full list.
