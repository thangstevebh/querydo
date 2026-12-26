//! The tools on a database of documents. Some documents are read, on this computer and only for
//! the names of their keys: no value of one is in an answer, and none is in an error, where the
//! server may quote one.

use std::collections::HashMap;
use std::time::Duration;

use qd_core::{
    CollectionKind, CollectionName, DocumentCollection, DocumentIndex, DocumentOrder,
    DocumentQuery, DocumentRead, Error, KeyOrder, SeenKey, SeenKeys, StageProblemKind, TextProblem,
    TextProblemKind,
};
use qd_engine::DocumentsHandle;
use serde_json::Value;
use tokio::time::Instant;

use crate::check::{NOT_RIGHT, lost};
use crate::objects::{MAX_DEFINITION_CHARS, Pieces, counted};
use crate::text::{MAX_ANSWER_CHARS, chars, nearest, one_line, one_line_of};
use crate::tools::{Answer, Outcome};

/// How many documents are read for their keys, at each end of a collection.
const LOOKED_AT: u64 = 100;
/// The longest look at one collection: a view may have to read everything before its first
/// document.
const LOOK: Duration = Duration::from_secs(5);
/// The longest all looks of one call take together: clients give up on a call after a minute.
const LOOKS: Duration = Duration::from_secs(15);
const ID: &str = "_id";
/// In place of the names that look like data.
const ANY_KEY: &str = "<key>";

#[derive(Clone)]
pub struct Documents {
    pub handle: DocumentsHandle,
    /// Where a collection is looked for when its name says no database.
    pub default: Option<String>,
    /// The databases the server keeps for itself.
    pub own: &'static [&'static str],
}

/// What the server lists, read once for one call.
struct Lists<'a> {
    on: &'a Documents,
    read: HashMap<String, Vec<DocumentCollection>>,
}

impl<'a> Lists<'a> {
    fn new(on: &'a Documents) -> Self {
        Self {
            on,
            read: HashMap::new(),
        }
    }

    /// Those with data of the user. The one of the connection may be missing in the server's own
    /// list, for a user with few rights.
    async fn databases(&self) -> Result<Vec<String>, Error> {
        let mut all = self.on.handle.databases().await?;
        all.retain(|name| !self.on.own.contains(&name.as_str()));
        if let Some(default) = &self.on.default
            && !all.contains(default)
        {
            all.push(default.clone());
            all.sort();
        }
        Ok(all)
    }

    async fn of(&mut self, database: &str) -> Result<&[DocumentCollection], Error> {
        if !self.read.contains_key(database) {
            let all = self.on.handle.collections(database).await?;
            self.read.insert(database.to_owned(), all);
        }
        Ok(&self.read[database])
    }

    /// `shop.orders`, or `orders` in the database of the connection. The first dot ends the
    /// database, whose name can have none; the name of a collection can.
    async fn find(
        &mut self,
        wanted: &str,
    ) -> Result<Option<(CollectionName, DocumentCollection)>, Error> {
        let default = self.on.default.clone();
        let whole = default.map(|database| (database, wanted.to_owned()));
        let split = wanted.split_once('.');
        let split = split.map(|(database, name)| (database.to_owned(), name.to_owned()));
        for (database, name) in split.into_iter().chain(whole) {
            if database.is_empty() || name.is_empty() {
                continue;
            }
            let found = self.of(&database).await?.iter();
            let mut found = found.filter(|collection| collection.name == name);
            if let Some(collection) = found.next() {
                let collection = collection.clone();
                return Ok(Some((CollectionName::new(database, name), collection)));
            }
        }
        Ok(None)
    }

