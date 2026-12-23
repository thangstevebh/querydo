//! The shared driver and metadata suites against the test PostgreSQL.

mod common;

use common::PostgresTarget;

qd_driver::conformance_tests!(PostgresTarget::from_env());
qd_driver::introspector_tests!(PostgresTarget::from_env());
