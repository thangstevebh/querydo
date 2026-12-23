//! The rows picked in the tree: one of any kind, or two and more connections, picked with `⌘` and
//! `⇧`.

use qd_store::ConnectionId;

use crate::tree::NodeKey;

#[derive(Clone, Debug, Default)]
pub struct Picked {
    /// The row picked; the last connection of a group.
    lead: Option<NodeKey>,
    /// Two connections or more, else empty.
    group: Vec<ConnectionId>,
    /// Where `⇧` counts from.
    anchor: Option<ConnectionId>,
}

impl Picked {
    pub fn lead(&self) -> Option<&NodeKey> {
        self.lead.as_ref()
    }

    /// The row picked, when it is the only one: what acts on one row does nothing on a group.
    pub fn only(&self) -> Option<&NodeKey> {
        self.lead.as_ref().filter(|_| self.group.is_empty())
    }

    pub fn group(&self) -> &[ConnectionId] {
        &self.group
    }

    pub fn holds(&self, key: &NodeKey) -> bool {
        match key {
            NodeKey::Connection(id) if !self.group.is_empty() => self.group.contains(id),
            key => self.only() == Some(key),
        }
    }

    /// `key` alone, or no row.
    pub fn set(&mut self, key: Option<NodeKey>) {
        self.anchor = match &key {
            Some(NodeKey::Connection(id)) => Some(*id),
            _ => None,
        };
        self.lead = key;
        self.group.clear();
    }

    /// Every connection among `keys`, or the first key when it is not one.
    pub fn set_all(&mut self, keys: &[NodeKey]) {
        match keys.first() {
            Some(NodeKey::Connection(_)) => {
                self.set_connections(keys.iter().filter_map(connection_of).collect())
            }
            first => self.set(first.cloned()),
        }
    }

    fn set_connections(&mut self, ids: Vec<ConnectionId>) {
        self.set(ids.last().copied().map(NodeKey::Connection));
        if ids.len() > 1 {
            self.group = ids;
        }
    }

    fn connections(&self) -> Vec<ConnectionId> {
        if self.group.is_empty() {
            self.lead.iter().filter_map(connection_of).collect()
        } else {
            self.group.clone()
        }
    }

    /// `⌘` and a press: adds the connection, or takes it out.
    pub fn toggle(&mut self, id: ConnectionId) {
        let mut ids = self.connections();
        match ids.iter().position(|picked| *picked == id) {
            Some(at) => {
                ids.remove(at);
            }
            None => ids.push(id),
        }
        self.set_connections(ids);
    }

    /// `⇧` and a press: the connections from the one picked first to this one, among those
    /// `shown`, from the top down.
    pub fn extend(&mut self, id: ConnectionId, shown: &[ConnectionId]) {
        let place = |id| shown.iter().position(|shown| *shown == id);
        let anchor = self.anchor;
        let (Some(from), Some(to)) = (anchor.and_then(place), place(id)) else {
            return self.set(Some(NodeKey::Connection(id)));
        };
        let mut ids = shown[from.min(to)..=from.max(to)].to_vec();
        if to < from {
            ids.reverse();
        }
        self.set_connections(ids);
        self.anchor = anchor;
    }

    /// A group holds only connections whose rows show, so what moves is what is seen.
    pub fn keep(&mut self, shown: impl Fn(ConnectionId) -> bool) {
        if self.group.iter().all(|id| shown(*id)) {
            return;
        }
        let anchor = self.anchor.filter(|id| shown(*id));
        let ids: Vec<_> = self.group.iter().copied().filter(|id| shown(*id)).collect();
        if ids.is_empty() {
            self.group.clear();
            return;
        }
        self.set_connections(ids);
        self.anchor = anchor.or(self.anchor);
    }
}