    /// `no collection …`, with the names most like the one asked for.
    async fn missing(&mut self, wanted: &str) -> Result<String, Error> {
        let database = wanted.split_once('.').map(|(database, _)| database);
        let known = database.and_then(|database| self.read.get(database));
        let databases = match database {
            Some(database) if known.is_some_and(|all| !all.is_empty()) => vec![database.to_owned()],
            _ => self.databases().await?,
        };
        let mut names = Vec::new();
        for database in &databases {
            match self.of(database).await {
                Ok(all) => names.extend(all.iter().map(|one| full(database, &one.name))),
                Err(error) if is_lost(&error) => return Err(error),
                Err(_) => {}
            }
        }
        // Without a database in the name asked for, theirs would make every name a far one.
        let compared = names.iter().map(|full| match database {
            Some(_) => (full.as_str(), full),
            None => (full.split_once('.').map_or("", |(_, name)| name), full),
        });
        let near = nearest(wanted, compared);
        let near: Vec<String> = near.iter().map(|(_, full)| one_line(full)).collect();
        Ok(format!(
            "no collection `{}`{}",
            one_line(wanted),
            suggested(&near)
        ))
    }
}

fn full(database: &str, collection: &str) -> String {
    format!("{database}.{collection}")
}

fn suggested(near: &[String]) -> String {
    match near {
        [] => "; find_objects lists them".to_owned(),
        near => format!("; the nearest: {}", near.join(", ")),
    }
}

/// Nothing more can be asked in this call.
fn is_lost(error: &Error) -> bool {
    matches!(error, Error::ConnectionLost { .. })
}

/// A name of a database or a collection is plain text, never in quotes.
pub async fn find(
    on: &Documents,
    database: Option<&str>,
    name: Option<&str>,
) -> Result<Answer, Error> {
    let mut lists = Lists::new(on);
    let databases = match database {
        Some(database) => vec![database.to_owned()],
        None => lists.databases().await?,
    };
    let part = name.map(str::to_lowercase);
    let is_wanted = |database: &str, name: &str| {
        part.as_ref().is_none_or(|part| {
            name.to_lowercase().contains(part)
                || (part.contains('.') && full(database, name).to_lowercase().contains(part))
        })
    };
    let mut groups = Vec::new();
    let mut any = false;
    for database in &databases {
        let heading = format!("database {}", one_line(database));
        let all = match lists.of(database).await {
            Ok(all) => all,
            Err(error) if is_lost(&error) => return Err(error),
            Err(error) => {
                let why = one_line(&error.to_string());
                groups.push((heading, 0, vec![format!("(cannot be listed: {why})")]));
                continue;
            }
        };
        any |= !all.is_empty();
        let wanted = all.iter().filter(|one| is_wanted(database, &one.name));
        let lines: Vec<String> = wanted.map(listed).collect();
        if !lines.is_empty() {
            groups.push((heading, lines.len(), lines));
        }
    }
    if groups.is_empty() {
        // The server lists nothing for a database that is not there, and says no more.
        if let Some(database) = database.filter(|_| !any) {
            let all = lists.databases().await?;
            if !all.iter().any(|one| one == database) {
                let near = nearest(database, all.iter().map(|one| (one.as_str(), ())));
                let near: Vec<String> = near.iter().map(|(one, ())| one_line(one)).collect();
                return Ok(Answer::error(format!(
                    "no database `{}`{}",
                    one_line(database),
                    suggested(&near)
                )));
            }
        }
        return Ok(Answer::ok(match name.filter(|_| any) {
            Some(name) => {
                let near = lists.missing(name).await?;
                let near = near.split_once("; ").map_or("", |(_, near)| near);
                format!("no collection has {:?} in its name; {near}", one_line(name))
            }
            None => "there are no collections".to_owned(),
        }));
    }
    let text = groups
        .iter()
        .map(|(heading, _, lines)| format!("{heading}:\n{}", lines.join("\n")))
        .collect::<Vec<_>>()
        .join("\n");
    Ok(Answer::ok(if chars(&text) <= MAX_ANSWER_CHARS {
        text
    } else {
        counted(&groups, "collections", "database")
    }))
}

fn listed(collection: &DocumentCollection) -> String {
    let note = match collection.kind {
        CollectionKind::Collection => "",
        CollectionKind::View { .. } => " (view)",
        CollectionKind::TimeSeries => " (time series)",
    };
    format!("{}{note}", one_line(&collection.name))
}

