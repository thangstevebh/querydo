//! A read of documents in the History dialog: its line in the list, and its filter or its stages as
//! the viewer shows them.

use qd_core::DocumentOrder;
use qd_engine::DocumentTexts;
use qd_store::{
    BulkWrite, DocumentsAsked, DocumentsRead, DocumentsWrite, Entry, EntryKind, IndexWrite,
};
use rust_i18n::t;

use super::preview;

/// The read an entry is of; `None` for one of another kind, and for one this querydo cannot tell.
pub(super) fn read_of(entry: &Entry) -> Option<DocumentsRead> {
    match entry.kind {
        EntryKind::Documents => DocumentsRead::parse(entry.sql.as_deref()?),
        _ => None,
    }
}

/// The command an entry is of, when it is one that changed documents.
pub(super) fn write_of(entry: &Entry) -> Option<DocumentsWrite> {
    match entry.kind {
        EntryKind::DocumentsWrite => DocumentsWrite::parse(entry.sql.as_deref()?),
        _ => None,
    }
}

/// What a run over many documents was to do.
pub(super) fn bulk_of(entry: &Entry) -> Option<BulkWrite> {
    write_of(entry)?.bulk
}

/// The entry is of a command on an index, and the server was left building it or not.
pub(super) fn index_of(entry: &Entry) -> Option<IndexWrite> {
    write_of(entry)?.index
}

/// The entry is of a command that changed no document: on an index, or on the collection itself.
pub(super) fn counts_nothing(entry: &Entry) -> bool {
    write_of(entry).is_some_and(|write| write.index.is_some() || write.whole)
}

pub(super) fn is_pipeline(read: &DocumentsRead) -> bool {
    matches!(read.asked, DocumentsAsked::Pipeline { .. })
}

/// Nothing but a sort was asked for.
pub(super) fn has_no_filter(read: &DocumentsRead) -> bool {
    matches!(read.asked, DocumentsAsked::Filter { filter: None, .. })
}

/// `shop.orders · filter {…} · sort placed_at descending`, `shop.orders · $match, $group · to
/// stage 1`.
pub(super) fn line(read: &DocumentsRead, texts: Option<&DocumentTexts>) -> String {
    let typed = match &read.asked {
        DocumentsAsked::Filter { filter, .. } => filter
            .as_ref()
            .map(|filter| t!("history.filter", filter = preview(filter)).into()),
        DocumentsAsked::Pipeline { stages, .. } => names(stages, texts),
    };
    said(read, typed)
}

/// As [`line`], without what the viewer shows.
pub(super) fn detail(read: &DocumentsRead) -> String {
    said(read, None)
}

fn said(read: &DocumentsRead, typed: Option<String>) -> String {
    let how = match &read.asked {
        DocumentsAsked::Filter { order, .. } if order.is_empty() => None,
        DocumentsAsked::Filter { order, .. } => {
            let keys: Vec<String> = order.iter().map(key).collect();
            Some(t!("history.sort", keys = keys.join(", ")).into())
        }
        DocumentsAsked::Pipeline { up_to, .. } => {
            up_to.map(|stage| t!("history.to_stage", stage = stage).into())
        }
    };
    let parts = [Some(read.name.to_string()), typed, how];
    parts.into_iter().flatten().collect::<Vec<_>>().join(" · ")
}

fn key(by: &DocumentOrder) -> String {
    let key = qd_core::path_name(&by.path);
    match by.descending {
        true => t!("history.descending", key = key),
        false => t!("history.ascending", key = key),
    }
    .into()
}

/// The stages by name, as far as the text can be read; what was run always can.
fn names(stages: &str, texts: Option<&DocumentTexts>) -> Option<String> {
    let read = texts?.read_pipeline(stages);
    let names = read.stages.iter().map(|stage| stage.name.as_str());
    let more = (read.stages.len() < read.places.len()).then_some("…");
    let names: Vec<&str> = names.chain(more).collect();
    (!names.is_empty()).then(|| names.join(", "))
}

/// What the viewer shows and Copy copies: the filter laid out, or the stages as they were typed.
pub(super) fn text_of(read: DocumentsRead, texts: Option<&DocumentTexts>) -> Option<String> {
    match read.asked {
        DocumentsAsked::Filter { filter, .. } => {
            let filter = filter?;
            let laid = texts.and_then(|texts| texts.lay_out(&filter, true));
            Some(laid.map_or(filter, |laid| laid.text))
        }
        DocumentsAsked::Pipeline { stages, .. } => Some(stages),
    }
}

#[cfg(test)]
mod tests {
    use qd_core::CollectionName;

    use super::*;

    fn read(asked: DocumentsAsked) -> DocumentsRead {
        DocumentsRead {
            name: CollectionName::new("shop", "orders"),
            asked,
        }
    }

    fn by(path: &[&str], descending: bool) -> DocumentOrder {
        DocumentOrder {
            path: path.iter().map(|key| (*key).to_owned()).collect(),
            descending,
        }
    }

    #[test]
    fn a_line_says_the_filter_and_every_key_of_the_sort() {
        let filter = read(DocumentsAsked::Filter {
            filter: Some("{ region: 'eu' }".into()),
            order: vec![by(&["address", "city"], false), by(&["placed_at"], true)],
        });
        assert_eq!(
            line(&filter, None),
            "shop.orders · filter { region: 'eu' } · \
             sort address.city ascending, placed_at descending"
        );
        assert_eq!(
            detail(&filter),
            "shop.orders · sort address.city ascending, placed_at descending"
        );
        let alone = read(DocumentsAsked::Filter {
            filter: None,
            order: vec![by(&["total"], false)],
        });
        assert_eq!(line(&alone, None), "shop.orders · sort total ascending");
        assert_eq!(text_of(alone, None), None);
    }

    #[test]
    fn a_line_of_a_pipeline_says_how_far_it_ran() {
        let pipeline = |up_to| {
            read(DocumentsAsked::Pipeline {
                stages: "[{ $match: {} }]".into(),
                up_to,
            })
        };
        assert_eq!(detail(&pipeline(Some(1))), "shop.orders · to stage 1");
        assert_eq!(detail(&pipeline(None)), "shop.orders");
        assert_eq!(
            text_of(pipeline(Some(1)), None).as_deref(),
            Some("[{ $match: {} }]")
        );
    }
}
