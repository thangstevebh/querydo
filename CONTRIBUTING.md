# Contributing

Bug reports, ideas and pull requests are welcome.

## Before you write code

- **A bug:** [open an issue](https://github.com/thangstevebh/querydo/issues) with the version, the operating system, the database and its version, and the steps. Leave out passwords and real data. Send a security problem [in private](SECURITY.md) instead.
- **A small fix:** send the pull request.
- **Anything larger**, such as a new feature, another database or a change to the look of the app: open an issue first, so that you do not work on something that cannot go in. querydo covers a few databases well and says no to some good ideas.

## How a pull request is taken in

This repository gets a new commit with every release. The daily work happens in another one, which is not public. So a pull request goes this way:

1. It is reviewed here.
2. Once accepted, it goes into the working repository with you as its author.
3. It comes out with the next release. Your pull request is closed then, and the [changelog](CHANGELOG.md) names you.

GitHub shows it as closed, not merged. Your name is on the change all the same.

What you send is under the [Apache License 2.0](LICENSE), as its section 5 says. There is nothing to sign.

## Set up

You need [rustup](https://rustup.rs), Docker with Compose and, on macOS, Xcode.

```sh
git clone https://github.com/thangstevebh/querydo.git
cd querydo
rustup toolchain install                            # the version in rust-toolchain.toml
docker compose -f docker/compose.yml up -d --wait   # the test databases, on 127.0.0.1
cargo run -p qd-desktop                             # the app
cargo run -p qd-cli -- --help                       # the command line tool
```

The databases start with a user `qd` and the password `qd_test`, on ports of their own that do not get in the way of others:

| Database | Address |
|---|---|
| PostgreSQL 18 | `postgres://qd@127.0.0.1:55432/qd_test` |
| MySQL 8.4 | `mysql://qd@127.0.0.1:53306/qd_test` |
| MariaDB 11.8 | `mysql://qd@127.0.0.1:53307/qd_test` |
| SQL Server 2022 | `sqlserver://qd@127.0.0.1:51433/qd_test` |
| Qdrant 1.20 | `qdrant://localhost:56333`, with TLS |
| MongoDB 9.0 | `mongodb://qd@localhost:57017`, with TLS |

Starting them accepts the license of the SQL Server Developer edition. `docker compose -f docker/compose.yml stop` stops them and keeps their data.

A few MongoDB tests read a sample shop of a million orders. Make it once, in about 15 seconds:

```sh
docker compose -f docker/compose.yml exec mongodb mongosh --quiet --host localhost --tls \
  --tlsCAFile /run/qd-mongodb/ca.pem -u qd -p qd_test --authenticationDatabase admin /qd/sample.js
```

## Check your change

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

- `cargo test -p qd-sql` and the like test one crate, which is much faster. The first build of the app takes long.
- Without the databases, the tests that need them fail and say how to start them.
- The same tests against older versions of the databases:

  ```sh
  docker compose -f docker/compose.yml --profile matrix up -d --wait
  cargo test --workspace --test matrix -- --ignored
  ```

  This needs a lot of memory. The three SQL Servers together want more than Docker usually has; start them one at a time.

## How the code is written

- Read [Architecture](docs/architecture.md) first; it is one page, and its four rules matter most.
- Follow the code around yours: names, structure, how much is commented. A comment says why, not what.
- A fix comes with a test that fails without it. A feature comes with tests of what can go wrong, not only of what works.
- A new thing that touches a database goes into the crates first, then `qd`, then the app.
- Nothing may write a password to a file, a log or the history.
- Do not edit the libraries in `vendor/` without a reason written in [its README](vendor/README.md).

## Packages

`querydo.app`, with `qd` inside, for both kinds of Mac:

```sh
cargo install cargo-about --locked --features cli
rustup target add x86_64-apple-darwin aarch64-apple-darwin
sh scripts/bundle-macos.sh            # target/bundle/querydo.app
```

On Linux, the app builds with cargo as above, with the libraries that `docker/linux-build/Dockerfile` installs. The Linux packages are built in a container, on a Mac:

```sh
sh scripts/linux.sh image arm64       # once; x86_64 for the other kind of computer
sh scripts/linux.sh build arm64
sh scripts/linux.sh deb arm64         # or rpm, or appimage
```
