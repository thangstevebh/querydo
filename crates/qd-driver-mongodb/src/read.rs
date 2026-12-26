//! A result read batch by batch, through a cursor of the server.

use qd_core::{CollectionName, DocumentBatch, Error, Result};

use crate::command::Command;
use crate::session::MongoDbSession;
use crate::wire::{Refusal, Reply};

/// A cursor to have the server forget.
pub(crate) struct Left {
    pub name: CollectionName,
    pub cursor: i64,
}

/// The result being read.
pub(crate) struct Open {
    name: CollectionName,
    /// Come with the first answer, or more than were asked for.
    ready: DocumentBatch,
    /// How many may still be asked for.
    room: Option<u64>,
    /// `None` when the server has nothing more.
    cursor: Option<i64>,
    /// See [`Command::may_go_on`].
    may_go_on: bool,
}

impl Open {
    /// `command` gave `reply`.
    pub fn new(
        name: &CollectionName,
        command: &Command<'_>,
        reply: Reply,
        limit: Option<u64>,
    ) -> Result<Self> {
        let (ready, cursor) = reply.into_batch("firstBatch")?;
        let mut open = Self {
            name: name.clone(),
            ready: DocumentBatch::default(),
            room: limit,
            cursor: None,
            may_go_on: command.may_go_on(),
        };
        open.arrived(ready, cursor);
        Ok(open)
    }

    pub fn left(self) -> Option<Left> {
        let name = self.name;
        self.cursor.map(|cursor| Left { name, cursor })
    }

    /// No document follows those given out, and the server need not be asked.
    pub fn is_out(&self) -> bool {
        self.ready.is_empty() && (self.cursor.is_none() || self.room == Some(0))
    }

    fn arrived(&mut self, mut batch: DocumentBatch, cursor: i64) {
        if let Some(room) = &mut self.room {
            if batch.len() as u64 > *room {
                batch = batch.split_to(*room as usize);
            }
            *room -= batch.len() as u64;
        }
        self.ready = batch;
        self.cursor = (cursor != 0).then_some(cursor);
    }
}

impl MongoDbSession {
    pub(crate) async fn next(&mut self, max: usize) -> Result<DocumentBatch> {
        let max = max.max(1);
        self.link.begin();
        loop {
            let Some(open) = &mut self.open else {
                return Ok(DocumentBatch::default());
            };
            // A server may answer with no document and go on looking.
            if !open.ready.is_empty() || open.cursor.is_none() {
                return Ok(open.ready.split_to(max));
            }
            if open.room == Some(0) {
                self.leave();
                self.forget().await?;
            } else {
                self.more(max).await?;
            }
        }
    }

    async fn more(&mut self, max: usize) -> Result<()> {
        let Some(open) = &mut self.open else {
            return Ok(());
        };
        let Some(cursor) = open.cursor else {
            return Ok(());
        };
        let max = (max as u64).min(open.room.unwrap_or(u64::MAX));
        let command = Command::GetMore {
            name: &open.name,
            cursor,
            batch: max.min(i32::MAX as u64) as i64,
            may_go_on: open.may_go_on,
        };
        match self.link.send(&command).await? {
            Ok(reply) => {
                let (batch, cursor) = reply.into_batch("nextBatch")?;
                open.arrived(batch, cursor);
                Ok(())
            }
            Err(refusal) => {
                // The server has dropped the result, or does with this refusal.
                open.cursor = None;
                Err(match refusal.code {
                    Refusal::CURSOR_NOT_FOUND => Error::ResultDropped,
                    Refusal::QUERY_PLAN_KILLED if refusal.mentions("collection dropped") => {
                        Error::NoSuchCollection(open.name.collection.clone())
                    }
                    _ => refusal.into_error(),
                })
            }
        }
    }

    /// The open result becomes one to forget.
    pub(crate) fn leave(&mut self) {
        if let Some(left) = self.open.take().and_then(Open::left) {
            self.left.push(left);
        }
    }

    pub(crate) async fn end(&mut self) -> Result<()> {
        self.leave();
        self.link.begin();
        // Without a connection it waits for the next command, which opens one.
        if self.link.is_open() {
            self.forget().await?;
        }
        Ok(())
    }
}
