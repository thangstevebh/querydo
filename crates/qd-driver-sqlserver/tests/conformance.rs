//! The shared driver and metadata suites against the test SQL Server.

mod common;

use common::{Server, SqlServerTarget};

qd_driver::conformance_tests!(SqlServerTarget::new(Server::SqlServer2022));
qd_driver::introspector_tests!(SqlServerTarget::new(Server::SqlServer2022));
