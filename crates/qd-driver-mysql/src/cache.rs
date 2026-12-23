//! The statements a session keeps prepared, by their text, so a read run again skips the round trip
//! of preparing it. The server follows a table that was altered, dropped or hidden by a temporary
//! one, but runs a statement in the database it was prepared in, even after `USE`: the session
//! forgets them all before any statement over the text protocol, which is how `USE` goes.

pub(crate) const CAPACITY: usize = 32;

#[derive(Debug)]
pub(crate) struct Statements<T> {
    /// Least recently run first.
    held: Vec<(String, T)>,
}

impl<T> Default for Statements<T> {
    fn default() -> Self {
        Self { held: Vec::new() }
    }
}

impl<T: Clone> Statements<T> {
    pub(crate) fn get(&mut self, sql: &str) -> Option<T> {
        let index = self.held.iter().position(|(text, _)| text == sql)?;
        let entry = self.held.remove(index);
        let statement = entry.1.clone();
        self.held.push(entry);
        Some(statement)
    }

    /// Keeps `statement`; returns the one it pushes out, for the server to close.
    pub(crate) fn put(&mut self, sql: &str, statement: T) -> Option<T> {
        let out = (self.held.len() >= CAPACITY).then(|| self.held.remove(0).1);
        self.held.push((sql.to_owned(), statement));
        out
    }

    pub(crate) fn remove(&mut self, sql: &str) -> Option<T> {
        let index = self.held.iter().position(|(text, _)| text == sql)?;
        Some(self.held.remove(index).1)
    }

    pub(crate) fn take_all(&mut self) -> Vec<T> {
        self.held
            .drain(..)
            .map(|(_, statement)| statement)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_most_recently_run() {
        let mut statements = Statements::default();
        for id in 0..CAPACITY {
            assert_eq!(statements.put(&format!("select {id}"), id), None);
        }
        assert_eq!(statements.get("select 0"), Some(0));
        assert_eq!(statements.put("select 32", 32), Some(1));
        assert_eq!(statements.get("select 1"), None);
        assert_eq!(statements.get("select 0"), Some(0));
        assert_eq!(statements.get("SELECT 0"), None);
        assert_eq!(statements.remove("select 0"), Some(0));
        assert_eq!(statements.get("select 0"), None);
        let all = statements.take_all();
        assert_eq!(all.len(), CAPACITY - 1);
        assert_eq!(all.first(), Some(&2));
        assert_eq!(all.last(), Some(&32));
        assert!(statements.take_all().is_empty());
    }
}
