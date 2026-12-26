//! The stages of a pipeline that querydo sends: a list of those that read. Any other is refused by
//! name before anything goes to the server, so a stage that writes, added by a later MongoDB, does
//! not go through either.

use bson::{RawArrayBuf, RawBsonRef, RawDocument};
use qd_core::{DocumentBytes, Error, Result, StageProblem, StageProblemKind};

/// From what the servers of 7.0 to 9.0 list of themselves (`serverStatus`, `aggStageCounters`),
/// less those that write, never end, or work inside the server only.
pub const READ_STAGES: [&str; 37] = [
    "$addFields",
    "$bucket",
    "$bucketAuto",
    "$collStats",
    "$count",
    "$densify",
    "$documents",
    "$facet",
    "$fill",
    "$geoNear",
    "$graphLookup",
    "$group",
    "$indexStats",
    "$limit",
    "$listSearchIndexes",
    "$lookup",
    "$match",
    "$planCacheStats",
    "$project",
    "$rankFusion",
    "$redact",
    "$replaceRoot",
    "$replaceWith",
    "$sample",
    "$score",
    "$scoreFusion",
    "$search",
    "$searchMeta",
    "$set",
    "$setWindowFields",
    "$skip",
    "$sort",
    "$sortByCount",
    "$unionWith",
    "$unset",
    "$unwind",
    "$vectorSearch",
];

/// Those that change no document.
const KEEPING_STAGES: [&str; 7] = [
    "$limit",
    "$match",
    "$sample",
    "$search",
    "$skip",
    "$sort",
    "$vectorSearch",
];

/// Those whose documents have the keys they had, and maybe more, besides [`KEEPING_STAGES`].
const ADDING_STAGES: [&str; 13] = [
    "$addFields",
    "$densify",
    "$fill",
    "$geoNear",
    "$graphLookup",
    "$lookup",
    "$rankFusion",
    "$score",
    "$scoreFusion",
    "$set",
    "$setWindowFields",
    "$unionWith",
    "$unwind",
];

const WRITE_STAGES: [&str; 2] = ["$merge", "$out"];
const ENDLESS_STAGE: &str = "$changeStream";

/// Stages checked by [`Pipeline::checked`], the only way to make one.
#[derive(Debug, Clone)]
pub(crate) struct Pipeline(RawArrayBuf);

impl Pipeline {
    pub fn empty() -> Self {
        Self(RawArrayBuf::new())
    }

    pub fn checked(stages: &[DocumentBytes]) -> Result<Self> {
        let mut checked = RawArrayBuf::new();
        for (at, stage) in stages.iter().enumerate() {
            let stage = document(stage)?;
            check_stage(stage, &mut vec![at.to_string()]).map_err(Error::Stage)?;
            checked.push(stage);
        }
        Ok(Self(checked))
    }

    /// With one more stage of querydo's own at the end.
    pub fn then(mut self, stage: &RawDocument) -> Result<Self> {
        check_stage(stage, &mut Vec::new()).map_err(Error::Stage)?;
        self.0.push(stage);
        Ok(self)
    }

    pub fn array(&self) -> &RawArrayBuf {
        &self.0
    }
}

/// A document of the user, which must at least be one.
pub(crate) fn document(bytes: &DocumentBytes) -> Result<&RawDocument> {
    RawDocument::from_bytes(&bytes.0)
        .map_err(|_| Error::InvalidConfig("a document of the query cannot be read".into()))
}

type Checked<T = ()> = std::result::Result<T, StageProblem>;

pub(crate) fn keeps(stage: &str) -> bool {
    KEEPING_STAGES.contains(&stage)
}

/// The keys of the documents that go into `stage` are there in those that come out.
pub(crate) fn leaves_keys(stage: &str) -> bool {
    keeps(stage) || ADDING_STAGES.contains(&stage)
}

/// `path` is where the stage stands, and where a problem stands when there is one.
pub(crate) fn check_stage(stage: &RawDocument, path: &mut Vec<String>) -> Checked {
    let mut keys = stage.iter();
    let (Some(Ok((name, value))), None) = (keys.next(), keys.next()) else {
        return Err(problem(StageProblemKind::NotOneKey, path));
    };
    let name = name.as_str();
    if WRITE_STAGES.contains(&name) {
        return Err(problem(StageProblemKind::Writes(name.to_owned()), path));
    }
    if name == ENDLESS_STAGE {
        return Err(problem(StageProblemKind::NeverEnds(name.to_owned()), path));
    }
    if !READ_STAGES.contains(&name) {
        let kind = StageProblemKind::Unknown {
            stage: name.to_owned(),
            near: near(name, &READ_STAGES),
        };
        return Err(problem(kind, path));
    }
    path.push(name.to_owned());
    check_inside(name, value, path)?;
    path.pop();
    Ok(())
}

