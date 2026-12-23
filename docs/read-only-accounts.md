# Read-only accounts for production

A connection in querydo can be read-only: the session is opened in the read-only mode of the server, and only statements that read are sent. That guards against mistakes. It does not replace an account without the right to write, because a function in the database can turn the read-only mode off and write within the same statement, and querydo cannot look inside it. For production, connect with an account that cannot write. Then the server refuses every write, wherever it comes from.

This page has the statements that make such an account on PostgreSQL, MySQL, MariaDB and SQL Server, and says how to protect a SQLite file. The test suite runs those for PostgreSQL 13 to 18, MySQL 8.0 and 8.4, and MariaDB 10.11 and 11.8, with the queries that look for gaps. Those for SQL Server were tried by hand on 2022. The examples use the database `app` and the account `qd_readonly`; put in your own names and password.

## Together with querydo

- Connect with the read-only account and keep the read-only flag on as well. The flag stops a write before it is sent and says why; the account stops at the server what the flag misses.
- querydo does not check the rights of the account. After you make it, try a write with it, with the flag off. The server has to refuse:
  - PostgreSQL: `permission denied for table orders (42501)`
  - MySQL, MariaDB: `UPDATE command denied to user 'qd_readonly'@'…' for table 'orders' (1142)`

## PostgreSQL

Run these as a superuser or an administrator.

### Version 14 and later

```sql
CREATE ROLE qd_readonly LOGIN PASSWORD '…';
GRANT CONNECT ON DATABASE app TO qd_readonly;
GRANT pg_read_all_data TO qd_readonly;
```

Version 14 needs one more, run in the database `app`. From version 15, `PUBLIC` no longer has the right to create in the schema `public`.

```sql
REVOKE CREATE ON SCHEMA public FROM PUBLIC;
```

Without it the account can create tables in `public`. It takes that right from every role that had it through `PUBLIC`, so grant it again to the roles that need it.

`pg_read_all_data` reads every table, view and sequence of every schema, those made later included, in **every database** the account can connect to. By default that is all of them. To keep the account to one database, use the statements for version 13 below, which work on later versions too, or `REVOKE CONNECT ON DATABASE <another database> FROM PUBLIC`.

### Version 13

Version 13 has no `pg_read_all_data`, so the rights go schema by schema. Run these in the database `app`, and repeat the `GRANT` and `ALTER DEFAULT PRIVILEGES` lines for each schema to read:

```sql
CREATE ROLE qd_readonly LOGIN PASSWORD '…';
GRANT CONNECT ON DATABASE app TO qd_readonly;
REVOKE CREATE ON SCHEMA public FROM PUBLIC;
GRANT USAGE ON SCHEMA public TO qd_readonly;
GRANT SELECT ON ALL TABLES IN SCHEMA public TO qd_readonly;
GRANT SELECT ON ALL SEQUENCES IN SCHEMA public TO qd_readonly;
ALTER DEFAULT PRIVILEGES IN SCHEMA public GRANT SELECT ON TABLES TO qd_readonly;
ALTER DEFAULT PRIVILEGES IN SCHEMA public GRANT SELECT ON SEQUENCES TO qd_readonly;
```

- `GRANT … ON ALL TABLES` covers the tables that are there now. The two `ALTER DEFAULT PRIVILEGES` lines cover those made later.
- `ALTER DEFAULT PRIVILEGES` covers only what the role that runs it creates. Run it as the role that creates your tables, such as the one of your application or your migrations.
- Without `SELECT` on a sequence, reading its `last_value` fails with `permission denied for sequence`.

### `SECURITY DEFINER` functions can still write

A function or procedure declared `SECURITY DEFINER` runs with the rights of the role that made it. New functions can be executed by `PUBLIC`, so a read-only account can call one, and it writes if its maker can. The server does not stop this.

Find these functions, in each database:

```sql
SELECT p.oid::regprocedure
FROM pg_catalog.pg_proc p
JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace
WHERE p.prosecdef
  AND n.nspname NOT IN ('pg_catalog', 'information_schema')
  AND has_function_privilege('qd_readonly', p.oid, 'EXECUTE');
```

