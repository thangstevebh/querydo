# Security

querydo holds the way into databases, so reports about its security come first.

## Reporting a problem

Please do not open a public issue. Use GitHub's private form instead: [report a vulnerability](https://github.com/thangstevebh/querydo/security/advisories/new). Only the maintainers see it.

Helpful in a report: the version (`qd --version`, or About in the app), the operating system, the database, and the steps that show the problem. Never send a real password, key or row of data.

We answer as soon as we can. A confirmed problem is fixed in the next release, or in one of its own when it cannot wait, and the release notes thank you by name unless you would rather they did not.

## Which versions

Fixes go into the latest release only.

## What counts

Some examples of what we want to hear about:

- a password, an API key or a row or a value of a document that ends up in a file, a log, the query history or an answer of the MCP server;
- a statement that writes on a connection marked read-only;
- a dangerous statement that runs without the question;
- TLS or an SSH host key accepted when it should be refused;
- a file, a server or a database object that makes querydo run something.

Two limits are known and written down:

- The read-only flag guards against mistakes; it does not replace an account without the right to write. A function in the database can write even when it is called from a `SELECT`. See [Read-only accounts](docs/read-only-accounts.md).
- An AI agent that may run commands on your computer can run `qd` by itself and read rows. See [AI agents](docs/mcp.md#keeping-an-agent-away-from-the-rows).
