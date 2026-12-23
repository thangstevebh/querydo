//! The shared driver suite through the SSH server of `docker/compose.yml`, cancel included: the
//! Attention goes on the session's own connection, through the tunnel.

mod common;

use common::{Server, SqlServerTarget};

qd_driver::conformance_tests!(SqlServerTarget::through_ssh(Server::SqlServer2022).await);
