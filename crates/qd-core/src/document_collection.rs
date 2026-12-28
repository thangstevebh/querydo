//! Making and dropping a collection of documents.

use crate::{CollectionId, CollectionKind, DocumentCollection};

/// A collection or a view, as one look at the server found it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectionFound {
    pub collection: DocumentCollection,
    /// Of nothing for a view, which has none.
    pub id: CollectionId,
}

impl CollectionFound {
    /// Whether `now` is this one, and not another that has its name by now. A view is known by
    /// what the server says of it.
    pub fn is_still(&self, now: &Self) -> bool {
        let (then, there) = (&self.collection, &now.collection);
        if then.name != there.name || then.kind != there.kind {
            return false;
        }
        match (self.id.0, now.id.0) {
            (Some(then), Some(now)) => then == now,
            _ => !matches!(then.kind, CollectionKind::View { .. }) || then.raw == there.raw,
        }
    }
}

/// What a collection is to the rest of its database.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectionUse {
    pub found: CollectionFound,
    /// `None` when this user may not see what the views read.
    pub views: Option<ViewsOn>,
    /// The database has nothing else, and is gone without it. `false` when this user may not see
    /// all of it.
    pub last: bool,
    /// A view of a collection that is not there: it shows nothing with or without a drop. `false`
    /// when this user may not see what it reads.
    pub on_nothing: bool,
}

/// The views that read a collection, sorted by name. The database keeps them without it, and says
/// nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ViewsOn {
    /// They show its documents, themselves or through another view, and are empty without them.
    pub emptied: Vec<String>,
    /// They show something else too.
    pub reading: Vec<String>,
}

/// Why the server did not make or drop a collection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CollectionRefusal {
    /// Another one has its name by now, or none.
    Replaced,
    /// The name of a new one is taken.
    Taken,
    /// Another program holds it for longer than the server was to wait.
    Busy,
    /// This user may not.
    NotAllowed,
    /// In the server's words, without a full stop.
    Other(String),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::DocumentBytes;

    fn found(kind: CollectionKind, id: Option<u8>, raw: &str) -> CollectionFound {
        CollectionFound {
            collection: DocumentCollection {
                name: "orders".into(),
                kind,
                capped: false,
                raw: DocumentBytes(raw.into()),
            },
            id: CollectionId(id.map(|id| [id; 16])),
        }
    }

    #[test]
    fn one_of_the_same_name_is_another() {
        let on = |on: &str| CollectionKind::View {
            on: Some(on.into()),
        };
        let plain = || CollectionKind::Collection;
        let reviewed = found(plain(), Some(1), "first");
        // It has more options than before, and is the same.
        assert!(reviewed.is_still(&found(plain(), Some(1), "second")));
        assert!(!reviewed.is_still(&found(plain(), Some(2), "first")));
        assert!(!reviewed.is_still(&found(on("sales"), None, "first")));
        // A user who may see the names only.
        assert!(found(plain(), None, "first").is_still(&found(plain(), None, "first")));

        let view = found(on("sales"), None, "paid");
        assert!(view.is_still(&found(on("sales"), None, "paid")));
        assert!(!view.is_still(&found(on("sales"), None, "open")));
        assert!(!view.is_still(&found(on("orders"), None, "paid")));
        assert!(!view.is_still(&found(plain(), Some(1), "paid")));
    }
}