/// The pipelines a stage holds. A key written twice is looked at twice: which one counts is the
/// server's to say.
fn check_inside(name: &str, value: RawBsonRef<'_>, path: &mut Vec<String>) -> Checked {
    let RawBsonRef::Document(value) = value else {
        return Ok(());
    };
    match name {
        "$lookup" | "$unionWith" => {
            for stages in named(value, "pipeline", path)? {
                check_pipeline("pipeline", stages, path)?;
            }
        }
        "$facet" => check_each(value, path)?,
        "$rankFusion" | "$scoreFusion" => {
            for input in named(value, "input", path)? {
                let RawBsonRef::Document(input) = input else {
                    continue;
                };
                for pipelines in named(input, "pipelines", path)? {
                    if let RawBsonRef::Document(pipelines) = pipelines {
                        path.extend(["input".to_owned(), "pipelines".to_owned()]);
                        check_each(pipelines, path)?;
                        path.truncate(path.len() - 2);
                    }
                }
            }
        }
        _ => {}
    }
    Ok(())
}

fn named<'a>(value: &'a RawDocument, key: &str, path: &[String]) -> Checked<Vec<RawBsonRef<'a>>> {
    let mut found = Vec::new();
    for entry in value {
        let Ok((name, value)) = entry else {
            return Err(problem(StageProblemKind::NotOneKey, path));
        };
        if name.as_str() == key {
            found.push(value);
        }
    }
    Ok(found)
}

fn check_each(pipelines: &RawDocument, path: &mut Vec<String>) -> Checked {
    for entry in pipelines {
        let Ok((name, stages)) = entry else {
            return Err(problem(StageProblemKind::NotOneKey, path));
        };
        check_pipeline(name.as_str(), stages, path)?;
    }
    Ok(())
}

fn check_pipeline(key: &str, stages: RawBsonRef<'_>, path: &mut Vec<String>) -> Checked {
    let RawBsonRef::Array(stages) = stages else {
        return Ok(());
    };
    path.push(key.to_owned());
    for (at, stage) in stages.into_iter().enumerate() {
        path.push(at.to_string());
        match stage {
            Ok(RawBsonRef::Document(stage)) => check_stage(stage, path)?,
            _ => return Err(problem(StageProblemKind::NotOneKey, path)),
        }
        path.pop();
    }
    path.pop();
    Ok(())
}

fn problem(kind: StageProblemKind, path: &[String]) -> StageProblem {
    StageProblem {
        kind,
        path: path.to_vec(),
    }
}