fn connection_of(key: &NodeKey) -> Option<ConnectionId> {
    match key {
        NodeKey::Connection(id) => Some(*id),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use qd_store::FolderId;

    use super::*;

    fn ids(count: usize) -> Vec<ConnectionId> {
        (0..count).map(|_| ConnectionId::new()).collect()
    }

    fn picked(ids: &[ConnectionId]) -> Picked {
        let keys: Vec<_> = ids.iter().copied().map(NodeKey::Connection).collect();
        let mut picked = Picked::default();
        picked.set_all(&keys);
        picked
    }

    #[test]
    fn toggling_adds_and_takes_out() {
        let all = ids(3);
        let [a, b, c] = [all[0], all[1], all[2]];
        let mut picked = picked(&[a]);
        assert!(picked.group().is_empty(), "one row is not a group");
        assert_eq!(picked.only(), Some(&NodeKey::Connection(a)));
        picked.toggle(c);
        picked.toggle(b);
        assert_eq!(picked.group(), [a, c, b]);
        assert_eq!(picked.only(), None);
        assert_eq!(picked.lead(), Some(&NodeKey::Connection(b)));
        assert!(
            [a, b, c]
                .map(NodeKey::Connection)
                .iter()
                .all(|key| picked.holds(key))
        );
        picked.toggle(c);
        assert!(!picked.holds(&NodeKey::Connection(c)));
        picked.toggle(b);
        assert!(picked.group().is_empty());
        assert_eq!(picked.only(), Some(&NodeKey::Connection(a)));
        picked.toggle(a);
        assert_eq!(picked.lead(), None, "the last one out leaves no row picked");
        picked.toggle(a);
        assert_eq!(picked.only(), Some(&NodeKey::Connection(a)));
    }

    /// A group holds connections only.
    #[test]
    fn toggling_after_another_kind_of_row_starts_over() {
        let a = ConnectionId::new();
        let b = ConnectionId::new();
        for other in [
            NodeKey::Folder(FolderId::new()),
            NodeKey::Relation(a, "main".into(), "t".into()),
            NodeKey::NoConnection,
        ] {
            let mut picked = Picked::default();
            picked.set(Some(other.clone()));
            picked.toggle(b);
            assert_eq!(picked.only(), Some(&NodeKey::Connection(b)), "{other:?}");
            picked.set(Some(other.clone()));
            picked.extend(b, &[a, b]);
            assert_eq!(picked.only(), Some(&NodeKey::Connection(b)), "{other:?}");
        }
    }

    #[test]
    fn a_range_runs_both_ways_from_the_first_row() {
        let all = ids(5);
        let mut picked = picked(&all[2..3]);
        picked.extend(all[4], &all);
        assert_eq!(picked.group(), &all[2..]);
        picked.extend(all[0], &all);
        assert_eq!(
            picked.group(),
            [all[2], all[1], all[0]],
            "not from the last end"
        );
        picked.extend(all[2], &all);
        assert!(picked.group().is_empty());
        assert_eq!(picked.only(), Some(&NodeKey::Connection(all[2])));
        picked.toggle(all[4]);
        picked.extend(all[3], &all);
        assert_eq!(
            picked.group(),
            [all[4], all[3]],
            "from the row pressed last"
        );
    }

    #[test]
    fn a_range_from_a_row_not_shown_is_one_row() {
        let all = ids(3);
        let mut picked = picked(&all[..1]);
        picked.extend(all[2], &all[1..]);
        assert_eq!(picked.only(), Some(&NodeKey::Connection(all[2])));
        let mut none = Picked::default();
        none.extend(all[1], &all);
        assert_eq!(none.only(), Some(&NodeKey::Connection(all[1])));
    }

    #[test]
    fn rows_that_go_leave_the_group() {
        let all = ids(4);
        let mut group = picked(&all);
        group.keep(|_| true);
        assert_eq!(group.group(), all);
        group.keep(|id| id != all[3]);
        assert_eq!(group.group(), &all[..3]);
        assert_eq!(group.lead(), Some(&NodeKey::Connection(all[2])));
        group.keep(|id| id == all[1]);
        assert!(group.group().is_empty());
        assert_eq!(group.only(), Some(&NodeKey::Connection(all[1])));
        let mut gone = picked(&all[..2]);
        gone.keep(|_| false);
        assert_eq!(
            gone.only(),
            Some(&NodeKey::Connection(all[1])),
            "as one row in a folder that closes"
        );
        let mut single = picked(&all[..1]);
        single.keep(|_| false);
        assert_eq!(single.only(), Some(&NodeKey::Connection(all[0])));
    }

    #[test]
    fn a_range_still_counts_from_its_first_row_when_others_go() {
        let all = ids(5);
        let mut picked = picked(&all[1..2]);
        picked.extend(all[4], &all);
        picked.keep(|id| id != all[4]);
        picked.extend(all[0], &all);
        assert_eq!(picked.group(), [all[1], all[0]]);
    }

    #[test]
    fn a_folder_is_picked_alone() {
        let folder = NodeKey::Folder(FolderId::new());
        let mut picked = picked(&ids(2));
        picked.set_all(std::slice::from_ref(&folder));
        assert_eq!(picked.only(), Some(&folder));
        assert!(picked.holds(&folder));
        picked.set_all(&[]);
        assert_eq!(picked.lead(), None);
    }
}
