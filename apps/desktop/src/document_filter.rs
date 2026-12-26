//! What Filter… of a column of documents asks: the comparisons a column takes by its kind, and what
//! its fields say. How a comparison is written in the FILTER field is the driver's.

use qd_core::{DocumentComparison, DocumentTextOp, FilterKind, Range};
use rust_i18n::t;

use crate::point_filter::{LeftOut, Values};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Equals,
    NotEquals,
    OneOf,
    Contains,
    StartsWith,
    EndsWith,
    Greater,
    AtLeast,
    Less,
    AtMost,
    Between,
    True,
    False,
    Null,
    Missing,
    NullOrMissing,
    NotNull,
    NotMissing,
}

/// The key can be there with `null`, or not be there, and those are not the same.
const PRESENCE: [Op; 5] = [
    Op::Null,
    Op::Missing,
    Op::NullOrMissing,
    Op::NotNull,
    Op::NotMissing,
];

impl Op {
    /// The comparisons of the menu. `current` is there also when the kind would not offer it: a
    /// filter typed by hand can say more than the box.
    pub fn of(kind: FilterKind, current: Op) -> Vec<Op> {
        use Op::*;
        let values: &[Op] = match kind {
            FilterKind::Text => &[Equals, NotEquals, Contains, StartsWith, EndsWith, OneOf],
            FilterKind::Number | FilterKind::Date => &[
                Equals, NotEquals, Greater, AtLeast, Less, AtMost, Between, OneOf,
            ],
            FilterKind::Bool => &[True, False],
            FilterKind::Id => &[Equals, NotEquals, OneOf],
            FilterKind::Any => &[Equals, NotEquals, Contains, OneOf],
        };
        let more = Some(current).filter(|op| !values.contains(op) && !PRESENCE.contains(op));
        values.iter().copied().chain(more).chain(PRESENCE).collect()
    }

    pub fn first(kind: FilterKind) -> Op {
        match kind {
            FilterKind::Bool => Op::True,
            _ => Op::Equals,
        }
    }

    pub fn values(self) -> Values {
        match self {
            Op::OneOf => Values::Many,
            Op::Between => Values::Two,
            Op::True | Op::False => Values::None,
            op if PRESENCE.contains(&op) => Values::None,
            _ => Values::One,
        }
    }

    /// The first of those of no value, after a rule in the menu.
    pub fn after_rule(self) -> bool {
        self == PRESENCE[0]
    }

    pub fn finds_text(self) -> bool {
        matches!(self, Op::Contains | Op::StartsWith | Op::EndsWith)
    }

    pub fn name(self) -> String {
        match self {
            Op::Equals => t!("filter.equals"),
            Op::NotEquals => t!("filter.not_equals"),
            Op::OneOf => t!("point_filter.one_of"),
            Op::Contains => t!("filter.contains"),
            Op::StartsWith => t!("filter.starts_with"),
            Op::EndsWith => t!("filter.ends_with"),
            Op::Greater => t!("filter.greater"),
            Op::AtLeast => t!("filter.at_least"),
            Op::Less => t!("filter.less"),
            Op::AtMost => t!("filter.at_most"),
            Op::Between => t!("filter.between"),
            Op::True => t!("filter.true"),
            Op::False => t!("filter.false"),
            Op::Null => t!("filter.null"),
            Op::Missing => t!("document_filter.missing"),
            Op::NullOrMissing => t!("document_filter.null_or_missing"),
            Op::NotNull => t!("filter.not_null"),
            Op::NotMissing => t!("document_filter.not_missing"),
        }
        .into_owned()
    }
}

/// What the fields say; the number of the field with nothing in it when that is not enough.
pub fn comparison(
    op: Op,
    texts: &[String],
    match_case: bool,
    left_out: LeftOut,
) -> Result<DocumentComparison, usize> {
    let wanted = match op.values() {
        Values::None => 0,
        Values::One => 1,
        Values::Two => 2,
        Values::Many => texts.len().max(1),
    };
    let empty = |field: &usize| texts.get(*field).is_none_or(|text| text.trim().is_empty());
    if let Some(field) = (0..wanted).find(empty) {
        return Err(field);
    }
    let one = || texts[0].clone();
    let text = |op| DocumentComparison::Text {
        op,
        text: one(),
        match_case,
    };
    let range = DocumentComparison::Range;
    Ok(match op {
        Op::Equals => DocumentComparison::Equals(one()),
        Op::NotEquals => DocumentComparison::NotEquals(one()),
        Op::OneOf => DocumentComparison::OneOf(texts.to_vec()),
        Op::Contains => text(DocumentTextOp::Contains),
        Op::StartsWith => text(DocumentTextOp::StartsWith),
        Op::EndsWith => text(DocumentTextOp::EndsWith),
        Op::Greater => range(Range {
            gt: Some(one()),
            ..Range::default()
        }),
        Op::AtLeast => range(Range {
            gte: Some(one()),
            ..Range::default()
        }),
        Op::Less => range(Range {
            lt: Some(one()),
            ..Range::default()
        }),
        Op::AtMost => range(Range {
            lte: Some(one()),
            ..Range::default()
        }),
        Op::Between => range(left_out.range(one(), texts[1].clone())),
        Op::True => DocumentComparison::Equals("true".into()),
        Op::False => DocumentComparison::Equals("false".into()),
        Op::Null => DocumentComparison::Null,
        Op::Missing => DocumentComparison::Missing,
        Op::NullOrMissing => DocumentComparison::NullOrMissing,
        Op::NotNull => DocumentComparison::NotNull,
        Op::NotMissing => DocumentComparison::NotMissing,
    })
}

