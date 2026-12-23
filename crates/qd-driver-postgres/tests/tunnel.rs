//! The shared driver suite through the SSH server of `docker/compose.yml`, cancel included: the
//! cancel request is a new connection, through the tunnel too.

mod common;

use common::PostgresTarget;

qd_driver::conformance_tests!(PostgresTarget::through_ssh().await);
