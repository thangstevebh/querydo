//! `find_objects` and `describe_objects` of a database of collections: the names, the vectors and
//! the payload indexes. No request here reads a point.

use qd_core::{CollectionInfo, Error, VectorInfo};
use qd_engine::PointsHandle;

use crate::objects::Pieces;
use crate::text::{MAX_ANSWER_CHARS, chars, count, nearest, one_line};
use crate::tools::Answer;

pub async fn find(
    handle: &PointsHandle,
    product: &str,
    schema: Option<&str>,
    name: Option<&str>,
) -> Result<Answer, Error> {
    if schema.is_some() {
        return Ok(Answer::error(format!(
            "{product} has collections and no schemas: leave `schema` out"
        )));
    }
    let all = handle.collections().await?;
    let part = name.unwrap_or("").to_lowercase();
    let found: Vec<String> = all
        .iter()
        .filter(|collection| collection.to_lowercase().contains(&part))
        .map(|collection| one_line(collection))
        .collect();
    if found.is_empty() {
        return Ok(Answer::ok(match name {
            Some(name) if !all.is_empty() => format!(
                "no collection has {:?} in its name{}",
                one_line(name),
                hint(name, &all)
            ),
            _ => "there are no collections".to_owned(),
        }));
    }
    let list = format!("collections:\n{}", found.join("\n"));
    if chars(&list) > MAX_ANSWER_CHARS {
        return Ok(Answer::ok(format!(
            "{} collections; too many to list. Give a part of the name.",
            count(found.len())
        )));
    }
    Ok(Answer::ok(list))
}

/// A collection's name is plain text, never in quotes.
pub async fn describe(handle: &PointsHandle, names: &[String]) -> Result<Answer, Error> {
    let all = handle.collections().await?;
    let mut pieces = Pieces::new(names);
    for name in names {
        let piece = if all.contains(name) {
            match handle.collection(name).await {
                Ok(info) => {
                    pieces.found();
                    described(&info)
                }
                Err(Error::Database(error)) => format!(
                    "collection {}: cannot be read: {}",
                    one_line(name),
                    one_line(&error.to_string())
                ),
                Err(error) => return Err(error),
            }
        } else {
            format!("no collection `{}`{}", one_line(name), hint(name, &all))
        };
        if !pieces.push(&piece) {
            break;
        }
    }
    Ok(pieces.answer())
}

fn hint(wanted: &str, all: &[String]) -> String {
    let near = nearest(wanted, all.iter().map(|name| (name.as_str(), ())));
    if near.is_empty() {
        return "; find_objects lists them".to_owned();
    }
    let near: Vec<String> = near.iter().map(|(name, ())| one_line(name)).collect();
    format!("; the nearest: {}", near.join(", "))
}

fn described(info: &CollectionInfo) -> String {
    let mut lines = vec![format!("collection {}", one_line(&info.name))];
    if let Some(points) = info.points {
        lines.push(format!("  about {points} points"));
    }
    if let Some(most) = info.max_limit {
        lines.push(format!("  at most {most} points per request"));
    }
    lines.extend(info.vectors.iter().map(vector));
    lines.extend(info.indexes.iter().map(|index| {
        format!(
            "  payload index {} ({})",
            one_line(&index.key),
            one_line(index.kind.name())
        )
    }));
    lines.push(
        "  Payload keys without an index are not listed: finding them needs reading points, which \
         querydo does not do for agents."
            .to_owned(),
    );
    lines.join("\n")
}

fn vector(vector: &VectorInfo) -> String {
    let name = match &vector.name {
        Some(name) => one_line(name),
        None => "(no name)".to_owned(),
    };
    let mut line = if vector.sparse {
        format!("  sparse vector {name}")
    } else {
        format!("  vector {name}")
    };
    if let Some(size) = vector.size {
        line.push_str(&format!(", {size} dimensions"));
    }
    if let Some(distance) = &vector.distance {
        line.push_str(&format!(", {}", one_line(distance)));
    }
    if vector.multi {
        line.push_str(", several per point");
    }
    line
}
