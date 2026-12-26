# Architecture

One page on how querydo is put together, for someone about to read or change the code.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="images/architecture-dark.svg">
  <img src="images/architecture-light.svg" alt="The app, the command line tool and the MCP server use one engine; the engine reaches each database through its driver, directly or through an SSH tunnel">
</picture>

## The parts

The logic is in the crates; the app and the command line tool are thin shells over them. Each crate says what it does at the top of its `lib.rs`.

| Part | Its work | Uses |
|---|---|---|
| `qd-core` | Values, columns, connection settings, errors, and the table of what each database can do | nothing |
| `qd-sql` | Tokens, splitting a script, dangerous statements, names and literals, formatting, the statement of Visual Query | `qd-core` |
| `qd-driver` | The traits of a driver, and the tests every driver has to pass | `qd-core`, `qd-sql` |
| `qd-driver-*` | One database each | `qd-driver` |
| `qd-tunnel` | SSH tunnels, jump hosts, host keys | `qd-core` |
| `qd-layout` | Places points on a plane | nothing |
| `qd-engine` | Sessions, results, cancel, safety, edits, the schema cache, copies | the drivers, `qd-tunnel`, `qd-layout` |
| `qd-import`, `qd-export` | Files in and out | `qd-engine` |
| `qd-store` | Saved connections, the keychain, history, the workspace | `qd-core`, `qd-sql` |
| `qd-mcp` | The tools for AI agents | `qd-engine`, `qd-store` |
| `apps/cli`, `apps/desktop` | `qd` and `querydo` | the crates above |

## The rules

1. **The crates know nothing of a user interface.** Whatever the app does with a database, the command line tool or a test can do as well.
2. **Dependencies go one way,** down the table above.
3. **Only the lower crates name a database.** The engine, the MCP server and the two shells ask `Capabilities` what a database can do, or `qd-sql` how to write a statement for it. A test, `crates/qd-core/tests/architecture.rs`, fails when one of them compares names.
4. **Secrets stay in the keychain.** They are not in a settings file, a log or the history.

## Sessions

Each editor tab has a connection of its own, so its transaction and its session settings belong to it. The schema tree and the suggestions share another one, and do not wait behind a long query.

A session is a task that takes commands from a queue: run, read more, commit, roll back. Cancel does not go through that queue, because the task is busy at the moment you need it:

| Database | How a statement is canceled |
|---|---|
| PostgreSQL | A cancel request on a new connection, as its protocol has it |
| MySQL, MariaDB | `KILL QUERY` on a second connection, opened with the first |
| SQL Server | An attention signal on the same connection |
| SQLite | An interrupt of the running statement |
| Qdrant | The connection is closed |

## Results

Rows stay in Rust; the window asks only for those it draws. The engine reads the first 200 rows, then 1,000 at a time as you scroll. A session stops reading at 256 MB, and the whole app at 1 GB, and says so.

A number keeps the digits the server sent. Decimals are never turned into floating point, and a type querydo does not know is shown as the text of the server, with the name of the type.

## Safety

Before a statement is sent, `qd-sql` reads it by its tokens and the engine decides:

- on a read-only connection, only a statement known to read goes on; one that is not recognized is refused;
- a dangerous statement goes back to the shell with a question, and nothing is sent until it is answered.

The session is also opened read-only where the database has such a mode. The parser is not the last line of defense: for production, use [an account that cannot write](read-only-accounts.md).

A check of a statement (the red line in the editor, `qd check`, the MCP server) asks the database to prepare or describe it. It never runs it. MongoDB may try documents before it answers such a question, so its check names a collection that does not exist.

## Drivers

A driver implements four traits: `Driver` connects, `Session` runs, `Execution` hands over rows in batches, `Canceller` cancels. A fifth, `Introspector`, reads the schema. The engine has no branch for a single database. Qdrant has no SQL and implements two traits of its own, `PointDriver` and `PointSession`.

Three database libraries are patched, in `vendor/`; [its README](../vendor/README.md) says why, and when each copy can go.

## Tests

- Tests of the drivers and the engine run against real databases, those of `docker/compose.yml`. Every SQL driver passes one shared suite in `qd-driver`.
- The window has tests that click and type in it without a screen.
- [CONTRIBUTING](../CONTRIBUTING.md) has the commands.
