# Vendored libraries

This folder holds copies of libraries that querydo has to patch. The workspace uses the copy through `[patch.crates-io]` in the root `Cargo.toml` and lists it under `exclude`, so `cargo fmt --all`, `clippy --workspace` and `test --workspace` do not run on library code.

## `tokio-postgres`

- **Upstream:** 0.7.18 from crates.io. The `.crate` package has sha256 `a528f7d280f6d5b9cd149635c8705b0dd049754bc67d81d31fa25169a93809d3`, matching `Cargo.lock` before the patch. Upstream git `f1cb6ec0d5766b136cbd68f3010d64142a5daa66` (`.cargo_vcs_info.json`).
- **License:** MIT OR Apache-2.0; `LICENSE-MIT` and `LICENSE-APACHE` stay in the folder.
- **Why patched:** values in text format; portals not wrapped in a transaction; report `ParameterStatus`, so the driver can close the session when `client_encoding` leaves UTF8; report the transaction status of `ReadyForQuery`; a `COPY` that fails at its start keeps the connection, for CSV import.
- **The patch:** `tokio-postgres.patch` holds the whole change over the upstream package.

The patch adds code, and changes one behavior, in `copy_in`:

| File | Adds |
|---|---|
| `src/copy_in.rs` | `copy_in` sends `Bind`, `Execute` and `Flush`, not `Sync`; the only `Sync` is the one after `CopyDone` or `CopyFail`. Upstream sends a `Sync` after `Execute` too. A `COPY` that fails before the server reads that `Sync` (refused at its start, such as in a read-only transaction or without the right to insert, or cancelled before the server reads any data) then gets a `ReadyForQuery` for each `Sync`; the second reaches no request, and the connection closes with "unexpected message from server". Without it, two of the three tests in `qd-driver-postgres`'s `tests/copy.rs` fail (the `COPY` refused at its start, the cancelled `COPY`) |
| `src/text_portal.rs` (new) | `TextPortal`: Bind with text-format values; `start` and `fetch` send `Execute` + `Flush`; `Sync` when done, on error and on `close()`; `Drop` sends `Close` + `Sync`; refuses `COPY` while keeping the connection usable |
| `src/client.rs` | `Client::open_text_portal`; `InnerClient::send_more` (sends more messages for the request in flight). `Client::transaction_status()`, the status byte (`I`, `T`, `E`) of the last `ReadyForQuery`; `Client::sync()` sends a `Sync` and waits for its `ReadyForQuery`, for after `prepare` returns at an error before the server's `ReadyForQuery` |
| `src/connection.rs` | `Request::sender` becomes an `Option`: `None` marks extra messages whose responses still go to the request in flight. `poll_read` returns `ParameterStatus` as soon as it reads one (still recording the value for `Connection::parameter`). Stores the status of each `ReadyForQuery` before the messages reach the request |
| `src/codec.rs` | `BackendMessages::ready_for_query_status()`, the status byte when the buffer ends with `ReadyForQuery` |
| `src/connect_raw.rs` | The status shared by `Client` and `Connection` starts at `I`; their crate-private constructors take it |
| `src/row.rs` | `Row::raw(idx)`: the bytes of one cell, `None` for `NULL` |
| `src/lib.rs` | `mod text_portal`, `pub use TextPortal`; `ParameterStatus` (`name()`, `value()`) and `AsyncMessage::ParameterStatus`. `AsyncMessage` is `#[non_exhaustive]`, so the new variant breaks no caller |

Drop the copy once upstream can request text-format values, has portals that need no `BEGIN`, reports `ParameterStatus` and the transaction status, and keeps the connection after a `COPY` that fails at its start.

## `mysql_async`

- **Upstream:** 0.37.1 from crates.io. The `.crate` package has sha256 `40d11da0e2d9fad4640c9f9198ee431c6d68444568f83ef1f10f3367270071e4`, matching `Cargo.lock` before the patch. Upstream git `ce4b27698c50fb945d8c9ff8c40a2a646be50b12` (`.cargo_vcs_info.json`).
- **License:** MIT OR Apache-2.0; `LICENSE-MIT` and `LICENSE-APACHE` stay in the folder.
- **Why patched:** report session state changes, so the driver can close the session when the charset leaves `utf8mb4`; no `LOAD DATA LOCAL`; one statement per query; an option to refuse fetching the server's RSA key; read the transaction status of the last OK or EOF packet; the CA check that skips the host name works with rustls 0.23.
- **The patch:** `mysql_async.patch` holds the whole change over the upstream package.

Unlike the tokio-postgres patch, this one changes behavior: the client asks for different capabilities.

| File | Change |
|---|---|
| `src/opts/mod.rs` | The client capabilities add `CLIENT_SESSION_TRACK` and drop `CLIENT_LOCAL_FILES` and `CLIENT_MULTI_STATEMENTS`. New option `get_server_public_key` (`OptsBuilder::get_server_public_key`, `Opts::get_server_public_key`), `true` by default as upstream behaves |
| `src/conn/mod.rs` | `handle_ok` keeps the session state info of every OK packet; `Conn::take_session_changes()` returns and clears it. `caching_sha2_password` full authentication over a connection that is neither TLS nor a socket fails with `ServerPublicKeyRefused` when `get_server_public_key` is off. `Conn::status()` becomes `pub`, so the driver reads `SERVER_STATUS_IN_TRANS` |
| `src/error/mod.rs` | `DriverError::ServerPublicKeyRefused` |
| `src/io/tls/rustls_io.rs` | With `skip_domain_validation`, the verifier lets a name error through by its rustls kind (`CertificateError::NotValidForName`, `NotValidForNameContext`). Upstream looked for `NotValidForName` in the error's text, which rustls 0.23 writes as "certificate not valid for name …", so the CA check failed on a certificate without the host name (as MySQL makes its own). `qd-driver-mysql`'s `tests/tls.rs` fails without it |