/// The one of `known` at most two letters away: `$group` for `$grop`.
pub(crate) fn near(name: &str, known: &[&'static str]) -> Option<&'static str> {
    known
        .iter()
        .map(|known| (distance(name, known), *known))
        .filter(|(distance, _)| *distance <= 2)
        .min()
        .map(|(_, known)| known)
}

/// Letters to add, drop or change to turn one into the other, capitals aside.
fn distance(from: &str, to: &str) -> usize {
    let to: Vec<char> = to.to_lowercase().chars().collect();
    let mut row: Vec<usize> = (0..=to.len()).collect();
    for (i, a) in from.to_lowercase().chars().enumerate() {
        let mut corner = std::mem::replace(&mut row[0], i + 1);
        for (j, b) in to.iter().enumerate() {
            let changed = corner + usize::from(a != *b);
            corner = row[j + 1];
            row[j + 1] = changed.min(row[j] + 1).min(corner + 1);
        }
    }
    row[to.len()]
}

#[cfg(test)]
mod tests {
    use bson::{RawDocumentBuf, rawdoc};

    use super::*;

    fn check(stages: Vec<RawDocumentBuf>) -> std::result::Result<(), StageProblem> {
        let stages: Vec<DocumentBytes> = stages
            .into_iter()
            .map(|stage| DocumentBytes(stage.into_bytes()))
            .collect();
        match Pipeline::checked(&stages) {
            Ok(checked) => {
                assert_eq!(checked.array().into_iter().count(), stages.len());
                Ok(())
            }
            Err(Error::Stage(problem)) => Err(problem),
            Err(other) => panic!("{other}"),
        }
    }

    fn path(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn every_reading_stage_goes_through() {
        let mut sorted = READ_STAGES;
        sorted.sort_unstable();
        assert_eq!(sorted, READ_STAGES);
        for stage in READ_STAGES {
            let mut document = RawDocumentBuf::new();
            document.append(bson::raw::CString::try_from(stage).unwrap(), rawdoc! {});
            check(vec![document]).unwrap_or_else(|problem| panic!("{problem}"));
        }
        check(vec![]).unwrap();
    }

    #[test]
    fn writing_and_endless_stages_are_refused_wherever_they_stand() {
        for (stages, at) in [
            (vec![rawdoc! { "$out": "x" }], path(&["0"])),
            (
                vec![
                    rawdoc! { "$match": {} },
                    rawdoc! { "$merge": { "into": "x" } },
                ],
                path(&["1"]),
            ),
            (
                vec![rawdoc! { "$lookup": { "from": "a", "pipeline": [
                    { "$match": {} }, { "$out": "x" }
                ] } }],
                path(&["0", "$lookup", "pipeline", "1"]),
            ),
            (
                vec![rawdoc! { "$unionWith": { "coll": "a", "pipeline": [{ "$merge": "x" }] } }],
                path(&["0", "$unionWith", "pipeline", "0"]),
            ),
            (
                vec![rawdoc! { "$lookup": { "pipeline": [], "pipeline": [{ "$out": "x" }] } }],
                path(&["0", "$lookup", "pipeline", "0"]),
            ),
            (
                vec![rawdoc! { "$facet": { "a": [], "b": [{ "$out": "x" }] } }],
                path(&["0", "$facet", "b", "0"]),
            ),
            (
                vec![rawdoc! { "$rankFusion": { "input": { "pipelines": {
                    "a": [{ "$out": "x" }]
                } } } }],
                path(&["0", "$rankFusion", "input", "pipelines", "a", "0"]),
            ),
            (
                vec![rawdoc! { "$lookup": { "pipeline": [
                    { "$facet": { "deep": [{ "$unionWith": { "pipeline": [{ "$out": 1 }] } }] } }
                ] } }],
                path(&[
                    "0",
                    "$lookup",
                    "pipeline",
                    "0",
                    "$facet",
                    "deep",
                    "0",
                    "$unionWith",
                    "pipeline",
                    "0",
                ]),
            ),
        ] {
            let problem = check(stages).unwrap_err();
            assert!(
                matches!(problem.kind, StageProblemKind::Writes(_)),
                "{problem}"
            );
            assert_eq!(problem.path, at);
        }
        let endless = check(vec![rawdoc! { "$changeStream": {} }]).unwrap_err();
        assert_eq!(
            endless.kind,
            StageProblemKind::NeverEnds("$changeStream".into())
        );
    }

    #[test]
    fn a_stage_with_two_keys_or_none_is_refused() {
        for stage in [
            rawdoc! { "$match": {}, "$out": "x" },
            rawdoc! {},
            rawdoc! { "$facet": { "a": ["$out"] } },
            rawdoc! { "$lookup": { "pipeline": [{ "$match": {}, "$out": "x" }] } },
        ] {
            let problem = check(vec![stage]).unwrap_err();
            assert_eq!(problem.kind, StageProblemKind::NotOneKey);
        }
    }

    #[test]
    fn unknown_stages_are_refused_with_the_nearest_known() {
        let near = |stage: &str| {
            let mut document = RawDocumentBuf::new();
            document.append(bson::raw::CString::try_from(stage).unwrap(), 1);
            match check(vec![document]).unwrap_err().kind {
                StageProblemKind::Unknown { stage: said, near } => {
                    assert_eq!(said, stage);
                    near
                }
                other => panic!("{other:?}"),
            }
        };
        assert_eq!(near("$grop"), Some("$group"));
        assert_eq!(near("$Match"), Some("$match"));
        assert_eq!(near("$lokup"), Some("$lookup"));
        assert_eq!(near("group"), Some("$group"));
        assert_eq!(near("$currentOp"), None);
        assert_eq!(near("$listSessions"), None);
        assert_eq!(near(""), None);
    }

    #[test]
    fn a_collection_named_like_a_stage_is_no_stage() {
        check(vec![
            rawdoc! { "$lookup": { "from": "$out", "as": "$merge" } },
            rawdoc! { "$unionWith": "$out" },
            rawdoc! { "$match": { "$expr": { "$eq": ["$out", "$merge"] } } },
        ])
        .unwrap();
    }
}
