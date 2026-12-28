//! The stages and the update operators as they are suggested: what each does, and what it is given
//! when it is chosen.

use std::ops::Range;

pub(crate) struct Stage {
    pub name: &'static str,
    pub does: &'static str,
    /// What goes after its name, with a `|` where the user goes on or one on each side of what the
    /// user types over. As much of it as can be is there, so that it runs, or needs little to.
    given: &'static str,
}

impl Stage {
    /// `$limit: 10`, and the bytes of it to select.
    pub fn text(&self) -> (String, Range<usize>) {
        let mut text = format!("{}: ", self.name);
        let mut marks = Vec::new();
        for (at, part) in self.given.split('|').enumerate() {
            if at > 0 {
                marks.push(text.len());
            }
            text.push_str(part);
        }
        let end = text.len();
        let from = marks.first().copied().unwrap_or(end);
        let to = marks.last().copied().unwrap_or(end);
        (text, from..to)
    }
}

const fn stage(name: &'static str, does: &'static str, given: &'static str) -> Stage {
    Stage { name, does, given }
}

/// Those of [`READ_STAGES`](crate::stages::READ_STAGES), in its order.
pub(crate) const STAGES: [Stage; 37] = [
    stage("$addFields", "adds or changes keys", "{|}"),
    stage(
        "$bucket",
        "groups by the ranges you give",
        "{groupBy: '$|', boundaries: [], default: 'other'}",
    ),
    stage(
        "$bucketAuto",
        "groups into ranges of even size",
        "{groupBy: '$|', buckets: 4}",
    ),
    stage(
        "$collStats",
        "the size of the collection",
        "{storageStats: {}}",
    ),
    stage("$count", "how many documents, as one", "'count'"),
    stage(
        "$densify",
        "fills the gaps in a sequence",
        "{field: '|', range: {step: 1, bounds: 'full'}}",
    ),
    stage("$documents", "documents written in the pipeline", "[{|}]"),
    stage(
        "$facet",
        "several pipelines on the same documents",
        "{first: [|]}",
    ),
    stage(
        "$fill",
        "gives missing and null keys a value",
        "{output: {|}}",
    ),
    stage(
        "$geoNear",
        "nearest first",
        "{near: {type: 'Point', coordinates: [|]}, distanceField: 'distance'}",
    ),
    stage(
        "$graphLookup",
        "follows links in a collection",
        "{from: '|', startWith: '$', connectFromField: '', connectToField: '_id', as: 'found'}",
    ),
    stage("$group", "one document for each _id", "{_id: |null|}"),
    stage("$indexStats", "how often each index was used", "{}"),
    stage("$limit", "the first documents only", "|10|"),
    stage(
        "$listSearchIndexes",
        "the collection's search indexes",
        "{}",
    ),
    stage(
        "$lookup",
        "joins documents of another collection",
        "{from: '|', localField: '', foreignField: '_id', as: 'found'}",
    ),
    stage("$match", "the documents a filter keeps", "{|}"),
    stage("$planCacheStats", "the query plans the server keeps", "{}"),
    stage("$project", "the keys to keep", "{|}"),
    stage(
        "$rankFusion",
        "one order out of several",
        "{input: {pipelines: {first: [|]}}}",
    ),
    stage(
        "$redact",
        "leaves out parts of documents",
        "{$cond: {if: |true|, then: '$$KEEP', else: '$$PRUNE'}}",
    ),
    stage(
        "$replaceRoot",
        "an object inside becomes the document",
        "{newRoot: '$|'}",
    ),
    stage(
        "$replaceWith",
        "an object inside becomes the document",
        "'$|'",
    ),
    stage("$sample", "documents picked at random", "{size: |10|}"),
    stage("$score", "gives each document a score", "{score: '$|'}"),
    stage(
        "$scoreFusion",
        "one score out of several",
        "{input: {pipelines: {first: [|]}, normalization: 'none'}}",
    ),
    stage(
        "$search",
        "finds text with a search index",
        "{text: {query: '|', path: ''}}",
    ),
    stage(
        "$searchMeta",
        "counts what a search finds",
        "{text: {query: '|', path: ''}}",
    ),
    stage("$set", "adds or changes keys", "{|}"),
    stage(
        "$setWindowFields",
        "ranks and running totals",
        "{partitionBy: '$|', sortBy: {}, output: {}}",
    ),
    stage("$skip", "leaves out the first documents", "|10|"),
    stage("$sort", "puts the documents in order", "{|}"),
    stage(
        "$sortByCount",
        "counts each value, most frequent first",
        "'$|'",
    ),
    stage(
        "$unionWith",
        "also reads another collection",
        "{coll: '|', pipeline: []}",
    ),
    stage("$unset", "leaves out keys", "'|'"),
    stage("$unwind", "one document for each item of an array", "'$|'"),
    stage(
        "$vectorSearch",
        "nearest vectors, with a search index",
        "{index: '|', path: '', queryVector: [], numCandidates: 100, limit: 10}",
    ),
];

