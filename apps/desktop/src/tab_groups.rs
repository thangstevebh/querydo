//! Tab groups: the tabs of one saved connection make a group, the tabs without one the last group.
//! The window keeps its tabs in [`order`], so a group's tabs sit together and Next Tab steps from
//! the last tab of a group to the first of the next.

use std::ops::Range;

/// The tooltip of a group's label names this many tabs, then says how many more.
pub const NAMED_TABS: usize = 5;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group<K> {
    /// `None`: the tabs without a connection.
    pub key: Option<K>,
    pub tabs: Range<usize>,
}

/// Where each tab goes so a group's tabs sit together: the groups in the order of their first
/// tab, the tabs without a connection last, each group's tabs in their order.
pub fn order<K: PartialEq>(keys: &[Option<K>]) -> Vec<usize> {
    let mut firsts: Vec<&K> = Vec::new();
    for key in keys.iter().flatten() {
        if !firsts.contains(&key) {
            firsts.push(key);
        }
    }
    let mut order = Vec::with_capacity(keys.len());
    for first in firsts {
        order.extend((0..keys.len()).filter(|&ix| keys[ix].as_ref() == Some(first)));
    }
    order.extend((0..keys.len()).filter(|&ix| keys[ix].is_none()));
    order
}

/// The groups of tabs in [`order`].
pub fn groups<K: PartialEq + Clone>(keys: &[Option<K>]) -> Vec<Group<K>> {
    let mut groups: Vec<Group<K>> = Vec::new();
    for (ix, key) in keys.iter().enumerate() {
        match groups.last_mut() {
            Some(group) if group.key == *key => group.tabs.end = ix + 1,
            _ => groups.push(Group {
                key: key.clone(),
                tabs: ix..ix + 1,
            }),
        }
    }
    groups
}

/// The tabs of the group the tab at `ix` is in.
pub fn span<K: PartialEq>(keys: &[Option<K>], ix: usize) -> Range<usize> {
    let key = &keys[ix];
    let start = keys[..ix]
        .iter()
        .rposition(|other| other != key)
        .map_or(0, |before| before + 1);
    let end = keys[ix..]
        .iter()
        .position(|other| other != key)
        .map_or(keys.len(), |after| ix + after);
    start..end
}

/// Where a new tab on `key` goes: after the last tab of its group. A new group comes last, before
/// the tabs without a connection.
pub fn insert_at<K: PartialEq>(keys: &[Option<K>], key: &Option<K>) -> usize {
    if let Some(last) = keys.iter().rposition(|other| other == key) {
        return last + 1;
    }
    match key {
        Some(_) => keys.iter().position(Option::is_none).unwrap_or(keys.len()),
        None => keys.len(),
    }
}

/// The tab in front once the tab at `closed` closes, as a place among the tabs left; `None` when
/// none is left. Another tab closing leaves the one in front. Closing the one in front shows the
/// next tab of its group, else the one before it; a group left with no tab gives way to the tab
/// after it, else the one before.
pub fn after_close<K: PartialEq>(
    keys: &[Option<K>],
    active: usize,
    closed: usize,
) -> Option<usize> {
    let left = keys.len().checked_sub(1).filter(|left| *left > 0)?;
    if closed != active {
        return Some(if closed < active { active - 1 } else { active });
    }
    let group = span(keys, closed);
    if group.len() > 1 {
        return Some(if closed + 1 < group.end {
            closed
        } else {
            closed - 1
        });
    }
    Some(if closed < left { closed } else { closed - 1 })
}

/// `⌘1`–`⌘8`: the `n`th tab of the open group, from 0; `None` past its last tab.
pub fn nth<K: PartialEq>(keys: &[Option<K>], active: usize, n: usize) -> Option<usize> {
    let group = span(keys, active);
    let ix = group.start + n;
    (ix < group.end).then_some(ix)
}

/// `⌘9`: the last tab of the open group.
pub fn last<K: PartialEq>(keys: &[Option<K>], active: usize) -> usize {
    span(keys, active).end - 1
}

