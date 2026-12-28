//! How a change of many documents ended, in the words that the user reads.

use std::time::Duration;

use qd_core::{CollectionName, DocumentValue, Error, Result, WriteRefusal};

use crate::document_bulk::PATIENCE;
use crate::edit::{counted, grouped};

/// What the messages say is done.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verb {
    Update,
    Delete,
}

impl Verb {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Update => "update",
            Self::Delete => "delete",
        }
    }

    fn doing(self) -> &'static str {
        match self {
            Self::Update => "updating",
            Self::Delete => "deleting",
        }
    }

    /// `Updated`, at the start of a sentence.
    fn did(self) -> &'static str {
        match self {
            Self::Update => "Updated",
            Self::Delete => "Deleted",
        }
    }

    /// What the documents were.
    pub(crate) fn done(self) -> &'static str {
        match self {
            Self::Update => "changed",
            Self::Delete => "deleted",
        }
    }
}

/// How many documents a run is through with, of all that its plan has.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BulkCount {
    pub of: u64,
    /// Changed, or deleted.
    pub changed: u64,
    /// Those that had the values already.
    pub same: u64,
    /// Those that no longer matched the filter, or were gone. They were left alone.
    pub left_alone: u64,
}

impl BulkCount {
    pub fn through(&self) -> u64 {
        self.changed + self.same + self.left_alone
    }

    pub(crate) fn add(&mut self, sent: usize, matched: u64, changed: u64) {
        self.changed += changed;
        self.same += matched.saturating_sub(changed);
        self.left_alone += (sent as u64).saturating_sub(matched);
    }

    /// Those of a group that is written for good now.
    pub(crate) fn include(&mut self, group: Self) {
        self.changed += group.changed;
        self.same += group.same;
        self.left_alone += group.left_alone;
    }
}

/// A run that is through with all of its documents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BulkDone {
    pub verb: Verb,
    pub count: BulkCount,
    pub elapsed: Duration,
}

impl BulkDone {
    /// `Updated 6,377 documents in 0.4 s.`; `time` is `elapsed` as the shell writes a time.
    pub fn told(&self, time: &str) -> String {
        let BulkCount {
            of,
            changed,
            same,
            left_alone,
        } = self.count;
        let all_same = changed == 0 && same > 0 && left_alone == 0;
        if all_same {
            return match of {
                1 => "Nothing changed: the document already had these values.".into(),
                _ => format!(
                    "Nothing changed: all {} already had these values.",
                    documents(of)
                ),
            };
        }
        let mut told = match changed {
            0 => format!("Nothing was {}.", self.verb.done()),
            _ => format!("{} {} in {time}.", self.verb.did(), documents(changed)),
        };
        if same > 0 {
            told.push_str(&format!(" {} already had these values.", grouped(same)));
        }
        if left_alone > 0 {
            let was = if left_alone == 1 { "was" } else { "were" };
            told.push_str(&format!(
                " {} no longer matched the filter and {was} left alone.",
                grouped(left_alone)
            ));
        }
        told
    }
}

/// A document that the server refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefusedId {
    pub id: DocumentValue,
    /// As its cell shows it, cut when long.
    pub shown: String,
    /// The filter that finds it.
    pub filter: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum BulkStop {
    /// The user asked for it.
    Cancelled,
    /// No answer came. `asked`: the server told afterwards what became of the last group.
    Lost {
        asked: bool,
    },
    /// The server refused one of the documents; `None` when it does not say which.
    Document(Option<RefusedId>, WriteRefusal),
    /// The server refused to go on, whatever the document.
    Command(WriteRefusal),
    /// Another program held one of the documents for longer than the patience of a run.
    Busy,
    /// The collection is not the one that the user reviewed.
    Replaced(CollectionName),
    NotAllowed(CollectionName),
    /// The server has transactions now and had none, or the other way round.
    ServerChanged,
    Query(Error),
}

/// What nobody knows of the last group.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Doubt {
    None,
    /// From none to all of so many documents were done, and nothing goes on.
    UpTo(u64),
    /// The server does not answer, and may still do them.
    NotKnown(u64),
}

/// Why a run is not through. What it did all the same is in `count`, and that is certain.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[error("{}", self.told())]
pub struct BulkStopped {
    pub verb: Verb,
    pub server: String,
    pub count: BulkCount,
    pub why: BulkStop,
    pub doubt: Doubt,
    /// [`DocumentsHandle::continue_bulk`] goes on with the documents left.
    pub can_continue: bool,
    pub elapsed: Duration,
}

impl BulkStopped {
    /// [`DocumentsHandle::check_bulk`] asks the server once more.
    pub fn can_check(&self) -> bool {
        matches!(self.doubt, Doubt::NotKnown(_))
    }

