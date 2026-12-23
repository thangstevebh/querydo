use crate::StoreError;

pub const MAX_NAME_CHARS: usize = 64;

/// The rules for a name given to `--conn`.
pub fn check_name(name: &str) -> Result<(), StoreError> {
    name_problem(name).map_or(Ok(()), |problem| Err(StoreError::InvalidName(problem)))
}

/// Shared by connection, environment and folder names: all are typed after a flag (`--conn`,
/// `--env`, `--folder`), so none may start with `-`.
pub(crate) fn name_problem(name: &str) -> Option<&'static str> {
    if name.is_empty() {
        Some("must not be empty")
    } else if name.trim() != name {
        Some("must not start or end with a space")
    } else if name.chars().count() > MAX_NAME_CHARS {
        Some("must be at most 64 characters long")
    } else if name.chars().any(char::is_control) {
        Some("must not hold control characters")
    } else if name.starts_with('-') {
        Some("must not start with `-`")
    } else {
        None
    }
}

/// Names match without regard to case, so `Local-PG` and `local-pg` are one connection.
pub fn same_name(a: &str, b: &str) -> bool {
    a == b || a.to_lowercase() == b.to_lowercase()
}

/// `name` and `suffix` as one name, cutting `name` when both are too long together.
pub(crate) fn with_suffix(name: &str, suffix: &str) -> String {
    let room = MAX_NAME_CHARS.saturating_sub(suffix.chars().count());
    let kept: String = name.chars().take(room).collect();
    format!("{}{suffix}", kept.trim_end())
}

/// `orders-db copy`, then `orders-db copy 2`; the copy of a copy counts on instead of becoming
/// `orders-db copy copy`.
pub(crate) fn copy_name(name: &str, taken: impl Fn(&str) -> bool) -> String {
    let unnumbered = match name.rsplit_once(' ') {
        Some((rest, number)) if number.bytes().all(|byte| byte.is_ascii_digit()) => rest,
        _ => name,
    };
    let original = unnumbered.strip_suffix(" copy").unwrap_or(name);
    (1..)
        .map(|number| match number {
            1 => with_suffix(original, " copy"),
            number => with_suffix(original, &format!(" copy {number}")),
        })
        .find(|name| !taken(name))
        .expect("numbers do not run out")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_people_use_are_fine() {
        for name in [
            "local-pg",
            "Orders (prod)",
            "velký sklad",
            "注文",
            "a",
            &"x".repeat(64),
        ] {
            assert!(check_name(name).is_ok(), "{name}");
        }
    }

    #[test]
    fn bad_names_say_why() {
        let problem = |name: &str| check_name(name).unwrap_err().to_string();
        assert_eq!(problem(""), "the connection name must not be empty");
        assert!(problem(" pg").contains("space"));
        assert!(problem("pg\t").contains("space"));
        assert!(problem(&"x".repeat(65)).contains("64"));
        assert!(problem("a\nb").contains("control"));
        assert!(problem("-pg").contains("`-`"));
    }

    #[test]
    fn case_does_not_tell_names_apart() {
        assert!(same_name("Local-PG", "local-pg"));
        assert!(same_name("Velký Sklad", "velký sklad"));
        assert!(!same_name("pg", "pg2"));
    }

    #[test]
    fn a_copy_takes_the_first_free_name() {
        let copy = |name: &str, taken: &[&str]| {
            copy_name(name, |candidate| {
                taken.iter().any(|taken| same_name(taken, candidate))
            })
        };
        assert_eq!(copy("orders-db", &["orders-db"]), "orders-db copy");
        let two = ["orders-db", "Orders-DB copy"];
        assert_eq!(copy("orders-db", &two), "orders-db copy 2");
        assert_eq!(
            copy("orders-db copy", &["orders-db copy"]),
            "orders-db copy 2"
        );
        let three = ["orders-db copy", "orders-db copy 2"];
        assert_eq!(copy("orders-db copy 2", &three), "orders-db copy 3");
        assert_eq!(copy("sales 2025", &["sales 2025"]), "sales 2025 copy");
        assert_eq!(copy("copy", &["copy"]), "copy copy");
    }

    #[test]
    fn the_copy_of_a_long_name_is_cut_to_fit() {
        let long = format!("{} {}", "x".repeat(58), "y".repeat(5));
        let copy = copy_name(&long, |_| false);
        assert_eq!(copy, format!("{} copy", "x".repeat(58)));
        assert!(check_name(&copy).is_ok());
        let wide = "注".repeat(64);
        let copy = copy_name(&wide, |name| !name.ends_with(" 12"));
        assert_eq!(copy.chars().count(), MAX_NAME_CHARS);
        assert!(check_name(&copy).is_ok());
    }
}