pub async fn describe(on: &Documents, wanted: &[String]) -> Result<Answer, Error> {
    let mut lists = Lists::new(on);
    let mut pieces = Pieces::new(wanted);
    let until = Instant::now() + LOOKS;
    for one in wanted {
        let one = one.trim();
        let piece = match lists.find(one).await {
            Ok(Some((name, collection))) => {
                pieces.found();
                described(on, &name, &collection, until, pieces.room()).await?
            }
            Ok(None) => lists.missing(one).await?,
            Err(error) if is_lost(&error) => return Err(error),
            Err(error) => format!(
                "{}: cannot be read: {}",
                one_line(one),
                one_line(&error.to_string())
            ),
        };
        if !pieces.push(&piece) {
            break;
        }
    }
    Ok(pieces.answer())
}

/// In `room` characters: the keys come last, and of them as many as fit.
async fn described(
    on: &Documents,
    name: &CollectionName,
    collection: &DocumentCollection,
    until: Instant,
    room: usize,
) -> Result<String, Error> {
    let texts = on.handle.texts();
    let mut lines = Vec::new();
    let shown = one_line(&name.to_string());
    match &collection.kind {
        CollectionKind::Collection => lines.push(format!("collection {shown}")),
        CollectionKind::TimeSeries => lines.push(format!("time series {shown}")),
        CollectionKind::View { on } => {
            let on = on.as_deref().map(|on| full(&name.database, on));
            let on = on.map(|on| format!(" on {}", one_line(&on)));
            lines.push(format!("view {shown}{}", on.unwrap_or_default()));
        }
    }
    if collection.kind == CollectionKind::Collection {
        match on.handle.about(name).await {
            Ok(documents) => lines.push(format!("  about {documents} documents")),
            Err(error) if is_lost(&error) => return Err(error),
            Err(_) => {}
        }
    }
    if collection.capped {
        lines.push("  capped: the oldest documents go when it is full".to_owned());
    }
    lines.extend(options(&texts.json(&collection.raw)));
    let mut from_both_ends = false;
    if let CollectionKind::View { .. } = collection.kind {
        lines.push(match texts.definition(collection) {
            Some(stages) => format!("  pipeline {}", one_line_of(&stages, MAX_DEFINITION_CHARS)),
            None => "  its pipeline may not be seen by this user".to_owned(),
        });
    } else {
        match on.handle.indexes(name).await {
            Ok(indexes) => {
                from_both_ends = collection.kind == CollectionKind::Collection
                    && indexes.iter().any(is_of_the_id);
                let line = |index| index_line(index, &texts.index_options(index));
                lines.extend(indexes.iter().map(line));
            }
            Err(error) if is_lost(&error) => return Err(error),
            Err(error) => lines.push(format!(
                "  indexes cannot be read: {}",
                one_line(&error.to_string())
            )),
        }
    }
    let used: usize = lines.iter().map(|line| chars(line) + 1).sum();
    let room = room.saturating_sub(used);
    lines.extend(keys(on, name, from_both_ends, until, room).await?);
    Ok(lines.join("\n"))
}

/// What a collection was made with that a document in it, or a query of it, has to obey.
fn options(json: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let entry: Value = serde_json::from_str(json).unwrap_or_default();
    let options = &entry["options"];
    let series = &options["timeseries"];
    let field = |key: &str, word: &str| {
        let field = series[key].as_str()?;
        Some(format!("{word} field {}", one_line(field)))
    };
    let fields = [field("timeField", "time"), field("metaField", "meta")];
    let fields: Vec<String> = fields.into_iter().flatten().collect();
    if !fields.is_empty() {
        lines.push(format!("  {}", fields.join(", ")));
    }
    if let Some(validator) = options.get("validator") {
        let only_warns = match options["validationAction"].as_str() {
            Some("warn") => " (documents that break it are written all the same)",
            _ => "",
        };
        let validator = one_line_of(&validator.to_string(), MAX_DEFINITION_CHARS);
        lines.push(format!("  validator{only_warns} {validator}"));
    }
    lines
}

