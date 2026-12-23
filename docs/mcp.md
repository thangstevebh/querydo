# AI agents

querydo has a server for the [Model Context Protocol](https://modelcontextprotocol.io) (MCP). With it, an agent such as Claude Code, Codex or Cursor writes SQL against the schema you have, not one it guesses. It can find tables, read their structure and have the database check a statement.

**No tool runs a statement or reads a row, and no setting changes that.** You run the SQL yourself.

## Set it up

Save your connections in the app or with [`qd conn add`](cli.md#saved-connections) first. Then name the ones the agent may use, one `--conn` for each.

For Claude Code, on macOS with the app:

```sh
claude mcp add querydo -- /Applications/querydo.app/Contents/MacOS/querydo mcp --conn shop --conn crm
```

On Linux, or on macOS with [`qd` in the terminal](../README.md#install):

```sh
claude mcp add querydo -- qd mcp --conn shop --conn crm
```

This holds for the current folder; add `--scope user` before `querydo` for all of them. `qd mcp --help` prints the command with the full path of the program on your computer.

Other clients take the same program and arguments in their settings, for example:

```json
{
  "mcpServers": {
    "querydo": {
      "command": "/Applications/querydo.app/Contents/MacOS/querydo",
      "args": ["mcp", "--conn", "shop", "--conn", "crm"]
    }
  }
}
```

`querydo mcp` and `qd mcp` do the same. On macOS, choose the one that saved the passwords. The Keychain asks before another program reads them; choose Always Allow.

## What the agent can do

| Tool | What it does |
|---|---|
| `list_connections` | Lists the connections you named, with their kind and environment. It opens none. |
| `find_objects` | Finds tables, views and collections by name. |
| `describe_objects` | Reads the structure: columns, types, keys, indexes, checks and the query of a view; for Qdrant the vectors and the indexed payload keys. |
| `check_query` | Asks the database whether a statement has an error, without running it. |

A question that works well: *"Using querydo, write a query for the total of the paid orders of each customer this year, and check it."*

## What leaves your computer

The agent passes every answer to its AI provider.

| May leave | Never leaves |
|---|---|
| Names of the connections you named, their kind and environment | Rows, and points of Qdrant |
| Names of schemas, tables, views and columns; types, defaults, comments, keys, indexes, checks, the query of a view | Passwords and API keys |
| Errors of the server, which may name its host and login | Connections you did not name |
| Qdrant: names of collections, vectors and indexed payload keys; the number of points | Payload keys without an index |

A comment, a default value or the text of a view can hold something private. Look at them before you name a connection.

## Keeping an agent away from the rows

The MCP server gives no rows. But an agent that may run commands on your computer can run `qd --conn shop -e "select …"` by itself, and then the rows do reach the AI provider. In Claude Code, forbid it in `~/.claude/settings.json`:

```json
{ "permissions": { "deny": ["Bash(qd *)"] } }
```

The rule looks at the text of the command. It does not catch a full path or a script that calls `qd`. To be sure, use a database account that has no right to the tables that matter: [Read-only accounts](read-only-accounts.md).

## Passwords

They come from the keychain only. The server never asks for one, and does not read `QD_PASSWORD`. When a password is missing or wrong, the agent is told that you have to save it in querydo.

## Keeping a record

`--log FILE`, with a full path, adds one line of JSON for each call:

```json
{"at":"2026-12-22T18:09:05+07:00","session":94546,"client":"claude-code 2.1.354","tool":"check_query","connection":"shop","arguments":{"statement":"select …"},"outcome":"ok","ms":3,"chars":53}
```

The answers are not in it, and a statement that holds a password is left out. Only you can read the file. If a line cannot be written, the call fails: with `--log`, nothing happens off the record. querydo never clears this file.

## When something is wrong

- **The client says the server failed to start.** Run the same command in a terminal: the reason is printed there.
- **The agent says a connection is not saved.** The name after `--conn` must be the one in `qd conn list`. Save it, and the next call works; nothing needs a restart.
- **The agent says the Keychain is asking.** macOS shows a question; choose Always Allow and let the agent try again.
