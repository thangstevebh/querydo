//! Read-only sessions (`ConnectionConfig::read_only`): the server's read-only mode, and the reports
//! that something turned it off.

use crate::track::{system_variables, transaction_characteristics};

/// MySQL 8.0, 8.4 and MariaDB 11.8 name the setting `transaction_read_only`; MariaDB 10.11
/// has only `tx_read_only`. MariaDB 11.8 reports a change of either under the first name.
pub(crate) const VARIABLE: &str = "transaction_read_only";
pub(crate) const OLD_VARIABLE: &str = "tx_read_only";
/// With `CHARACTERISTICS` the server reports `SET TRANSACTION READ WRITE` and
/// `START TRANSACTION READ WRITE`, which change no session variable.
pub(crate) const TRANSACTION_INFO: &str = "session_track_transaction_info";
pub(crate) const CHARACTERISTICS: &str = "CHARACTERISTICS";

/// Why the read-only session must close, given the session state changes read since the last
/// check. Any report counts, not only the last one: a procedure that turns the mode off, writes
/// and turns it back on reports `OFF` then `ON`.
pub(crate) fn turned_off(changes: &[Vec<u8>]) -> Option<String> {
    for change in changes {
        for (name, value) in system_variables(change) {
            let is_on = value.eq_ignore_ascii_case("ON") || value == "1";
            if (name.eq_ignore_ascii_case(VARIABLE) || name.eq_ignore_ascii_case(OLD_VARIABLE))
                && !is_on
            {
                return Some(closed(&format!("{name} was turned off")));
            }
            if name.eq_ignore_ascii_case(TRANSACTION_INFO)
                && !value.eq_ignore_ascii_case(CHARACTERISTICS)
            {
                return Some(closed(&format!(
                    "{TRANSACTION_INFO} was changed to {value}, which hides READ WRITE transactions"
                )));
            }
        }
        for statement in transaction_characteristics(change) {
            if statement.to_ascii_uppercase().contains("READ WRITE") {
                return Some(closed("a transaction was set to READ WRITE"));
            }
        }
    }
    None
}

pub(crate) fn closed(reason: &str) -> String {
    format!("{reason}; querydo closed the read-only session")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::track::build::{characteristics, lenenc, variables};

    #[test]
    fn turning_read_only_off_closes() {
        for value in ["OFF", "off", "0", ""] {
            let change = variables(&[("transaction_read_only", value)]);
            assert_eq!(
                turned_off(&[change]).as_deref(),
                Some("transaction_read_only was turned off; querydo closed the read-only session"),
                "{value:?}"
            );
        }
        let old = variables(&[("tx_read_only", "OFF")]);
        assert!(
            turned_off(&[old])
                .unwrap()
                .starts_with("tx_read_only was turned off")
        );
        for statement in [
            "SET TRANSACTION READ WRITE;",
            "START TRANSACTION READ WRITE;",
            "SET TRANSACTION ISOLATION LEVEL SERIALIZABLE, READ WRITE;",
            "start transaction read write;",
        ] {
            assert_eq!(
                turned_off(&[characteristics(statement)]).as_deref(),
                Some("a transaction was set to READ WRITE; querydo closed the read-only session"),
                "{statement}"
            );
        }
        let hidden = variables(&[("session_track_transaction_info", "STATE")]);
        assert_eq!(
            turned_off(&[hidden]).as_deref(),
            Some(
                "session_track_transaction_info was changed to STATE, which hides READ WRITE \
                 transactions; querydo closed the read-only session"
            )
        );
    }

    #[test]
    fn off_then_on_still_closes() {
        let changes = [
            variables(&[("transaction_read_only", "OFF")]),
            variables(&[("transaction_read_only", "ON")]),
        ];
        assert!(turned_off(&changes).is_some());
        let one_packet = variables(&[
            ("transaction_read_only", "OFF"),
            ("transaction_read_only", "ON"),
        ]);
        assert!(turned_off(&[one_packet]).is_some());
    }

    #[test]
    fn read_only_kept_on_keeps_the_session() {
        let changes = [
            variables(&[("transaction_read_only", "ON")]),
            variables(&[("tx_read_only", "1")]),
            variables(&[("session_track_transaction_info", "characteristics")]),
            variables(&[("autocommit", "OFF"), ("time_zone", "+07:00")]),
            characteristics("START TRANSACTION READ ONLY;"),
            characteristics("START TRANSACTION;"),
            characteristics("SET TRANSACTION ISOLATION LEVEL SERIALIZABLE;"),
            characteristics(""),
        ];
        assert_eq!(turned_off(&changes), None);
        // A transaction state entry (type 5), as `BEGIN` reports next to its characteristics.
        let mut state = vec![5];
        state.extend(lenenc(&lenenc(b"T_______")));
        assert_eq!(turned_off(&[state]), None);
    }
}