/// Reading the collection from its end needs it: without, the server would sort every document.
fn is_of_the_id(index: &DocumentIndex) -> bool {
    matches!(&index.keys[..], [key] if key.path == ID && !matches!(key.order, KeyOrder::Special(_)))
}

fn index_line(index: &DocumentIndex, options: &str) -> String {
    let keys: Vec<String> = index
        .keys
        .iter()
        .map(|key| {
            let path = one_line(&key.path);
            match &key.order {
                KeyOrder::Ascending => path,
                KeyOrder::Descending => format!("{path} desc"),
                KeyOrder::Special(kind) => format!("{path} {}", one_line(kind)),
            }
        })
        .collect();
    let unique = if index.unique { "unique " } else { "" };
    let name = one_line(&index.name);
    let mut line = format!("  {unique}index {name} ({})", keys.join(", "));
    if !options.is_empty() {
        line.push_str(&format!(" {}", one_line(options)));
    }
    line
}

async fn keys(
    on: &Documents,
    name: &CollectionName,
    from_both_ends: bool,
    until: Instant,
    room: usize,
) -> Result<Vec<String>, Error> {
    let end = |order| DocumentQuery {
        read: DocumentRead::Find {
            filter: None,
            order,
        },
        limit: Some(LOOKED_AT),
    };
    let by_id = |descending| {
        end(vec![DocumentOrder {
            path: vec![ID.to_owned()],
            descending,
        }])
    };
    let reads = if from_both_ends {
        vec![by_id(false), by_id(true)]
    } else {
        vec![end(Vec::new())]
    };
    let left = until.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Ok(vec![
            "  keys: not read, because the call took too long already. Ask for this one alone."
                .to_owned(),
        ]);
    }
    let seen = on.handle.seen_keys(name, reads, left.min(LOOK)).await;
    Ok(match seen {
        Ok(seen) => key_lines(&seen, from_both_ends, room),
        Err(error) if is_lost(&error) => return Err(error),
        // The server quotes the value it could not work with.
        Err(Error::Database(error)) => vec![format!(
            "  keys cannot be read: the server refused{}",
            error
                .code
                .map(|code| format!(" ({})", one_line(&code)))
                .unwrap_or_default()
        )],
        Err(Error::TimedOut { .. }) => vec![format!(
            "  keys: not read, because the first {LOOKED_AT} documents took too long to come"
        )],
        Err(error) => vec![format!(
            "  keys cannot be read: {}",
            one_line(&error.to_string())
        )],
    })
}

fn key_lines(seen: &SeenKeys, from_both_ends: bool, room: usize) -> Vec<String> {
    /// For the lines around those of the keys.
    const AROUND: usize = 400;
    let documents = seen.documents;
    if documents == 0 {
        return vec!["  no documents, so no keys are known".to_owned()];
    }
    let mut all = Vec::new();
    write_keys(&seen.keys, "", documents, &mut all);
    let which = match (documents as u64, from_both_ends) {
        (looked_at, true) if looked_at == 2 * LOOKED_AT => {
            format!(", the first {LOOKED_AT} and the last {LOOKED_AT} by {ID}")
        }
        (LOOKED_AT, false) => ", the first ones".to_owned(),
        _ => String::new(),
    };
    let share = if all.iter().any(|line| line.partly) {
        format!("; n/{documents} is how many have a key that not all have")
    } else {
        String::new()
    };
    let mut lines = vec![format!(
        "  keys seen in {documents} document{}{which}{share}:",
        if documents == 1 { "" } else { "s" }
    )];
    let mut left = room.saturating_sub(AROUND);
    let count = all.len();
    let mut hides = false;
    for (at, line) in all.into_iter().enumerate() {
        let size = chars(&line.text) + 1;
        if size > left {
            lines.push(format!("    and {} more keys", count - at));
            break;
        }
        left -= size;
        hides |= line.hides;
        lines.push(line.text);
    }
    if hides {
        lines.push(format!(
            "    {ANY_KEY} stands for names that look like data, such as an email or a code: \
             querydo does not show them"
        ));
    }
    lines
}

