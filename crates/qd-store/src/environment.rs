//! Environments: the labels a user gives connections, with their safety settings.

use std::fmt;
use std::str::FromStr;
use std::time::Duration;

use uuid::Uuid;

use crate::StoreError;
use crate::name::name_problem;

pub const MAX_LABEL_CHARS: usize = 8;

/// Fixed for the life of an environment: a connection names its environment by `id`, so a
/// rename keeps the connections on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct EnvironmentId(Uuid);

impl EnvironmentId {
    /// The built-in Production, whatever it is named now.
    pub const PRODUCTION: Self = Self(Uuid::from_u128(0xa2f09666_fc99_4ef0_8265_2fec12bfb32c));

    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl Default for EnvironmentId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for EnvironmentId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.hyphenated().fmt(f)
    }
}

impl FromStr for EnvironmentId {
    type Err = uuid::Error;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Uuid::parse_str(text).map(Self)
    }
}

/// The eight colors an environment can have.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EnvironmentColor {
    Red,
    Orange,
    Amber,
    Green,
    Teal,
    Blue,
    Purple,
    Gray,
}

impl EnvironmentColor {
    pub const ALL: [Self; 8] = [
        Self::Red,
        Self::Orange,
        Self::Amber,
        Self::Green,
        Self::Teal,
        Self::Blue,
        Self::Purple,
        Self::Gray,
    ];

    /// As written in `connections.toml`.
    pub fn name(self) -> &'static str {
        match self {
            Self::Red => "red",
            Self::Orange => "orange",
            Self::Amber => "amber",
            Self::Green => "green",
            Self::Teal => "teal",
            Self::Blue => "blue",
            Self::Purple => "purple",
            Self::Gray => "gray",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|color| color.name() == name)
    }
}

/// What a session of a connection gets from its environment. `None` timeouts never end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Safety {
    /// Ask before a dangerous statement runs.
    pub confirm: bool,
    /// New tabs start in manual commit mode.
    pub manual_commit: bool,
    /// A half-read result nobody scrolls is closed after this long.
    pub idle_close: Option<Duration>,
    /// A transaction left open with no statement running is rolled back after this long.
    pub idle_rollback: Option<Duration>,
}

impl Safety {
    /// A connection without an environment, or whose environment is gone. A key missing from an
    /// environment in the file takes its value from here too.
    pub const NO_ENVIRONMENT: Self = Self {
        confirm: true,
        manual_commit: false,
        idle_close: Some(minutes(2)),
        idle_rollback: Some(minutes(5)),
    };

    pub fn of(environment: Option<&Environment>) -> Self {
        environment.map_or(Self::NO_ENVIRONMENT, |environment| environment.safety)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Environment {
    pub id: EnvironmentId,
    /// Unique without regard to case, under the rules of connection names.
    pub name: String,
    /// Shown in the toolbar: 1 to [`MAX_LABEL_CHARS`] characters.
    pub label: String,
    pub color: EnvironmentColor,
    /// What Read-only starts as when a connection is given this environment. Each
    /// connection keeps its own flag (`SavedConnection::read_only`).
    pub read_only: bool,
    pub safety: Safety,
}

impl Environment {
    /// The built-in Production, whatever it is named now, or one whose new connections start
    /// read-only.
    pub fn is_production(&self) -> bool {
        self.id == EnvironmentId::PRODUCTION || self.read_only
    }

    /// Production, Staging and Development, as a file without `environments` reads. Their ids are
    /// fixed, so every install agrees.
    pub fn built_in() -> [Self; 3] {
        let built_in = |id: &str, name: &str, label: &str, color, production: bool, idle| Self {
            id: id.parse().expect("a fixed UUID"),
            name: name.to_owned(),
            label: label.to_owned(),
            color,
            read_only: production,
            safety: Safety {
                confirm: true,
                manual_commit: production,
                idle_close: Some(idle),
                idle_rollback: Some(if production { minutes(5) } else { idle }),
            },
        };
        [
            built_in(
                "a2f09666-fc99-4ef0-8265-2fec12bfb32c",
                "Production",
                "Prod",
                EnvironmentColor::Red,
                true,
                minutes(2),
            ),
            built_in(
                "2c351b51-c601-4b06-ada1-6485ed75f4b6",
                "Staging",
                "Stage",
                EnvironmentColor::Amber,
                false,
                minutes(15),
            ),
            built_in(
                "9e22d9ab-b661-4740-be82-88a49fc08098",
                "Development",
                "Dev",
                EnvironmentColor::Green,
                false,
                minutes(30),
            ),
        ]
    }
}

/// Why tables are never copied into a connection: the one rule of `qd copy` and the app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotCopiedInto {
    /// The built-in Production, or an environment whose new connections start read-only: its
    /// name.
    Environment(String),
    /// The connection's own Read-only.
    ReadOnly,
}

impl NotCopiedInto {
    /// Of a connection in `environment`, which may be gone, with its own Read-only flag.
    pub fn of(environment: Option<&Environment>, read_only: bool) -> Option<Self> {
        match environment {
            Some(environment) if environment.is_production() => {
                Some(Self::Environment(environment.name.clone()))
            }
            _ if read_only => Some(Self::ReadOnly),
            _ => None,
        }
    }

