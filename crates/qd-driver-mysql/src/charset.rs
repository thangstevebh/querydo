//! The session must keep `utf8mb4` for what the client sends and what the server returns. The
//! server reports changes in OK packets once the client asks for `CLIENT_SESSION_TRACK`.

use crate::track::system_variables;

/// The variables whose change would make the server read the client's UTF-8 as another
/// charset, or send results in one.
pub(crate) const VARIABLES: [&str; 3] = [
    "character_set_client",
    "character_set_connection",
    "character_set_results",
];
pub(crate) const UTF8MB4: &str = "utf8mb4";

/// Why the session must close, given the session state changes of the OK packets read since
/// the last check (`Conn::take_session_changes`). `utf8mb3` counts as a change: it turns
/// 4-byte characters into `?` without an error.
pub(crate) fn left_utf8mb4(changes: &[Vec<u8>]) -> Option<String> {
    let mut latest: Vec<(String, String)> = Vec::new();
    for change in changes {
        for (name, value) in system_variables(change) {
            if VARIABLES.contains(&name.as_str()) {
                latest.retain(|(seen, _)| *seen != name);
                latest.push((name, value));
            }
        }
    }
    let (name, value) = latest
        .into_iter()
        .find(|(_, value)| !value.eq_ignore_ascii_case(UTF8MB4))?;
    let value = if value.is_empty() { "NULL" } else { &value };
    Some(format!(
        "{name} was changed to {value}; querydo needs {UTF8MB4}, so the session was closed"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::track::build::{lenenc, variables};

    #[test]
    fn a_charset_other_than_utf8mb4_closes() {
        let set_names = variables(&[
            ("character_set_client", "latin1"),
            ("character_set_connection", "latin1"),
            ("character_set_results", "latin1"),
        ]);
        assert_eq!(
            left_utf8mb4(&[set_names]).as_deref(),
            Some(
                "character_set_client was changed to latin1; querydo needs utf8mb4, \
                 so the session was closed"
            )
        );
        let null = variables(&[("character_set_results", "")]);
        assert!(left_utf8mb4(&[null]).unwrap().contains("changed to NULL"));
        let mb3 = variables(&[("character_set_client", "utf8mb3")]);
        assert!(left_utf8mb4(&[mb3]).is_some());
    }

    #[test]
    fn utf8mb4_and_other_variables_keep_the_session() {
        let back = [
            variables(&[("character_set_client", "latin1")]),
            variables(&[("character_set_client", "UTF8MB4")]),
        ];
        assert_eq!(left_utf8mb4(&back), None);
        let one_back = [variables(&[
            ("character_set_client", "latin1"),
            ("character_set_results", "utf8mb4"),
        ])];
        assert!(left_utf8mb4(&one_back).is_some());
        let other = variables(&[("time_zone", "+07:00"), ("autocommit", "OFF")]);
        assert_eq!(left_utf8mb4(&[other]), None);
        // A schema change entry (type 1) next to the variables.
        let mut mixed = vec![1];
        mixed.extend(lenenc(&lenenc(b"qd_test")));
        mixed.extend(variables(&[("character_set_client", "latin1")]));
        assert!(left_utf8mb4(&[mixed]).is_some());
        assert_eq!(left_utf8mb4(&[vec![0, 0xfc]]), None, "truncated input");
    }
}
