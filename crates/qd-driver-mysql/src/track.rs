//! Reads the session state changes the server reports in OK packets once the client asks for
//! `CLIENT_SESSION_TRACK` (`Conn::take_session_changes`): entries of a type byte and
//! length-encoded data.

/// `SESSION_TRACK_SYSTEM_VARIABLES`: a length-encoded name and value.
const SYSTEM_VARIABLES: u8 = 0;
/// `SESSION_TRACK_TRANSACTION_CHARACTERISTICS`: one length-encoded statement, such as
/// `SET TRANSACTION READ WRITE;`, or empty once the transaction ends.
const TRANSACTION_CHARACTERISTICS: u8 = 4;

/// The `(name, value)` pairs of the system variables entries of one OK packet.
pub(crate) fn system_variables(info: &[u8]) -> Vec<(String, String)> {
    let mut pairs = Vec::new();
    for data in entries(info, SYSTEM_VARIABLES) {
        let mut inner = 0;
        while inner < data.len() {
            let (Some(name), Some(value)) = (
                lenenc_bytes(data, &mut inner),
                lenenc_bytes(data, &mut inner),
            ) else {
                break;
            };
            pairs.push((
                String::from_utf8_lossy(name).into_owned(),
                String::from_utf8_lossy(value).into_owned(),
            ));
        }
    }
    pairs
}

/// The transaction characteristics statements of one OK packet.
pub(crate) fn transaction_characteristics(info: &[u8]) -> Vec<String> {
    entries(info, TRANSACTION_CHARACTERISTICS)
        .filter_map(|data| {
            let mut at = 0;
            lenenc_bytes(data, &mut at).map(|text| String::from_utf8_lossy(text).into_owned())
        })
        .collect()
}

/// The variable that lists what the server reports; a statement that changes it is not reported
/// itself.
pub(crate) const TRACKED: &str = "session_track_system_variables";

/// Whether `sql` may change what the server reports, so the list must be read again after it.
/// Any text naming the variables counts; reading the list after a false match costs one query.
pub(crate) fn may_change_tracking(sql: &str) -> bool {
    sql.to_ascii_lowercase().contains("session_track")
}

/// Why the session must close, given the value of `session_track_system_variables` and the
/// variables the driver watches: the first one the server no longer reports.
pub(crate) fn stopped_reporting(tracked: &str, watched: &[&str]) -> Option<String> {
    if tracked.trim() == "*" {
        return None;
    }
    let listed: Vec<&str> = tracked.split(',').map(str::trim).collect();
    let missing = watched
        .iter()
        .find(|name| !listed.iter().any(|seen| seen.eq_ignore_ascii_case(name)))?;
    Some(format!(
        "{TRACKED} no longer lists {missing}; querydo needs the server to report it, \
         so the session was closed"
    ))
}

fn entries(info: &[u8], wanted: u8) -> impl Iterator<Item = &[u8]> {
    let mut at = 0;
    std::iter::from_fn(move || {
        while at < info.len() {
            let kind = info[at];
            at += 1;
            let data = lenenc_bytes(info, &mut at)?;
            if kind == wanted {
                return Some(data);
            }
        }
        None
    })
}

fn lenenc_bytes<'a>(buf: &'a [u8], at: &mut usize) -> Option<&'a [u8]> {
    let first = *buf.get(*at)?;
    *at += 1;
    let width = match first {
        0xfc => 2,
        0xfd => 3,
        0xfe => 8,
        0xfb | 0xff => return None,
        n => {
            return take(buf, at, usize::from(n));
        }
    };
    let bytes = buf.get(*at..*at + width)?;
    *at += width;
    let len = bytes
        .iter()
        .rev()
        .fold(0_u64, |len, byte| (len << 8) | u64::from(*byte));
    take(buf, at, usize::try_from(len).ok()?)
}

fn take<'a>(buf: &'a [u8], at: &mut usize, len: usize) -> Option<&'a [u8]> {
    let bytes = buf.get(*at..at.checked_add(len)?)?;
    *at += len;
    Some(bytes)
}

/// Builds OK packet session state info as the server sends it.
#[cfg(test)]
pub(crate) mod build {
    use super::{SYSTEM_VARIABLES, TRANSACTION_CHARACTERISTICS};

    pub(crate) fn lenenc(bytes: &[u8]) -> Vec<u8> {
        let mut out = vec![u8::try_from(bytes.len()).unwrap()];
        out.extend_from_slice(bytes);
        out
    }

    pub(crate) fn variables(pairs: &[(&str, &str)]) -> Vec<u8> {
        let data: Vec<u8> = pairs
            .iter()
            .flat_map(|(name, value)| [lenenc(name.as_bytes()), lenenc(value.as_bytes())])
            .flatten()
            .collect();
        let mut entry = vec![SYSTEM_VARIABLES];
        entry.extend(lenenc(&data));
        entry
    }

    pub(crate) fn characteristics(statement: &str) -> Vec<u8> {
        let mut entry = vec![TRANSACTION_CHARACTERISTICS];
        entry.extend(lenenc(&lenenc(statement.as_bytes())));
        entry
    }
}

#[cfg(test)]
mod tests {
    use super::build::*;
    use super::*;

    #[test]
    fn reads_variables_and_characteristics_side_by_side() {
        let mut info = vec![5];
        info.extend(lenenc(&lenenc(b"T_______")));
        info.extend(characteristics("START TRANSACTION READ WRITE;"));
        info.extend(variables(&[("transaction_read_only", "OFF")]));
        assert_eq!(
            system_variables(&info),
            [("transaction_read_only".to_owned(), "OFF".to_owned())]
        );
        assert_eq!(
            transaction_characteristics(&info),
            ["START TRANSACTION READ WRITE;"]
        );
        assert_eq!(
            transaction_characteristics(&characteristics("")),
            [String::new()]
        );
    }

    #[test]
    fn a_list_missing_a_watched_variable_closes() {
        let watched = ["character_set_client", "transaction_read_only"];
        for tracked in [
            "",
            "autocommit",
            "character_set_client",
            "character_set_client_x,transaction_read_only",
        ] {
            assert!(
                stopped_reporting(tracked, &watched).is_some(),
                "{tracked:?}"
            );
        }
        assert_eq!(
            stopped_reporting("autocommit", &watched).as_deref(),
            Some(
                "session_track_system_variables no longer lists character_set_client; \
                 querydo needs the server to report it, so the session was closed"
            )
        );
        for tracked in [
            "*",
            " * ",
            "character_set_client,transaction_read_only",
            "autocommit, CHARACTER_SET_CLIENT ,Transaction_Read_Only,time_zone",
        ] {
            assert_eq!(stopped_reporting(tracked, &watched), None, "{tracked:?}");
        }
        assert!(may_change_tracking(
            "SET @@SESSION.Session_Track_System_Variables = ''"
        ));
        assert!(may_change_tracking("select 'session_track'"));
        assert!(!may_change_tracking("set names utf8mb4"));
    }

    #[test]
    fn truncated_input_reads_what_it_can() {
        assert!(system_variables(&[0, 0xfc]).is_empty());
        assert!(transaction_characteristics(&[4, 3, 1]).is_empty());
        let mut info = variables(&[("autocommit", "ON")]);
        info.extend([4, 0xfe]);
        assert_eq!(system_variables(&info).len(), 1);
    }
}
