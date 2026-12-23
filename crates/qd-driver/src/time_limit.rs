//! The time limits of tests, where the CPU is emulated. Tests of crates that do not depend on
//! `qd-driver` take this file by its path.

use std::time::Duration;

/// `limit`, or five times it in an x86_64 container on an arm64 Mac, for which `scripts/linux.sh`
/// sets `QD_TEST_EMULATED`: programs run several times slower there, and unevenly.
pub fn on_this_cpu(limit: Duration) -> Duration {
    let emulated = std::env::var_os("QD_TEST_EMULATED").is_some_and(|value| value == "1");
    if emulated { limit * 5 } else { limit }
}
