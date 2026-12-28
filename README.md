<div align="center">

<img src="docs/images/icon.svg" width="112" height="112" alt="The querydo icon">

# querydo

**A fast, native database client that is careful with production.**

[![License: Apache-2.0](docs/images/badge-license.svg)](LICENSE)
[![Status: beta](docs/images/badge-beta.svg)](CHANGELOG.md)
[![Platforms: macOS and Linux](docs/images/badge-platforms.svg)](#install)

[Features](docs/features.md) · [Command line](docs/cli.md) · [AI agents](docs/mcp.md) · [Read-only accounts](docs/read-only-accounts.md) · [Architecture](docs/architecture.md)

</div>

querydo is a desktop app and a command line tool for PostgreSQL, MySQL, MariaDB, SQL Server, SQLite, MongoDB and Qdrant. It is written in Rust and drawn on the GPU. It covers a few databases well instead of every database there is. It has no account and no cloud service: it talks to your databases, and your passwords stay in the keychain of your computer.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/main-window-dark.png">
  <img src="docs/images/main-window-light.png" alt="The main window: saved connections and the schema tree on the left, a query with a misspelled column underlined in red before it runs, and its results below">
</picture>

## Supported databases

| Database | Status | Access | Versions tested |
|---|---|---|---|
| PostgreSQL | Supported | Read and write | 13, 14, 15, 16, 17, 18 |
| MySQL | Supported | Read and write | 8.0, 8.4 |
| MariaDB | Supported | Read and write | 10.11, 11.8 |
| SQL Server | Supported | Read and write | 2019, 2022, 2025 |
| SQLite | Supported | Read and write | 3.54, built in |
| MongoDB | Supported | Read and write in the app, read only in `qd` | 7.0, 8.0, 8.3, 9.0 |
| Qdrant | Supported | Read only | 1.10, 1.20 |

Being considered: ClickHouse, DuckDB and Redis. [Open an issue](https://github.com/thangstevebh/querydo/issues) to tell us which one you need.

The supported databases connect directly, over TLS or through an SSH tunnel, jump hosts and names from `~/.ssh/config` included. SQLite opens a file.

## Highlights

- **Checked before it runs.** A second after you stop typing, the server is asked whether the statement has an error, without running it. A misspelled column is underlined before you press Run.
- **Safe with production.** A connection can be read-only, and then only statements that read are sent. `UPDATE` or `DELETE` without `WHERE`, `DROP` and `TRUNCATE` ask first. Manual commit shows the open transaction, with Commit and Rollback beside it.
- **Large results stay smooth.** The grid scrolls through a million rows, and sorts, filters and searches the loaded rows in place. Cancel stops the query on the server, not only in the window.
- **A tab for each table.** Data with `WHERE` and `ORDER BY` boxes, cells you can edit and review as SQL before saving, and foreign keys you can follow. Properties holds columns, keys, indexes, triggers and DDL.
- **Visual Query.** Join tables along their foreign keys, group, filter and nest subqueries on a canvas, then take the SQL to the editor.
- **Data in and out.** Export to CSV, TSV, JSON, JSON Lines or `INSERT`; import a CSV file in one transaction; copy tables between two connections, never into production.
- **MongoDB.** Browse a collection as a grid, filter it as in `mongosh`, run a pipeline whole or up to a stage, follow an id to the document it points at, and edit documents, one or every one a filter finds, after reading the commands. Create and drop indexes and collections. [`qd`](docs/cli.md#mongodb) reads and exports collections.
- **Qdrant, too.** Browse collections with the payload as columns, find similar points, and see up to 5,000 of them on a map, laid out on your computer.

The full list is in [Features](docs/features.md).

![A table tab: the orders table with its WHERE and ORDER BY boxes, and foreign key cells underlined](docs/images/table-tab.png)

![Visual Query: four tables joined on a canvas, with the result columns, their grouping and the filter below](docs/images/visual-query.png)

![Visualize: 2,000 points of a Qdrant collection on a map, colored by topic, with the payload of the chosen point on the right](docs/images/visualize.png)

## Measured

Version 0.3.0, release build, on a MacBook Pro 14" (Apple M1 Max, 64 GB), December 2026.

| What | Result |
|---|---|
| From launch to typing SQL | 0.3 s |
| Memory with one PostgreSQL connection open | 87 MB |
| Scrolling a result of 1 million rows | 16.7 ms between frames (median and 95th percentile), on a 60 Hz screen |
| Cancel, until PostgreSQL stops the query | 0.16 s or less |
| Sort, filter or search 1 million loaded rows | 0.3 s or less |
| Connect to MongoDB and open a collection of 1 million documents, until the first 200 show | 0.14 s or less |
| Update all 1 million documents of a MongoDB collection | 8.9 s |
| Place 5,000 points of Qdrant on a map | 3.2 s |

## Install

On a Mac with [Homebrew](https://brew.sh), one command installs the app and `qd`:

```sh
brew install --cask thangstevebh/tap/querydo
```

Or download a file from the [latest release](https://github.com/thangstevebh/querydo/releases/latest); each has the app and `qd`.

| System | File |
|---|---|
| macOS, Intel and Apple silicon | `querydo-<version>-macos.zip` |
| Ubuntu 22.04 or later, Debian 12 or later | `querydo_<version>-1_amd64.deb`, or `_arm64.deb` |
| Fedora 44 or later | `querydo-<version>-1.x86_64.rpm`, or `.aarch64.rpm` |

**macOS:** unzip it and move `querydo.app` to Applications. For `qd` in the terminal, link it once; Homebrew does this for you:

```sh
sudo mkdir -p /usr/local/bin
sudo ln -s /Applications/querydo.app/Contents/MacOS/qd /usr/local/bin/qd
```

macOS stops querydo and `qd` until you allow them, and again after each new version. Run this before you open querydo; it removes the mark that macOS puts on downloaded files:

```sh
xattr -dr com.apple.quarantine /Applications/querydo.app
```

If macOS says that it could not verify querydo, choose **Done**, not Move to Trash. Then choose **Open Anyway** in System Settings › Privacy & Security.

**Linux:**

```sh
sudo apt install ./querydo_*.deb           # Ubuntu, Debian
sudo dnf install ./querydo-*.rpm           # Fedora
```

### Build from source

You need [rustup](https://rustup.rs) and, on macOS, Xcode, because the app compiles Metal shaders. The right Rust version is installed on the first build.

```sh
git clone https://github.com/thangstevebh/querydo.git
cd querydo
cargo run --release -p qd-desktop          # the desktop app
cargo build --release -p qd-cli            # the command line tool, target/release/qd
```

[CONTRIBUTING](CONTRIBUTING.md#packages) says how to make `querydo.app` and the Linux packages.

## Command line

`qd` shares the saved connections of the app. It prints a table on a terminal and writes files or pipes in five formats.

```sh
qd conn add shop --url postgres://app@db.example.com/shop --env Production
qd --conn shop -e "select country, count(*) from customers group by country"
qd --conn shop -f report.sql -o report.csv
qd check --conn shop -f migrate.sql        # asks the server for errors, runs nothing
```

It imports, exports, copies tables, formats SQL and reads MongoDB and Qdrant as well: see the [`qd` guide](docs/cli.md).

## AI agents

querydo includes an MCP server, so that an agent such as Claude Code, Codex or Cursor writes SQL, or a pipeline for MongoDB, against your real schema. The agent finds tables, reads their structure and has the server check its query. No tool runs a query or gives the agent a row, and the agent reaches only the connections you name.

```sh
claude mcp add querydo -- /Applications/querydo.app/Contents/MacOS/querydo mcp --conn shop
```

Read [what leaves your computer](docs/mcp.md#what-leaves-your-computer) before you turn it on.

## How it works

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/architecture-dark.svg">
  <img src="docs/images/architecture-light.svg" alt="The app, the command line tool and the MCP server use one engine; the engine reaches each database through its driver, directly or through an SSH tunnel">
</picture>

What happens to a query:

1. **Find the statement.** `qd-sql` splits the text by its tokens and takes the statement at the cursor, even when the SQL around it is unfinished.
2. **Check that it is safe.** The engine looks at the statement before anything is sent. On a read-only connection only statements that read go on; a dangerous one waits for your answer.
3. **Run it on the tab's own connection.** Each tab has one, so its transaction is its own. The schema tree and the suggestions use another, and never wait behind a long query.
4. **Show what is needed.** The first 200 rows are shown as they arrive, and more are read as you scroll. Cancel goes around the queue, straight to the server.

[Architecture](docs/architecture.md) has the rest on one page.

## What is in this repository

| Folder | What it holds |
|---|---|
| `apps/desktop` | The desktop app, `querydo`, drawn with [GPUI](https://www.gpui.rs) |
| `apps/cli` | The command line tool, `qd` |
| `crates/qd-engine` | Sessions, results, cancel, safety checks, edits, exports, table copies |
| `crates/qd-driver` and `crates/qd-driver-*` | The driver traits with a shared test suite, and one driver per database |
| `crates/qd-sql` | Tokenizer, statement splitting, dangerous statements, formatting, quoting |
| `crates/qd-store` | Saved connections, the keychain, history, the workspace |
| `crates/qd-tunnel` | SSH tunnels and host keys |
| `crates/qd-import`, `crates/qd-export` | CSV reading; CSV, TSV, JSON, JSON Lines and `INSERT` writing |
| `crates/qd-layout` | Places points on a map: UMAP and forces |
| `crates/qd-mcp` | The MCP server |
| `crates/qd-core` | The types all of them share |
| `vendor` | Patched copies of three database libraries, with [the reason for each patch](vendor/README.md) |
| `docker` | The databases and the SSH server of the integration tests |

## Documentation

- [Features](docs/features.md): everything the app does, and what it does not.
- [The `qd` command](docs/cli.md): running SQL, saved connections, files, exit codes.
- [AI agents](docs/mcp.md): setting up the MCP server, its tools, what leaves your computer.
- [Read-only accounts](docs/read-only-accounts.md): an account for production that the server itself keeps from writing.
- [Architecture](docs/architecture.md): the parts and the rules between them.
- [Changelog](CHANGELOG.md).

## Community

Found a bug, or missing something? [Open an issue](https://github.com/thangstevebh/querydo/issues). Pull requests are welcome; [CONTRIBUTING](CONTRIBUTING.md) says how they are taken in. Report a security problem [in private](SECURITY.md).

querydo is a beta until version 1.0: file formats and commands may still change, and the [changelog](CHANGELOG.md) says when they do.

## License

[Apache License 2.0](LICENSE). Copyright 2026 The querydo authors. The fonts and libraries that come with the app keep their own licenses, listed in its About window.
