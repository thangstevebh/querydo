//! The columns pinned in a result. Pinned columns show first, in the order of the result, and the
//! other columns after them.

use qd_core::Column;

/// Which columns of a result are pinned. A column's place is where it shows, counted from 0
/// without the row numbers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Pins {
    /// By column of the result, in its order.
    cols: Vec<usize>,
}

/// A pinned column by its name, for the next run of the tab; `nth` tells columns of the same
/// name apart.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PinName {
    name: String,
    nth: usize,
}

impl Pins {
    pub fn is_empty(&self) -> bool {
        self.cols.is_empty()
    }

    pub fn len(&self) -> usize {
        self.cols.len()
    }

    pub fn has(&self, col: usize) -> bool {
        self.cols.binary_search(&col).is_ok()
    }

    pub fn set(&mut self, col: usize, pinned: bool) {
        match (self.cols.binary_search(&col), pinned) {
            (Err(at), true) => self.cols.insert(at, col),
            (Ok(at), false) => {
                self.cols.remove(at);
            }
            _ => {}
        }
    }

    pub fn place(&self, col: usize) -> usize {
        match self.cols.binary_search(&col) {
            Ok(at) => at,
            Err(before) => self.cols.len() + col - before,
        }
    }

    pub fn col_at(&self, place: usize) -> usize {
        if let Some(&col) = self.cols.get(place) {
            return col;
        }
        let mut col = place - self.cols.len();
        for &pinned in &self.cols {
            if pinned > col {
                break;
            }
            col += 1;
        }
        col
    }

    pub fn names(&self, columns: &[Column]) -> Vec<PinName> {
        self.cols
            .iter()
            .filter_map(|&col| {
                let name = &columns.get(col)?.name;
                let nth = columns[..col]
                    .iter()
                    .filter(|column| column.name == *name)
                    .count();
                Some(PinName {
                    name: name.clone(),
                    nth,
                })
            })
            .collect()
    }

    /// The columns of a new result that `names` name; a name it no longer has is let go.
    pub fn named(names: &[PinName], columns: &[Column]) -> Self {
        let mut pins = Self::default();
        for pin in names {
            let col = columns
                .iter()
                .enumerate()
                .filter(|(_, column)| column.name == pin.name)
                .nth(pin.nth);
            if let Some((col, _)) = col {
                pins.set(col, true);
            }
        }
        pins
    }
}

#[cfg(test)]
mod tests {
    use super::Pins;
    use qd_core::Column;

    fn pins(cols: &[usize]) -> Pins {
        let mut pins = Pins::default();
        for &col in cols {
            pins.set(col, true);
        }
        pins
    }

    fn columns(names: &[&str]) -> Vec<Column> {
        names
            .iter()
            .map(|name| Column {
                name: (*name).to_owned(),
                type_name: "text".to_owned(),
                nullable: None,
                origin: None,
            })
            .collect()
    }

    fn shown(pins: &Pins, count: usize) -> Vec<usize> {
        (0..count).map(|place| pins.col_at(place)).collect()
    }

    #[test]
    fn pinned_columns_show_first_in_the_order_of_the_result() {
        assert_eq!(shown(&pins(&[]), 4), [0, 1, 2, 3]);
        assert_eq!(shown(&pins(&[3, 1]), 5), [1, 3, 0, 2, 4]);
        assert_eq!(shown(&pins(&[0, 1]), 4), [0, 1, 2, 3]);
        assert_eq!(shown(&pins(&[4]), 5), [4, 0, 1, 2, 3]);
        assert_eq!(shown(&pins(&[0, 1, 2]), 3), [0, 1, 2]);
    }

    #[test]
    fn a_place_leads_back_to_its_column() {
        for set in 0..1u32 << 7 {
            let cols: Vec<usize> = (0..7).filter(|col| set & (1 << col) != 0).collect();
            let pins = pins(&cols);
            for col in 0..7 {
                assert_eq!(pins.col_at(pins.place(col)), col, "{cols:?}");
                assert_eq!(pins.place(col) < pins.len(), pins.has(col), "{cols:?}");
            }
        }
    }

    #[test]
    fn a_column_unpinned_goes_back_to_its_place() {
        let mut pins = pins(&[1, 3]);
        pins.set(3, true);
        assert_eq!(pins.len(), 2);
        pins.set(1, false);
        pins.set(2, false);
        assert_eq!(shown(&pins, 5), [3, 0, 1, 2, 4]);
        pins.set(3, false);
        assert!(pins.is_empty());
        assert_eq!(shown(&pins, 5), [0, 1, 2, 3, 4]);
    }

    #[test]
    fn pins_follow_the_names_into_the_next_result() {
        let before = columns(&["id", "name", "total", "note"]);
        let names = pins(&[0, 2]).names(&before);
        let after = columns(&["total", "name", "status", "id"]);
        assert_eq!(Pins::named(&names, &after), pins(&[0, 3]));
        // A name in another case is another column.
        assert_eq!(
            Pins::named(&names, &columns(&["ID", "name"])),
            Pins::default()
        );
    }

    #[test]
    fn columns_of_one_name_are_told_apart() {
        let before = columns(&["id", "name", "id", "id"]);
        let names = pins(&[2]).names(&before);
        assert_eq!(Pins::named(&names, &before), pins(&[2]));
        assert_eq!(
            Pins::named(&names, &columns(&["id", "id", "id"])),
            pins(&[1])
        );
        assert!(Pins::named(&names, &columns(&["id", "name"])).is_empty());
    }
}