/// Those of [`change`](crate::change), the most used first.
pub(crate) const OPERATORS: [Stage; 14] = [
    stage("$set", "give keys a value", "{|}"),
    stage("$unset", "remove keys", "{|}"),
    stage("$inc", "add to a number", "{|}"),
    stage("$rename", "rename keys", "{|}"),
    stage("$push", "add to an array", "{|}"),
    stage("$addToSet", "add to an array, unless it is there", "{|}"),
    stage("$pull", "take out of an array", "{|}"),
    stage("$pullAll", "take several out of an array", "{|}"),
    stage("$pop", "take the last out of an array", "{|}"),
    stage("$mul", "multiply a number", "{|}"),
    stage("$min", "keep the lower of two values", "{|}"),
    stage("$max", "keep the higher of two values", "{|}"),
    stage("$currentDate", "the time now", "{|}"),
    stage("$bit", "change the bits of a number", "{|}"),
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notation::pipeline;
    use crate::stages::READ_STAGES;

    #[test]
    fn every_reading_stage_has_a_text_that_can_be_read() {
        assert_eq!(STAGES.each_ref().map(|stage| stage.name), READ_STAGES);
        for stage in &STAGES {
            let (text, select) = stage.text();
            assert!(!text.contains('|') && text.get(select).is_some(), "{text}");
            let read = pipeline(&format!("[{{{text}}}]"));
            assert_eq!(read.problem, None, "{text}");
            assert_eq!(read.stages[0].name, stage.name);
            // It stands on a row of the menu beside the name.
            assert!(stage.does.len() + stage.name.len() <= 50, "{text}");
        }
    }

    #[test]
    fn every_operator_of_a_change_is_suggested() {
        let mut names = OPERATORS.each_ref().map(|operator| operator.name);
        assert_eq!(names[0], "$set");
        names.sort_unstable();
        assert_eq!(names, crate::change::OPERATORS);
        for operator in &OPERATORS {
            assert!(operator.does.len() + operator.name.len() <= 50);
        }
    }

    #[test]
    fn a_stage_goes_in_with_the_part_to_type_over_selected() {
        let text = |name: &str| {
            let stage = STAGES.iter().find(|stage| stage.name == name).unwrap();
            let (text, select) = stage.text();
            let selected = text[select.clone()].to_owned();
            (text, select.start, selected)
        };
        assert_eq!(
            text("$group"),
            ("$group: {_id: null}".into(), 14, "null".into())
        );
        assert_eq!(text("$limit"), ("$limit: 10".into(), 8, "10".into()));
        assert_eq!(text("$match"), ("$match: {}".into(), 9, String::new()));
        assert_eq!(text("$unwind"), ("$unwind: '$'".into(), 11, String::new()));
        // Nothing to fill in: on after it.
        assert_eq!(
            text("$count"),
            ("$count: 'count'".into(), 15, String::new())
        );
    }
}