Drop the copy once upstream lets the client choose these capabilities, exposes session state changes and the status flags, can refuse to fetch the server's key, and tells a name error by its kind.

## `tiberius`

- **Upstream:** 0.13.0 from crates.io. The `.crate` package has sha256 `e07324791de2bdaed058af4aa433a0b5ec5c0beac407a9797419c19805df2415`, matching the checksum on crates.io. Upstream git `7fd75bb7070fe6ea41374698abf78928bb983bda` (`.cargo_vcs_info.json`).
- **License:** MIT OR Apache-2.0; `LICENSE-MIT.txt` and `LICENSE-APACHE.txt` stay in the folder.
- **Why patched:** read the transaction status the server reports, with no extra round trip; one crypto backend, `ring`; Cancel stops a statement in a second and leaves the session usable; a batch read token by token; the app's own rustls settings (`qd_driver::tls`); money values without rounding.
- **The patch:** `tiberius.patch` holds the whole change over the upstream package.

The patch changes behavior in three places: the crypto backend, `money` decoding, and the plain-text fallback of the pre-login.

| File | Change |
|---|---|
| `Cargo.toml` | `tokio-rustls` with `ring` instead of its default `aws-lc-rs`. `num-traits` becomes optional, pulled in by the `bigdecimal` feature only |
| `src/client/tls_stream/rustls_tls_stream.rs` | The fallback `CryptoProvider` is `ring`. With `Config::tls_client_config` the handshake uses the app's rustls `ClientConfig` as it is, and a failure is `Error::Tls` in rustls's words. `TlsSession`: the protocol and cipher suite the handshake agreed on |
| `src/client/config.rs` | `Config::tls_client_config` |
| `src/client.rs` | `Client::batch`: sends a batch and reads it as a `BatchStream`. `Client::tls_session`. `Client::in_transaction`: whether the last `BeginTransaction` environment change is still open; it covers transactions opened by `IMPLICIT_TRANSACTIONS ON` too |
| `src/batch.rs` (new) | `BatchStream`, `BatchItem`, `BatchDone`: each result set with its full column metadata, its rows, the end of each statement with its row count, and server errors where they come while the batch goes on |
| `src/tds/stream/token.rs` | An Attention after a stream dropped part-way through a token reads that token again from its start, and an Attention the server acknowledges in a message of its own (it had ended its answer first) is read too. Tests against a fake server |
| `src/client/connection.rs` | Keeps the bytes of the token being read until it ends, so `cancel_request` can put them back; `tls_session`; `expect_message` |
| `src/tds/codec/pre_login.rs` | A client with encryption `Off` and a server without TLS (`NotSupported`) go on in plain text, as MS-TDS §2.2.6.5 says; upstream tried a handshake the server could not answer. Unit test |
| `src/tds/codec/column_data.rs`, `column_data/money.rs`, `column_data/var_len.rs` | `money` and `smallmoney` decode as `Numeric` with scale 4, exact, instead of `F64` |
| `src/tds/codec/token/token_done.rs` | `TokenDone::status`, `TokenDone::command` (crate-private) |
| `src/lib.rs`, `src/client/tls_stream.rs`, `src/tds/codec/token/token_col_metadata.rs` | Export `BatchStream`, `BatchItem`, `BatchDone`, `TlsSession`, `TokenColMetaData` |

Drop the copy once upstream exposes the transaction descriptor, can read a batch with its errors in place, takes a rustls `ClientConfig`, recovers an Attention after a dropped stream, and builds with `ring`.

## Upgrading

The same steps for each library; `<lib>` is `tokio-postgres`, `mysql_async` or `tiberius`.

1. Check the changelog and RustSec (`https://rustsec.org/packages/<lib>.html`) before each release. Upgrade at once when there is a security fix.
2. Get the `.crate` package of the new version: download it from `https://static.crates.io/crates/<lib>/<lib>-<version>.crate`, or take it from `~/.cargo/registry/cache/` after an outside project has used that version. Compare its sha256 with the checksum on crates.io.
3. Replace the `<lib>/` folder with the new version, in its own commit (`git add -f`: the package's `.gitignore` lists `Cargo.lock`).
4. Apply the patch: `cd vendor/<lib> && git apply ../<lib>.patch`. If it fails, fix it by hand, then regenerate the `.patch` file with `git diff --relative=vendor/<lib>`.
5. Run the driver's tests (`qd-driver-postgres`, `qd-driver-mysql`, `qd-driver-sqlserver`) and the shared driver test suite against real databases. For `tiberius`, also its own unit tests: `cd vendor/tiberius && cargo +1.100.0 test --lib --no-default-features --features rustls,tds73` (the folder's `rust-toolchain` asks for `stable`, which cannot read the workspace manifest), then `git checkout vendor/tiberius/Cargo.lock`, which the run rewrites. Update the version and sha256 above.
