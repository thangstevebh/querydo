# The `qd` command

`qd` runs SQL from a terminal or a script. It shares its saved connections and its safety rules with the app. The Linux packages install it; on macOS it is inside `querydo.app`, and [one link](../README.md#install) puts it in the terminal. Every command has its own help: `qd import --help`.

- [Run SQL](#run-sql)
- [Saved connections](#saved-connections)
- [Passwords](#passwords)
- [SSH and TLS](#ssh-and-tls)
- [Safety](#safety)
- [Output](#output)
- [Look at the structure](#look-at-the-structure)
- [Check without running](#check-without-running)
- [Import, export, copy](#import-export-copy)
- [Format](#format)
- [Qdrant](#qdrant)
- [MongoDB](#mongodb)
- [Exit codes](#exit-codes)

## Run SQL

```sh
qd --conn shop -e "select 1"                    # a saved connection
qd --url postgres://ann@localhost/shop -f report.sql
cat report.sql | qd --conn shop                 # standard input
```

`--url` or `--conn` says where. The SQL comes from `-e`, from a file with `-f`, or from standard input. Several statements run in order and `qd` stops at the first that fails; `--continue-on-error` goes on.

The URL for each database:

| Database | URL |
|---|---|
| PostgreSQL | `postgres://ann@localhost:5432/shop` |
| MySQL, MariaDB | `mysql://ann@localhost:3306/shop` |
| SQL Server | `sqlserver://ann@localhost:1433/shop` |
| SQLite | `sqlite:///Users/ann/shop.db` |
| Qdrant | `qdrant://localhost:6333` |
| MongoDB | `mongodb://ann@localhost:27017/shop`, `mongodb+srv://ann@cluster.example.com/shop` |

Rows go to standard output. The line after them, such as `(3 rows, 12 ms)`, goes to standard error, so pipes and files stay clean; `-q` leaves it out.

An error is printed in the words of the server, with its code and the place:

```text
script.sql:4: error: relation "nope" does not exist (42P01)
LINE 4:   from nope;
               ^
```

## Saved connections

```sh
qd conn add shop --url postgres://app@db.example.com/shop --env Production
qd conn add shop-dev --url postgres://app@localhost/shop --folder Acme/Shop
qd conn list
qd conn edit shop --password                    # ask for a new password, try it, save it
qd conn edit shop --no-read-only
qd conn duplicate shop shop-copy
qd conn rename shop-copy shop-old
qd conn remove shop-old
```

`add` and `edit` try the connection before they save it; `--no-test` skips that. The environments are Production, Staging and Development, or those you made in the app. A new connection in Production is read-only unless you add `--no-read-only`.

The connections are in `connections.toml`, in `~/Library/Application Support/querydo` on macOS and `~/.config/querydo` on Linux. `QD_CONFIG_DIR` names another folder. The file holds no password.

## Passwords

`qd` takes the password from the first of these that has one:

1. the keychain, for a saved connection;
2. the variable `QD_PASSWORD`;
3. your answer on the terminal, when the server asks for one.

On macOS, the Keychain asks before `qd` reads a password that the app saved, and again after an update; choose Always Allow.

A password in `--url` works too, with a warning: it ends up in the history of your shell and in the list of running programs. SQL given with `-e` does as well, so put anything private in a file.

## SSH and TLS

```sh
qd conn add orders --url postgres://app@10.0.3.12/orders --ssh deploy@bastion.example.com --ssh-agent
qd --url mysql://app@db.internal/shop --ssh deploy@bastion.example.com --ssh-key ~/.ssh/id_ed25519 -e "select 1"
qd --url postgres://app@db/orders --ssh-config acme-db -e "select 1"     # a name in ~/.ssh/config
```

- The host in the URL is the database as the SSH server sees it.
- `--ssh-jump USER@HOST` goes through another server first. For a longer chain, use `--ssh-config`.
- Without `--ssh-key` or `--ssh-agent`, the login is by password: from the keychain, `QD_SSH_PASSWORD`, or the terminal. A key with a passphrase takes it from the same places.
- The key of an unknown host is shown and you decide. `qd` keeps it in a file of its own; it reads `~/.ssh/known_hosts` and never writes it.

TLS is set in the URL, with the names each database uses:

| Database | Options |
|---|---|
| PostgreSQL | `sslmode`, `sslrootcert`, `sslcert`, `sslkey` |
| MySQL, MariaDB | `ssl_mode`, `ssl_ca`, `ssl_cert`, `ssl_key` |
| SQL Server | `encrypt`, `trustServerCertificate`, `trustServerCertificateCA` |
| Qdrant | `sslmode`, `sslrootcert` |
| MongoDB | `tls`, `tlsCAFile`, `tlsCertificateKeyFile`, `tlsAllowInvalidCertificates`, `tlsAllowInvalidHostnames` |

A URL that names no mode connects without TLS to this computer, and checks the certificate and the host name everywhere else.

## Safety

`qd` reads the whole script before the first statement runs. If it holds an `UPDATE` or `DELETE` without `WHERE`, a `DROP`, a `TRUNCATE` or an `ALTER … DROP`, `qd` asks:

```text
The script has 2 dangerous statements and runs on shop. Nothing has run yet.
  line 4  DELETE without WHERE  delete from cart_items
  line 9  DROP TABLE            drop table carts_old
Run anyway? [y/N]
```

Without a terminal, as in a scheduled job, nothing runs and the exit code is 1. `--yes` runs them without asking.

- `--read-only` runs only statements that read. A connection saved as read-only is so with or without it, and `--yes` does not change that.
- `--single-transaction` runs the script in one transaction: `COMMIT` after the last statement, `ROLLBACK` when one fails. A script that a transaction cannot hold, such as one with a `COMMIT` of its own, is refused before it runs.

## Output

A table on a terminal, TSV in a pipe. `--format` chooses among `table`, `tsv`, `csv`, `json`, `jsonl` and `insert`; with `-o` the name of the file does.

```sh
qd --conn shop -f report.sql -o report.csv
qd --conn shop -e "select * from orders" -o orders.csv.gz            # compressed
qd --conn shop -e "select * from orders" -o orders.csv --split-rows 100000
qd --conn shop -e "select * from orders" --format insert --table orders -o orders.sql
```

The file appears when every statement has run, so a failed run leaves none, and an older file of that name stays as it was. `--null`, `--delimiter`, `--no-header` and `--bom` adjust CSV and TSV; Excel needs `--bom` for text that is not plain ASCII.

## Look at the structure

```sh
qd schema --conn shop                           # the schemas
qd schema --conn shop public --sizes            # the tables and views of one, with their sizes
qd schema --conn shop public.orders             # columns, indexes, keys, triggers
qd schema --conn shop public.orders --ddl
```

## Check without running

`qd check` asks the server whether each statement has an error. It runs none of them, so it can check a migration against production.

```sh
qd check --conn shop -f migrate.sql
```

It prints every error and ends with a line such as `12 statements: 1 error, 1 not checked (35 ms)`. Some statements cannot be checked without running them; those are named with the reason. Errors about names stop at the first statement that makes or changes a table, because the server has not seen the change.

## Import, export, copy

```sh
qd import --conn shop --table public.orders orders.csv
qd export --conn shop --schema public --dir backup --gzip
qd export --conn shop --table orders order_items --dir backup --format jsonl
qd copy --from shop-staging --to shop-dev --tables public.customers public.orders
qd copy --from shop-staging --to shop-dev --schema public --into-schema copy
```

- **`import`** reads a UTF-8 CSV file into a table, in one transaction. The delimiter and the header line are guessed, and columns are matched by name. The first row the server refuses stops it, with its line number, and the table stays as it was.
- **`export`** writes one file per table, over four connections (`--jobs`). Each table is read at its own moment. If one fails, the others go on.
- **`copy`** creates the tables that are missing in the target and fills those that are empty; a table with rows is left alone. Both connections have to be of the same kind. A target in Production, or a read-only one, is refused.

## Format

```sh
qd format -f report.sql --dialect postgres
```

Prints the SQL with its white space and the case of its keywords put in order. It does not connect: `--conn` or `--url` only tells it the dialect.

## Qdrant

```sh
qd schema --conn vectors                        # the collections
qd points products --conn vectors --limit 100
qd points products --conn vectors --filter '{"must":[{"key":"country","match":{"value":"JP"}}]}'
qd points products --conn vectors --sort price --desc --limit 10
qd points products --conn vectors --like 42     # the 20 points most similar to point 42
```

`--vectors` adds the vectors, in every format but the table. Qdrant is only read. Its API key goes where a password does.

## MongoDB

```sh
qd conn add shop --url 'mongodb://ann@db.example.com/shop'
qd schema --conn shop                           # the databases
qd schema --conn shop shop                      # the collections and views of one
qd schema --conn shop shop.orders               # its indexes, and about how many documents it has
qd documents shop.orders --conn shop --filter '{status: "paid", total: {$gt: 100}}' --sort placed_at --desc --limit 100
qd documents shop.orders --conn shop --pipeline '[{$group: {_id: "$status", n: {$sum: 1}}}]'
qd documents shop.orders --conn shop -o orders.jsonl.gz
```

- Filters and pipelines are written as in `mongosh`: `ObjectId("…")`, `ISODate("…")`, `NumberDecimal("…")`, keys without quotes. Put them between single quotes, because between double quotes the shell replaces `$gt`. A mistake is shown at its place, and nothing is sent.
- `-f FILE` reads the pipeline from a file, and `--to-stage 2` runs its first two stages only.
- JSON and JSON Lines hold whole documents, written as `mongoexport` writes them, so `mongoimport` can load them again. In a table, CSV and TSV each key is a column; `--columns _id,total,address.city` chooses them.
- `qd` only reads MongoDB: `$out` and `$merge` are refused. The app can edit documents over a connection saved here; `--read-only` with `qd conn add` or `qd conn edit` stops that too.
- Tested with MongoDB 7.0 and newer. Servers from 4.4 on are read too, with a warning. The login is by password or by client certificate; not yet with AWS, OIDC, LDAP or Kerberos.

## Exit codes

| Code | Meaning |
|---|---|
| 0 | Every statement ran and the output is complete |
| 1 | A statement or a table failed or was refused, or a question was answered with no |
| 2 | Wrong usage: a flag, the URL, a file |
| 3 | No connection, or the connection was lost |
| 130, 143 | Stopped by Ctrl+C, or by a signal |
| 141 | The reader of the pipe closed it |

Ctrl+C cancels the statement on the server. For `qd check`, code 2 also means that nothing was wrong but some statements could not be checked.