/// How the box shows a comparison read from the filter: its values, Match case, and the ends of
/// `is between`.
pub fn op_of(comparison: DocumentComparison, kind: FilterKind) -> (Op, Vec<String>, bool, LeftOut) {
    let of = |op, values| (op, values, false, LeftOut::default());
    let none = |op| of(op, Vec::new());
    match comparison {
        DocumentComparison::Equals(value) if kind == FilterKind::Bool => {
            none(match value.as_str() {
                "false" => Op::False,
                _ => Op::True,
            })
        }
        DocumentComparison::Equals(value) => of(Op::Equals, vec![value]),
        DocumentComparison::NotEquals(value) => of(Op::NotEquals, vec![value]),
        DocumentComparison::OneOf(values) => of(Op::OneOf, values),
        DocumentComparison::Text {
            op,
            text,
            match_case,
        } => {
            let op = match op {
                DocumentTextOp::Contains => Op::Contains,
                DocumentTextOp::StartsWith => Op::StartsWith,
                DocumentTextOp::EndsWith => Op::EndsWith,
            };
            (op, vec![text], match_case, LeftOut::default())
        }
        DocumentComparison::Range(range) => {
            let left_out = LeftOut::of(&range);
            let (op, values) = match (range.gt.or(range.gte), range.lt.or(range.lte)) {
                (Some(low), Some(high)) => (Op::Between, vec![low, high]),
                (Some(low), None) if left_out.low => (Op::Greater, vec![low]),
                (Some(low), None) => (Op::AtLeast, vec![low]),
                (None, Some(high)) if left_out.high => (Op::Less, vec![high]),
                (None, Some(high)) => (Op::AtMost, vec![high]),
                (None, None) => (Op::first(kind), Vec::new()),
            };
            (op, values, false, left_out)
        }
        DocumentComparison::Null => none(Op::Null),
        DocumentComparison::Missing => none(Op::Missing),
        DocumentComparison::NullOrMissing => none(Op::NullOrMissing),
        DocumentComparison::NotNull => none(Op::NotNull),
        DocumentComparison::NotMissing => none(Op::NotMissing),
    }
}

/// What the server does that the words of the comparison do not say.
pub fn note(kind: FilterKind, op: Op, left_out: LeftOut, key: &str) -> Option<String> {
    let mut said = Vec::new();
    if op == Op::NotEquals {
        said.push(t!("document_filter.without_key", key = key));
    }
    if op == Op::Between {
        said.push(left_out.note());
    }
    if kind == FilterKind::Date && op.values() != Values::None {
        said.push(t!("point_filter.date_note"));
    }
    if kind == FilterKind::Any && op.values() != Values::None && !op.finds_text() {
        said.push(t!("document_filter.any_note"));
    }
    (!said.is_empty()).then(|| said.join(" "))
}

/// The first end of `is between` past the second; dates are not compared, as their zones may
/// differ.
pub fn over(kind: FilterKind, op: Op, texts: &[String]) -> bool {
    let number = |at: usize| texts.get(at)?.trim().parse::<f64>().ok();
    kind == FilterKind::Number
        && op == Op::Between
        && matches!((number(0), number(1)), (Some(low), Some(high)) if low > high)
}

#[cfg(test)]
mod tests {
    use qd_core::{DocumentComparison, FilterKind, Range};

    use super::{LeftOut, Op, PRESENCE, comparison, note, op_of, over};

    const KINDS: [FilterKind; 6] = [
        FilterKind::Text,
        FilterKind::Number,
        FilterKind::Date,
        FilterKind::Bool,
        FilterKind::Id,
        FilterKind::Any,
    ];