struct KeyLine {
    text: String,
    /// Not every document has the key.
    partly: bool,
    /// It has [`ANY_KEY`] for a name.
    hides: bool,
}

fn write_keys(keys: &[SeenKey], outer: &str, documents: usize, out: &mut Vec<KeyLine>) {
    for key in keys {
        let name = key.name.as_deref().map(one_line);
        let path = format!("{outer}{}", name.as_deref().unwrap_or(ANY_KEY));
        let partly = key.documents.filter(|have_it| *have_it < documents);
        let share = partly.map(|have_it| format!(", {have_it}/{documents}"));
        out.push(KeyLine {
            text: format!("    {path}: {}{}", kinds(key), share.unwrap_or_default()),
            partly: partly.is_some(),
            hides: key.name.is_none(),
        });
        write_keys(&key.inside, &format!("{path}."), documents, out);
    }
}

/// `string or null`, `array of object`.
fn kinds(key: &SeenKey) -> String {
    const ARRAY: &str = "array";
    let others = key.kinds.iter().filter(|kind| **kind != ARRAY);
    let mut kinds: Vec<String> = others.map(|kind| (*kind).to_owned()).collect();
    if key.kinds.contains(&ARRAY) {
        kinds.push(if key.items.is_empty() {
            ARRAY.to_owned()
        } else {
            format!("{ARRAY} of {}", key.items.join(" or "))
        });
    }
    kinds.join(" or ")
}

/// The server reads the query and finds what it cannot run. It does so without the documents: an
/// error about one of them would tell the agent what it holds.
pub async fn check(on: &Documents, collection: Option<&str>, text: &str) -> Result<Answer, Error> {
    let texts = on.handle.texts();
    let Some(wanted) = collection else {
        return Ok(Answer::error(
            "`collection` is missing: a filter or a pipeline does not say what it reads. Give \
             database.collection, as find_objects lists it.",
        ));
    };
    let read = match first_sign(text) {
        None => return Ok(Answer::error("there is no filter or pipeline to check")),
        Some('{') => texts.read_filter(text).map(|filter| DocumentRead::Find {
            filter,
            order: Vec::new(),
        }),
        Some('[') => {
            let read = texts.read_pipeline(text);
            let stages = read.stages.into_iter().map(|stage| stage.stage).collect();
            read.problem.map_or(Ok(DocumentRead::Pipeline(stages)), Err)
        }
        Some(_) => {
            return Ok(Answer::error(format!(
                "give a filter `{{…}}` or a pipeline `[…]` as {} takes it, without the call \
                 around it, and the collection in `collection`",
                texts.notation()
            )));
        }
    };
    let read = match read {
        Ok(read) => read,
        Err(problem) => return Ok(unread(text, &problem)),
    };
    let mut lists = Lists::new(on);
    let (name, collection) = match lists.find(wanted).await {
        Ok(Some(found)) => found,
        Ok(None) => return Ok(Answer::error(lists.missing(wanted).await?)),
        Err(error) if is_lost(&error) => return Ok(lost("")),
        Err(error) => {
            return Ok(not_checked(&one_line(&error.to_string())));
        }
    };
    // A view brings stages of its own, which may fail on a document.
    let is_view = matches!(collection.kind, CollectionKind::View { .. });
    let search = texts.searched(&read).filter(|_| !is_view);
    match on.handle.check(&name.database, read).await {
        Ok(()) => {}
        Err(error) if is_lost(&error) => return Ok(lost("")),
        Err(error) => {
            return Ok(match (texts.refused(&error), &error) {
                (Some(_), Error::Database(error)) => {
                    let code = error.code.as_deref();
                    let code = code.map(|code| format!(" ({})", one_line(code)));
                    let message = one_line(&error.message);
                    Answer::ok(format!("Error: {message}{}", code.unwrap_or_default()))
                }
                _ => not_checked(&one_line(&error.to_string())),
            });
        }
    }
    let product = &on.handle.server().product;
    let mut text = format!(
        "The server found no error. Nothing was run, so this does not say whether the result is \
         what you want.\n{product} does not report a key or a collection that does not exist: \
         compare every name with describe_objects."
    );
    // An error of this one is not told either: it would be about the documents.
    if let Some(search) = search
        && let Ok(plan) = on.handle.plan(&name, search).await
        && plan.reads_all
    {
        text.push_str(
            "\nIt would read every document of the collection, because no index helps its filter.",
        );
    }
    Ok(Answer::ok(text))
}

