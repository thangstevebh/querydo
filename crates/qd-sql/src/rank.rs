/// In the order a menu shows them when they match equally well.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CandidateKind {
    Column,
    Relation,
    Keyword,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Candidate {
    pub text: String,
    pub kind: CandidateKind,
}

/// The most a menu shows.
pub const RANK_LIMIT: usize = 200;

/// The candidates that match `prefix`, best first, at most [`RANK_LIMIT`]. Ignoring case, a
/// match at the start comes first, then at the start of a part after `_` (`id` in `order_id`),
/// then anywhere. Equal matches: columns, then relations, then keywords; shorter first; then
/// by letter. An empty prefix matches everything.
pub fn rank(prefix: &str, candidates: Vec<Candidate>) -> Vec<Candidate> {
    let prefix = prefix.to_lowercase();
    let mut ranked: Vec<_> = candidates
        .into_iter()
        .filter_map(|candidate| {
            let lower = candidate.text.to_lowercase();
            let level = match_level(&lower, &prefix)?;
            Some((
                level,
                candidate.kind,
                candidate.text.chars().count(),
                lower,
                candidate,
            ))
        })
        .collect();
    ranked.sort_by(|a, b| (a.0, a.1, a.2, &a.3, &a.4.text).cmp(&(b.0, b.1, b.2, &b.3, &b.4.text)));
    ranked.dedup_by(|a, b| a.4 == b.4);
    ranked.truncate(RANK_LIMIT);
    ranked.into_iter().map(|entry| entry.4).collect()
}

/// 0 is the best match.
fn match_level(text: &str, prefix: &str) -> Option<u8> {
    if text.starts_with(prefix) {
        Some(0)
    } else if text.split('_').skip(1).any(|part| part.starts_with(prefix)) {
        Some(1)
    } else if text.contains(prefix) {
        Some(2)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidates(list: &[(&str, CandidateKind)]) -> Vec<Candidate> {
        list.iter()
            .map(|(text, kind)| Candidate {
                text: (*text).to_owned(),
                kind: *kind,
            })
            .collect()
    }

    fn texts(ranked: &[Candidate]) -> Vec<&str> {
        ranked.iter().map(|c| c.text.as_str()).collect()
    }

    use CandidateKind::{Column, Keyword, Relation};

    #[test]
    fn start_then_part_then_anywhere() {
        let ranked = rank(
            "id",
            candidates(&[
                ("paid_at", Column),
                ("order_id", Column),
                ("id", Column),
                ("width", Column),
                ("identity", Keyword),
                ("name", Column),
            ]),
        );
        assert_eq!(
            texts(&ranked),
            ["id", "identity", "order_id", "width", "paid_at"]
        );
    }

    #[test]
    fn columns_then_relations_then_keywords_then_shorter_then_letters() {
        let ranked = rank(
            "or",
            candidates(&[
                ("ORDER", Keyword),
                ("orders", Relation),
                ("order_no", Column),
                ("origin", Column),
                ("OR", Keyword),
                ("Orbit", Column),
            ]),
        );
        assert_eq!(
            texts(&ranked),
            ["Orbit", "origin", "order_no", "orders", "OR", "ORDER"]
        );
    }

    #[test]
    fn case_and_non_ascii_letters_are_ignored_alike() {
        let ranked = rank(
            "ŘÍZ",
            candidates(&[("říz_káva", Relation), ("šálek_káva", Relation)]),
        );
        assert_eq!(texts(&ranked), ["říz_káva"]);
    }

    #[test]
    fn empty_prefix_keeps_all_and_duplicates_go() {
        let ranked = rank(
            "",
            candidates(&[
                ("b", Column),
                ("a", Keyword),
                ("b", Column),
                ("b", Relation),
            ]),
        );
        assert_eq!(texts(&ranked), ["b", "b", "a"]);
        assert_eq!(ranked[1].kind, Relation);
    }

    #[test]
    fn at_most_the_limit() {
        let many: Vec<_> = (0..1_000)
            .map(|n| Candidate {
                text: format!("c{n:04}"),
                kind: Column,
            })
            .collect();
        let ranked = rank("c", many);
        assert_eq!(ranked.len(), RANK_LIMIT);
        assert_eq!(ranked[0].text, "c0000");
    }
}