/// The names the tooltip of a label shows, and how many it leaves out.
pub fn named<T>(names: &[T]) -> (&[T], usize) {
    let shown = names.len().min(NAMED_TABS);
    (&names[..shown], names.len() - shown)
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: Option<u8> = Some(1);
    const B: Option<u8> = Some(2);
    const C: Option<u8> = Some(3);
    const NONE: Option<u8> = None;

    fn placed(keys: &[Option<u8>]) -> Vec<Option<u8>> {
        order(keys).into_iter().map(|ix| keys[ix]).collect()
    }

    #[test]
    fn a_groups_tabs_come_together_in_the_order_of_its_first_tab() {
        let keys = [A, B, A, NONE, C, B, A];
        assert_eq!(order(&keys), [0, 2, 6, 1, 5, 4, 3]);
        assert_eq!(placed(&keys), [A, A, A, B, B, C, NONE]);
    }

    #[test]
    fn the_tabs_without_a_connection_go_last_even_when_one_came_first() {
        assert_eq!(placed(&[NONE, A, NONE, B]), [A, B, NONE, NONE]);
        assert_eq!(placed(&[NONE, NONE]), [NONE, NONE]);
    }

    #[test]
    fn tabs_already_in_groups_keep_their_places() {
        let keys = [B, B, A, C, C, NONE];
        assert_eq!(order(&keys), [0, 1, 2, 3, 4, 5]);
        assert!(order::<u8>(&[]).is_empty());
    }

    #[test]
    fn groups_are_runs_of_one_key() {
        let groups = groups(&[A, A, B, NONE, NONE]);
        assert_eq!(
            groups,
            [
                Group { key: A, tabs: 0..2 },
                Group { key: B, tabs: 2..3 },
                Group {
                    key: NONE,
                    tabs: 3..5
                },
            ]
        );
        assert!(super::groups::<u8>(&[]).is_empty());
    }

    #[test]
    fn the_span_of_a_tab_is_its_whole_group() {
        let keys = [A, A, B, B, B, NONE];
        assert_eq!(span(&keys, 0), 0..2);
        assert_eq!(span(&keys, 1), 0..2);
        assert_eq!(span(&keys, 3), 2..5);
        assert_eq!(span(&keys, 5), 5..6);
    }

    #[test]
    fn a_new_tab_goes_after_the_last_of_its_group() {
        let keys = [A, A, B, NONE];
        assert_eq!(insert_at(&keys, &A), 2);
        assert_eq!(insert_at(&keys, &B), 3);
        assert_eq!(insert_at(&keys, &NONE), 4);
    }

    #[test]
    fn a_new_group_goes_last_but_before_the_tabs_without_a_connection() {
        assert_eq!(insert_at(&[A, NONE, NONE], &C), 1);
        assert_eq!(insert_at(&[A, B], &C), 2);
        assert_eq!(insert_at(&[NONE], &A), 0);
        assert_eq!(insert_at::<u8>(&[], &A), 0);
        assert_eq!(insert_at::<u8>(&[], &NONE), 0);
    }

    #[test]
    fn closing_another_tab_keeps_the_one_in_front() {
        let keys = [A, A, B, B];
        assert_eq!(after_close(&keys, 2, 0), Some(1), "a tab before it went");
        assert_eq!(after_close(&keys, 1, 3), Some(1), "a tab after it went");
    }

    #[test]
    fn closing_the_tab_in_front_shows_the_next_of_its_group_else_the_one_before() {
        let keys = [A, A, A, B];
        assert_eq!(after_close(&keys, 1, 1), Some(1), "the next tab of A");
        assert_eq!(
            after_close(&keys, 2, 2),
            Some(1),
            "A's last tab: the one before, not B's"
        );
        assert_eq!(after_close(&keys, 0, 0), Some(0));
    }

    #[test]
    fn a_group_left_empty_gives_way_to_the_next_group_else_the_one_before() {
        let keys = [A, B, C];
        assert_eq!(after_close(&keys, 1, 1), Some(1), "C's first tab");
        assert_eq!(after_close(&keys, 2, 2), Some(1), "the last group: B's tab");
        assert_eq!(after_close(&keys, 0, 0), Some(0), "B's first tab");
    }

    #[test]
    fn closing_the_only_tab_leaves_none() {
        assert_eq!(after_close(&[A], 0, 0), None);
    }

    #[test]
    fn the_number_keys_count_in_the_open_group() {
        let keys = [A, A, B, B, B, NONE];
        assert_eq!(nth(&keys, 3, 0), Some(2));
        assert_eq!(nth(&keys, 3, 2), Some(4));
        assert_eq!(nth(&keys, 3, 3), None, "B has three tabs");
        assert_eq!(nth(&keys, 0, 1), Some(1));
        assert_eq!(nth(&keys, 5, 0), Some(5));
        assert_eq!(last(&keys, 2), 4);
        assert_eq!(last(&keys, 0), 1);
        assert_eq!(last(&keys, 5), 5);
    }

    #[test]
    fn the_tooltip_names_five_tabs_and_counts_the_rest() {
        let names = ["a", "b", "c", "d", "e", "f", "g"];
        assert_eq!(named(&names), (&names[..5], 2));
        assert_eq!(named(&names[..5]), (&names[..5], 0));
        assert_eq!(named(&names[..2]), (&names[..2], 0));
        assert_eq!(named::<&str>(&[]), (&[][..], 0));
    }
}