    fn told(&self) -> String {
        let (verb, server) = (self.verb, &self.server);
        let done = verb.done();
        let changed = self.count.changed;
        let of = documents(self.count.of);
        if let Doubt::NotKnown(next) = self.doubt {
            let start = match self.why {
                BulkStop::Cancelled => format!("The {} was cancelled", verb.name()),
                _ => "The connection was lost".into(),
            };
            let certain = match changed {
                0 => String::new(),
                _ => format!(" At least {} {} {done}.", documents(changed), were(changed)),
            };
            let which = match (self.count.through(), next) {
                (0, 1) if self.count.of == 1 => "the document was".to_owned(),
                (0, next) if next == self.count.of => format!("the {} were", documents(next)),
                (0, 1) => "the first one was".into(),
                (0, _) => format!("the first {} were", grouped(next)),
                (_, 1) => "the next one was".into(),
                _ => format!("the next {} were", grouped(next)),
            };
            let end = if changed == 0 {
                format!(" {done}")
            } else {
                String::new()
            };
            return format!(
                "{start}, and {server} does not answer.{certain} It is not known whether {which}{end}."
            );
        }
        let so_far = match self.doubt {
            Doubt::UpTo(more) => format!(
                "Between {} and {} of {of} were {done}",
                grouped(changed),
                grouped(changed + more)
            ),
            _ if changed == 0 => format!("Nothing was {done}"),
            _ => format!("{} of {of} {} {done}", grouped(changed), were(changed)),
        };
        let reason = match &self.why {
            BulkStop::Cancelled if self.doubt == Doubt::None && changed == 0 => {
                return format!("Cancelled. {so_far}.");
            }
            BulkStop::Cancelled => return format!("Cancelled. {so_far} before it stopped."),
            BulkStop::Lost { asked } => {
                let lost = format!("The connection was lost while {}.", verb.doing());
                return match asked {
                    true => format!(
                        "{lost} querydo connected again and asked the server: {}.",
                        so_far.replacen("Nothing", "nothing", 1)
                    ),
                    false => format!("{lost} {so_far}."),
                };
            }
            BulkStop::Document(Some(which), refusal) => {
                format!(
                    "The server refused document {}: {}.",
                    which.shown, refusal.said
                )
            }
            BulkStop::Document(None, refusal) => {
                format!("The server refused one of the documents: {}.", refusal.said)
            }
            BulkStop::Command(refusal) => {
                format!("The server refused the {}: {}.", verb.name(), refusal.said)
            }
            BulkStop::Busy => format!(
                "Another program kept a document locked for {} seconds.",
                PATIENCE.as_secs()
            ),
            BulkStop::Replaced(name) => format!(
                "{name} was dropped or replaced after you reviewed the {}.",
                verb.name()
            ),
            BulkStop::NotAllowed(name) => {
                format!("This user may not {} {name} on this server.", verb.name())
            }
            BulkStop::ServerChanged => format!(
                "The server changed since the review. Review the {} again.",
                verb.name()
            ),
            BulkStop::Query(error) => format!("{}.", error.to_string().trim_end_matches('.')),
        };
        let then = if matches!(self.why, BulkStop::Query(_)) {
            ':'
        } else {
            '.'
        };
        match self.count.through() {
            0 => format!("Nothing was {done}{then} {reason}"),
            _ => format!(
                "{} {} of {of}, then stopped{then} {reason}",
                verb.did(),
                grouped(changed)
            ),
        }
    }
}

fn were(count: u64) -> &'static str {
    if count == 1 { "was" } else { "were" }
}

fn documents(count: u64) -> String {
    counted(count, "document")
}

pub type BulkEnd = Result<BulkDone, Box<BulkStopped>>;

#[cfg(test)]
mod tests {
    use qd_core::DocumentBytes;

    use super::*;

    fn count(of: u64, changed: u64) -> BulkCount {
        BulkCount {
            of,
            changed,
            ..BulkCount::default()
        }
    }

    fn done(verb: Verb, changed: u64, same: u64, left_alone: u64) -> String {
        let count = BulkCount {
            of: changed + same + left_alone,
            changed,
            same,
            left_alone,
        };
        let elapsed = Duration::from_millis(400);
        BulkDone {
            verb,
            count,
            elapsed,
        }
        .told("0.4 s")
    }

    fn stopped(count: BulkCount, why: BulkStop, doubt: Doubt) -> BulkStopped {
        BulkStopped {
            verb: Verb::Update,
            server: "shop-dev".into(),
            count,
            why,
            doubt,
            can_continue: false,
            elapsed: Duration::ZERO,
        }
    }

    fn told(count: BulkCount, why: BulkStop) -> String {
        stopped(count, why, Doubt::None).to_string()
    }

    fn refusal() -> WriteRefusal {
        WriteRefusal {
            busy: false,
            keys: vec!["total".into()],
            said: "the rules of this collection need the key total".into(),
        }
    }

    fn document() -> BulkStop {
        let which = RefusedId {
            id: DocumentValue(DocumentBytes(Vec::new())),
            shown: "660000000000000000000129".into(),
            filter: "{_id: ObjectId('660000000000000000000129')}".into(),
        };
        BulkStop::Document(Some(which), refusal())
    }

    fn orders() -> CollectionName {
        CollectionName::new("shop", "orders")
    }