fn not_checked(why: &str) -> Answer {
    Answer {
        text: format!("NOT CHECKED: {why}. {NOT_RIGHT}"),
        outcome: Outcome::NotChecked,
    }
}

/// What querydo does not send. A stage it does not send may be right all the same.
fn unread(text: &str, problem: &TextProblem) -> Answer {
    let (line, column) = problem.place(text);
    let may_be_right = matches!(
        &problem.kind,
        TextProblemKind::Stage(
            StageProblemKind::Writes(_)
                | StageProblemKind::NeverEnds(_)
                | StageProblemKind::Unknown { near: None, .. }
        )
    );
    let said = one_line(&problem.to_string());
    if may_be_right {
        return not_checked(&format!("line {line}, column {column}: {said}"));
    }
    Answer::ok(format!("Line {line}, column {column}: error: {said}"))
}

/// The first character that is not white space nor in a comment.
fn first_sign(text: &str) -> Option<char> {
    let mut rest = text.trim_start();
    loop {
        rest = if let Some(comment) = rest.strip_prefix("//") {
            comment.split_once('\n').map_or("", |(_, rest)| rest)
        } else if let Some(comment) = rest.strip_prefix("/*") {
            comment.split_once("*/").map_or("", |(_, rest)| rest)
        } else {
            return rest.chars().next();
        }
        .trim_start();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_comment_does_not_hide_what_the_text_is() {
        assert_eq!(first_sign(" // [\n /* { */ [{}]"), Some('['));
        assert_eq!(first_sign("{a: 1}"), Some('{'));
        assert_eq!(first_sign("db.orders.find({})"), Some('d'));
        for nothing in ["", " \n", "// [", "/* {"] {
            assert_eq!(first_sign(nothing), None, "{nothing}");
        }
    }

    fn key(name: Option<&str>, kinds: &[&'static str], documents: Option<usize>) -> SeenKey {
        SeenKey {
            name: name.map(str::to_owned),
            kinds: kinds.to_vec(),
            documents,
            ..SeenKey::default()
        }
    }

    #[test]
    fn keys_that_do_not_fit_are_counted() {
        let keys = (0..500).map(|n| key(Some(&format!("key_{n}")), &["int"], Some(3)));
        let seen = SeenKeys {
            documents: 3,
            keys: keys.collect(),
        };
        let all = key_lines(&seen, true, usize::MAX);
        assert_eq!(all.len(), 501);
        assert_eq!(all[0], "  keys seen in 3 documents:");
        let some = key_lines(&seen, true, 1_000);
        assert_eq!(some.last().unwrap(), "    and 462 more keys");
        assert!(some.iter().map(|line| chars(line) + 1).sum::<usize>() <= 1_000);
    }

    #[test]
    fn a_name_cannot_pass_for_another_line() {
        let seen = SeenKeys {
            documents: 1,
            keys: vec![key(Some("a\ncollection b.c"), &["int"], Some(1))],
        };
        let lines = key_lines(&seen, false, usize::MAX);
        assert_eq!(lines[1], "    a collection b.c: int");
    }
}