For each one, take the right from `PUBLIC` and grant it to the roles that call the function:

```sql
REVOKE EXECUTE ON FUNCTION public.add_order() FROM PUBLIC;
```

If the function was granted to `qd_readonly` itself, or to a role it belongs to, revoke it there. When the query above returns no row, you are done.

To keep later functions from being open to `PUBLIC`, run this as the role that makes functions:

```sql
ALTER DEFAULT PRIVILEGES REVOKE EXECUTE ON FUNCTIONS FROM PUBLIC;
```

### Temporary tables

The account can still create temporary tables, because `PUBLIC` has the `TEMPORARY` right on a database. They live in the session only and change no table of yours. To stop that too:

```sql
REVOKE TEMPORARY ON DATABASE app FROM PUBLIC;
```

Grant `TEMPORARY` again to the roles that need it.

## MySQL and MariaDB

Run these as `root`, or as an account with `CREATE USER` and `GRANT OPTION`:

```sql
CREATE USER 'qd_readonly'@'%' IDENTIFIED BY '…';
GRANT SELECT, SHOW VIEW ON app.* TO 'qd_readonly'@'%';
```

- `SHOW VIEW` lets you see the DDL of a view. Without it, that fails with `SHOW VIEW command denied … (1142)`.
- `'%'` is any computer. Better to give the address, or the range of addresses, you connect from.
- On MySQL 8, new accounts use `caching_sha2_password`. On a connection without TLS, add `?get_server_public_key=on` to the URL; querydo says so when it is needed.
- This account cannot create temporary tables, lock tables or call procedures.

### Do not grant `EXECUTE`

Procedures and functions are `SQL SECURITY DEFINER` by default: they run with the rights of their maker. An account with `EXECUTE` can write through them. To check:

```sql
SHOW GRANTS FOR 'qd_readonly'@'%';
```

Only `USAGE` and the `SELECT, SHOW VIEW` line above should be there. Revoke anything else, such as `EXECUTE`, `INSERT` or `ALL PRIVILEGES`, at the level of the line that grants it:

```sql
REVOKE EXECUTE ON PROCEDURE app.add_order FROM 'qd_readonly'@'%';
```

### MariaDB: `SELECT … FOR UPDATE`

On MariaDB an account with only `SELECT` can run `SELECT … FOR UPDATE`. It writes nothing, but it locks the rows it reads until the transaction ends, and your application waits for them. MySQL 8 refuses it. On MariaDB the read-only flag of querydo stops it, which is one more reason to use both.

## SQL Server

Give the login a user in the database and put it in the role `db_datareader`:

```sql
CREATE LOGIN qd_readonly WITH PASSWORD = '…';
USE app;
CREATE USER qd_readonly FOR LOGIN qd_readonly;
ALTER ROLE db_datareader ADD MEMBER qd_readonly;
GRANT VIEW DEFINITION TO qd_readonly;
```

- `VIEW DEFINITION` lets you see the structure and the DDL of tables and views; it reads no row.
- SQL Server has no read-only session. The read-only flag of querydo checks the statement and nothing more, so this account matters more here than elsewhere.
- Do not grant `EXECUTE`: a procedure writes with the rights of its owner.

## SQLite

SQLite has no accounts. There are two ways, and it is best to use both:

- **The file's own permissions.** Take the right to write away (`chmod a-w app.db`). A write fails with `attempt to write a readonly database (8)`.
- **The read-only flag of querydo.** The file is opened read-only, so SQLite refuses every write to it, even when the file itself may be written.

Neither stops temporary tables, which are not in the file, or `VACUUM INTO '<new file>'`, which makes another one. The read-only flag stops both before they run, because they are not statements that read.

A file in WAL mode needs its `-shm` file beside it. If that file is missing and the folder cannot be written, the database does not open, not even read-only. Keep the folder writable, or run `PRAGMA journal_mode = DELETE` before you take the right to write away.