    #[test]
    fn a_run_that_is_through_says_what_it_did() {
        use Verb::{Delete, Update};
        for (verb, numbers, said) in [
            (Update, (6_377, 0, 0), "Updated 6,377 documents in 0.4 s."),
            (Delete, (6_377, 0, 0), "Deleted 6,377 documents in 0.4 s."),
            (Update, (1, 0, 0), "Updated 1 document in 0.4 s."),
            (
                Update,
                (6_370, 0, 7),
                "Updated 6,370 documents in 0.4 s. 7 no longer matched the filter and were left \
                 alone.",
            ),
            (
                Update,
                (0, 6_377, 0),
                "Nothing changed: all 6,377 documents already had these values.",
            ),
            (
                Update,
                (0, 1, 0),
                "Nothing changed: the document already had these values.",
            ),
            (
                Update,
                (6_000, 370, 1),
                "Updated 6,000 documents in 0.4 s. 370 already had these values. 1 no longer \
                 matched the filter and was left alone.",
            ),
            (
                Delete,
                (0, 0, 2),
                "Nothing was deleted. 2 no longer matched the filter and were left alone.",
            ),
        ] {
            let (changed, same, left_alone) = numbers;
            assert_eq!(done(verb, changed, same, left_alone), said);
        }
    }

    #[test]
    fn a_run_that_stopped_says_how_far_it_came() {
        let half = count(428_572, 214_000);
        let none = count(6_377, 0);
        for (count, why, said) in [
            (
                none,
                document(),
                "Nothing was changed. The server refused document 660000000000000000000129: the \
                 rules of this collection need the key total.",
            ),
            (
                half,
                document(),
                "Updated 214,000 of 428,572 documents, then stopped. The server refused document \
                 660000000000000000000129: the rules of this collection need the key total.",
            ),
            (
                none,
                BulkStop::Document(None, refusal()),
                "Nothing was changed. The server refused one of the documents: the rules of this \
                 collection need the key total.",
            ),
            (
                half,
                BulkStop::Busy,
                "Updated 214,000 of 428,572 documents, then stopped. Another program kept a \
                 document locked for 5 seconds.",
            ),
            (
                half,
                BulkStop::Cancelled,
                "Cancelled. 214,000 of 428,572 documents were changed before it stopped.",
            ),
            (none, BulkStop::Cancelled, "Cancelled. Nothing was changed."),
            (
                half,
                BulkStop::Lost { asked: true },
                "The connection was lost while updating. querydo connected again and asked the \
                 server: 214,000 of 428,572 documents were changed.",
            ),
            (
                none,
                BulkStop::Lost { asked: true },
                "The connection was lost while updating. querydo connected again and asked the \
                 server: nothing was changed.",
            ),
            (
                half,
                BulkStop::Lost { asked: false },
                "The connection was lost while updating. 214,000 of 428,572 documents were changed.",
            ),
            (
                none,
                BulkStop::Replaced(orders()),
                "Nothing was changed. shop.orders was dropped or replaced after you reviewed the \
                 update.",
            ),
            (
                none,
                BulkStop::NotAllowed(orders()),
                "Nothing was changed. This user may not update shop.orders on this server.",
            ),
            (
                half,
                BulkStop::Query(Error::Unsupported("no way there".into())),
                "Updated 214,000 of 428,572 documents, then stopped: not supported: no way there.",
            ),
        ] {
            assert_eq!(told(count, why), said);
        }
    }

    #[test]
    fn what_nobody_knows_is_said_as_a_range() {
        let lost = || BulkStop::Lost { asked: false };
        let of = |changed| count(428_572, changed);
        for (count, why, doubt, said) in [
            (
                of(12_000),
                BulkStop::Lost { asked: false },
                Doubt::UpTo(1_000),
                "The connection was lost while updating. Between 12,000 and 13,000 of 428,572 \
                 documents were changed.",
            ),
            (
                of(0),
                BulkStop::Cancelled,
                Doubt::UpTo(1_000),
                "Cancelled. Between 0 and 1,000 of 428,572 documents were changed before it \
                 stopped.",
            ),
            (
                of(132_000),
                lost(),
                Doubt::NotKnown(1_000),
                "The connection was lost, and shop-dev does not answer. At least 132,000 documents \
                 were changed. It is not known whether the next 1,000 were.",
            ),
            (
                of(0),
                lost(),
                Doubt::NotKnown(1_000),
                "The connection was lost, and shop-dev does not answer. It is not known whether \
                 the first 1,000 were changed.",
            ),
            (
                BulkCount {
                    of: 6_377,
                    ..BulkCount::default()
                },
                BulkStop::Cancelled,
                Doubt::NotKnown(6_377),
                "The update was cancelled, and shop-dev does not answer. It is not known whether \
                 the 6,377 documents were changed.",
            ),
        ] {
            assert_eq!(stopped(count, why, doubt).to_string(), said);
        }
        assert!(stopped(of(1), lost(), Doubt::NotKnown(5)).can_check());
        assert!(!stopped(of(1), lost(), Doubt::UpTo(5)).can_check());
    }
}