    fn texts(of: &[&str]) -> Vec<String> {
        of.iter().map(|text| (*text).to_owned()).collect()
    }

    #[test]
    fn the_box_shows_again_what_it_made() {
        for kind in KINDS {
            for op in Op::of(kind, Op::first(kind)) {
                let all = LeftOut::default();
                let made = comparison(op, &texts(&["1", "2"]), op.finds_text(), all).unwrap();
                let (shown, values, match_case, left_out) = op_of(made.clone(), kind);
                assert_eq!((shown, match_case), (op, op.finds_text()), "{kind:?}");
                let again = comparison(shown, &values, match_case, left_out);
                assert_eq!(again, Ok(made), "{kind:?}");
            }
        }
    }

    #[test]
    fn every_kind_can_ask_for_the_key_itself() {
        for kind in KINDS {
            let ops = Op::of(kind, Op::first(kind));
            assert!(ops.ends_with(&PRESENCE), "{kind:?}");
            assert_eq!(ops.iter().filter(|op| op.after_rule()).count(), 1);
            assert_eq!(ops[0], Op::first(kind));
        }
    }

    #[test]
    fn a_comparison_typed_by_hand_is_in_the_menu_once() {
        let ops = Op::of(FilterKind::Id, Op::Greater);
        assert_eq!(
            ops[..4],
            [Op::Equals, Op::NotEquals, Op::OneOf, Op::Greater]
        );
        assert_eq!(Op::of(FilterKind::Id, Op::Null).len(), 3 + PRESENCE.len());
        assert_eq!(
            Op::of(FilterKind::Text, Op::OneOf).len(),
            6 + PRESENCE.len()
        );
    }

    #[test]
    fn a_field_with_nothing_in_it_makes_no_comparison() {
        let made = |op, of: &[&str]| comparison(op, &texts(of), false, LeftOut::default());
        assert_eq!(made(Op::Equals, &[]), Err(0));
        assert_eq!(made(Op::Equals, &["  "]), Err(0));
        assert_eq!(made(Op::Between, &["1"]), Err(1));
        assert_eq!(made(Op::OneOf, &[]), Err(0));
        assert_eq!(made(Op::Missing, &[]), Ok(DocumentComparison::Missing));
    }

    #[test]
    fn a_range_keeps_the_ends_it_leaves_out() {
        for (low, high, said) in [
            (false, false, "Both ends included."),
            (true, false, "The first value is not included."),
            (false, true, "The second value is not included."),
            (
                true,
                true,
                "The first and the second value are not included.",
            ),
        ] {
            let end = |wanted: bool, value: &str| wanted.then(|| value.to_owned());
            let range = DocumentComparison::Range(Range {
                gt: end(low, "1"),
                gte: end(!low, "1"),
                lt: end(high, "5"),
                lte: end(!high, "5"),
            });
            let (op, values, _, left_out) = op_of(range.clone(), FilterKind::Number);
            assert_eq!((op, &values), (Op::Between, &texts(&["1", "5"])));
            assert_eq!(comparison(op, &values, false, left_out), Ok(range));
            let note = note(FilterKind::Number, op, left_out, "total");
            assert_eq!(note.as_deref(), Some(said));
        }
    }

    #[test]
    fn notes_say_what_the_server_does() {
        let said = |kind, op| note(kind, op, LeftOut::default(), "coupon");
        assert_eq!(
            said(FilterKind::Text, Op::NotEquals).unwrap(),
            "Includes documents without coupon."
        );
        assert_eq!(
            said(FilterKind::Date, Op::Between).unwrap(),
            "Both ends included. A date alone means 00:00 UTC."
        );
        assert_eq!(
            said(FilterKind::Any, Op::NotEquals).unwrap(),
            "Includes documents without coupon. 5 is a number, '5' is text."
        );
        assert_eq!(said(FilterKind::Text, Op::Equals), None);
        assert_eq!(said(FilterKind::Any, Op::Missing), None);
        assert_eq!(said(FilterKind::Date, Op::Null), None);
    }

    #[test]
    fn only_numbers_are_compared_with_one_another() {
        let is_over = |kind, low, high| over(kind, Op::Between, &texts(&[low, high]));
        assert!(is_over(FilterKind::Number, "5", "1.5"));
        assert!(!is_over(FilterKind::Number, "1", "5"));
        assert!(!is_over(FilterKind::Number, "5", "x"));
        assert!(!is_over(FilterKind::Date, "2026-02-01", "2026-01-01"));
        assert!(!over(FilterKind::Number, Op::Equals, &texts(&["5", "1"])));
    }
}