    /// As the list of connections to copy into says it.
    pub fn sentence(&self) -> String {
        match self {
            Self::Environment(name) => format!("Tables are never copied into {name}."),
            Self::ReadOnly => "This connection is read-only.".to_owned(),
        }
    }
}

const fn minutes(count: u64) -> Duration {
    Duration::from_secs(count * 60)
}

pub fn check_environment_name(name: &str) -> Result<(), StoreError> {
    name_problem(name).map_or(Ok(()), |problem| {
        Err(StoreError::InvalidEnvironmentName(problem))
    })
}

pub fn check_label(label: &str) -> Result<(), StoreError> {
    let problem = if label.is_empty() {
        Some("must not be empty")
    } else if label.trim() != label {
        Some("must not start or end with a space")
    } else if label.chars().count() > MAX_LABEL_CHARS {
        Some("must be at most 8 characters long")
    } else if label.chars().any(char::is_control) {
        Some("must not hold control characters")
    } else {
        None
    };
    problem.map_or(Ok(()), |problem| Err(StoreError::InvalidLabel(problem)))
}

/// Everything [`crate::ConnectionStore::add_environment`] and `update_environment` check
/// before they write.
pub(crate) fn check_environment(environment: &Environment) -> Result<(), StoreError> {
    check_environment_name(&environment.name)?;
    check_label(&environment.label)?;
    let safety = &environment.safety;
    for timeout in [safety.idle_close, safety.idle_rollback]
        .into_iter()
        .flatten()
    {
        if timeout < Duration::from_secs(1) || timeout.subsec_nanos() != 0 {
            return Err(StoreError::InvalidTimeout);
        }
    }
    Ok(())
}

/// `"30s"`, `"5m"`, `"1h"` or `"never"`, as a user may type them into the file; `None` for
/// anything else, zero included.
pub(crate) fn parse_timeout(text: &str) -> Option<Option<Duration>> {
    if text == "never" {
        return Some(None);
    }
    let (count, seconds) = [("s", 1), ("m", 60), ("h", 3600)]
        .into_iter()
        .find_map(|(unit, seconds)| text.strip_suffix(unit).map(|count| (count, seconds)))?;
    if count.is_empty() || !count.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let count: u64 = count.parse().ok().filter(|count| *count > 0)?;
    Some(Some(Duration::from_secs(count.checked_mul(seconds)?)))
}

/// In the largest unit that divides the time, so `"2m"` reads back as written.
pub(crate) fn format_timeout(timeout: Option<Duration>) -> String {
    let Some(timeout) = timeout else {
        return "never".to_owned();
    };
    let seconds = timeout.as_secs();
    if seconds % 3600 == 0 {
        format!("{}h", seconds / 3600)
    } else if seconds % 60 == 0 {
        format!("{}m", seconds / 60)
    } else {
        format!("{seconds}s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn production_and_read_only_environments_are_never_copied_into() {
        let [production, staging, _] = Environment::built_in();
        assert_eq!(production.id, EnvironmentId::PRODUCTION);
        let renamed = Environment {
            name: "Live".to_owned(),
            read_only: false,
            ..production
        };
        assert_eq!(
            NotCopiedInto::of(Some(&renamed), false),
            Some(NotCopiedInto::Environment("Live".to_owned()))
        );
        let eu = Environment {
            id: EnvironmentId::new(),
            name: "Prod EU".to_owned(),
            read_only: true,
            ..staging.clone()
        };
        let refused = NotCopiedInto::of(Some(&eu), false).unwrap();
        assert_eq!(refused.sentence(), "Tables are never copied into Prod EU.");
        assert_eq!(NotCopiedInto::of(Some(&staging), false), None);
        assert_eq!(
            NotCopiedInto::of(Some(&staging), true),
            Some(NotCopiedInto::ReadOnly)
        );
        assert_eq!(
            NotCopiedInto::of(None, true).unwrap().sentence(),
            "This connection is read-only."
        );
        assert_eq!(NotCopiedInto::of(None, false), None);
    }

    #[test]
    fn timeouts_read_as_people_write_them() {
        let read = |text| parse_timeout(text).map(|t| t.map(|d| d.as_secs()));
        assert_eq!(read("never"), Some(None));
        assert_eq!(read("30s"), Some(Some(30)));
        assert_eq!(read("2m"), Some(Some(120)));
        assert_eq!(read("05m"), Some(Some(300)));
        assert_eq!(read("1h"), Some(Some(3600)));
        assert_eq!(read("90m"), Some(Some(5400)));
        for bad in [
            "",
            "0m",
            "0s",
            "m",
            "5",
            "5d",
            "5 m",
            " 5m",
            "5m ",
            "-5m",
            "+5m",
            "5M",
            "1.5h",
            "Never",
            "5mm",
            "١m",
            "99999999999999999999s",
            "18446744073709551615h",
        ] {
            assert_eq!(read(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn timeouts_write_in_the_largest_unit() {
        let write = |seconds| format_timeout(Some(Duration::from_secs(seconds)));
        assert_eq!(format_timeout(None), "never");
        assert_eq!(write(30), "30s");
        assert_eq!(write(90), "90s");
        assert_eq!(write(120), "2m");
        assert_eq!(write(420), "7m");
        assert_eq!(write(3600), "1h");
        assert_eq!(write(5400), "90m");
        assert_eq!(write(7200), "2h");
        for seconds in [1, 59, 61, 3599, 3601, 86400] {
            assert_eq!(
                parse_timeout(&write(seconds)),
                Some(Some(Duration::from_secs(seconds)))
            );
        }
    }

    #[test]
    fn labels_have_their_own_rules() {
        for label in ["Prod", "Stage", "Dev", "UAT", "本番", "12345678", "a b"] {
            assert!(check_label(label).is_ok(), "{label}");
        }
        let problem = |label: &str| check_label(label).unwrap_err().to_string();
        assert_eq!(problem(""), "the environment label must not be empty");
        assert!(problem(" Prod").contains("space"));
        assert!(problem("123456789").contains("8 characters"));
        assert!(problem("a\tb").contains("control"));
        assert!(check_label("-prod").is_ok(), "a label is never a flag");
    }

    #[test]
    fn colors_round_trip_by_name() {
        for color in EnvironmentColor::ALL {
            assert_eq!(EnvironmentColor::from_name(color.name()), Some(color));
        }
        assert_eq!(EnvironmentColor::from_name("Red"), None);
        assert_eq!(EnvironmentColor::from_name("grey"), None);
    }

    #[test]
    fn the_built_in_environments() {
        let [production, staging, development] = Environment::built_in();
        for environment in [&production, &staging, &development] {
            check_environment(environment).unwrap();
            assert!(environment.safety.confirm, "{}", environment.name);
        }
        assert!(production.read_only && production.safety.manual_commit);
        assert!(!staging.read_only && !staging.safety.manual_commit);
        assert!(!development.read_only && !development.safety.manual_commit);
        let minutes = |environment: &Environment| {
            let safety = environment.safety;
            (
                safety.idle_close.unwrap().as_secs() / 60,
                safety.idle_rollback.unwrap().as_secs() / 60,
            )
        };
        assert_eq!(minutes(&production), (2, 5));
        assert_eq!(minutes(&staging), (15, 15));
        assert_eq!(minutes(&development), (30, 30));
        assert_eq!(
            [&production.label, &staging.label, &development.label],
            ["Prod", "Stage", "Dev"]
        );
        assert_eq!(
            [production.color, staging.color, development.color],
            [
                EnvironmentColor::Red,
                EnvironmentColor::Amber,
                EnvironmentColor::Green
            ]
        );
        assert_eq!(Environment::built_in(), Environment::built_in());
    }

    #[test]
    fn timeouts_must_be_whole_seconds() {
        let mut environment = Environment::built_in()[0].clone();
        for bad in [
            Duration::ZERO,
            Duration::from_millis(500),
            Duration::from_millis(1500),
        ] {
            environment.safety.idle_rollback = Some(bad);
            assert!(matches!(
                check_environment(&environment),
                Err(StoreError::InvalidTimeout)
            ));
        }
        environment.safety.idle_rollback = None;
        check_environment(&environment).unwrap();
    }
}
