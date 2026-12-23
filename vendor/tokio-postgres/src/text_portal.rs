use crate::client::{InnerClient, Responses};
use crate::codec::FrontendMessage;
use crate::connection::RequestMessages;
use crate::{Error, Row, Statement};
use bytes::BytesMut;
use postgres_protocol::message::backend::Message;
use postgres_protocol::message::frontend;
use std::sync::Arc;

/// An unnamed portal over a prepared statement, with every result column in text format.
///
/// Each batch is an `Execute` followed by `Flush`. `Sync` goes out only once the portal has run
/// to completion, failed or been closed, so the server keeps the portal open between batches
/// without a `BEGIN`, and a transaction block the user opened is left alone.
///
/// Nothing else may be sent on the client until the portal is finished. Dropping an unfinished
/// portal queues `Close` and `Sync`; the connection then reads past its remaining responses.
///
/// Created by [`Client::open_text_portal`](crate::Client::open_text_portal).
pub struct TextPortal {
    client: Arc<InnerClient>,
    statement: Statement,
    responses: Responses,
    executing: bool,
    finished: bool,
    copy_refused: bool,
    command_tag: Option<String>,
}

impl TextPortal {
    pub(crate) fn open(client: Arc<InnerClient>, statement: Statement) -> Result<Self, Error> {
        let buf = client.with_buf(|buf| {
            let bound = frontend::bind(
                "",
                statement.name(),
                std::iter::empty::<i16>(),
                std::iter::empty::<()>(),
                |(), _| Ok(postgres_protocol::IsNull::No),
                Some(0),
                buf,
            );
            match bound {
                Ok(()) => Ok(buf.split().freeze()),
                Err(frontend::BindError::Conversion(e)) => Err(Error::to_sql(e, 0)),
                Err(frontend::BindError::Serialization(e)) => Err(Error::encode(e)),
            }
        })?;
        let responses = client.send(RequestMessages::Single(FrontendMessage::Raw(buf)))?;
        Ok(TextPortal {
            client,
            statement,
            responses,
            executing: false,
            finished: false,
            copy_refused: false,
            command_tag: None,
        })
    }

    /// Returns the statement the portal is bound to.
    pub fn statement(&self) -> &Statement {
        &self.statement
    }

    /// Returns the command tag the server sent at the end, such as `INSERT 0 3`.
    ///
    /// The row count in a `SELECT` tag covers only the last batch.
    pub fn command_tag(&self) -> Option<&str> {
        self.command_tag.as_deref()
    }

    /// Returns whether the portal has run to completion, failed or been closed.
    pub fn is_finished(&self) -> bool {
        self.finished
    }

    /// Returns whether the portal failed because the statement was a `COPY ... FROM STDIN` or
    /// `COPY ... TO STDOUT`, which a text portal refuses.
    pub fn copy_refused(&self) -> bool {
        self.copy_refused
    }

    /// Asks the server for up to `max_rows` more rows (0 for all) without waiting for them.
    ///
    /// Does nothing when a request is already in flight or the portal is finished.
    pub fn start(&mut self, max_rows: i32) -> Result<(), Error> {
        if self.finished || self.executing {
            return Ok(());
        }
        self.send(|buf| {
            frontend::execute("", max_rows, buf).map_err(Error::encode)?;
            frontend::flush(buf);
            Ok(())
        })?;
        self.executing = true;
        Ok(())
    }

    /// Returns the rows of the request in flight, or first asks for up to `max_rows` rows
    /// (0 for all). Returns no rows once the portal is finished.
    pub async fn fetch(&mut self, max_rows: i32) -> Result<Vec<Row>, Error> {
        if self.finished {
            return Ok(Vec::new());
        }
        self.start(max_rows)?;
        let mut rows = Vec::new();
        loop {
            let message = match self.responses.next().await {
                Ok(message) => message,
                Err(error) => return Err(self.fail(error).await),
            };
            match message {
                Message::BindComplete => {}
                Message::DataRow(body) => rows.push(Row::new(self.statement.clone(), body)?),
                Message::PortalSuspended => {
                    self.executing = false;
                    return Ok(rows);
                }
                Message::CommandComplete(body) => {
                    self.command_tag = Some(body.tag().map_err(Error::parse)?.to_owned());
                    self.sync().await?;
                    return Ok(rows);
                }
                Message::EmptyQueryResponse => {
                    self.sync().await?;
                    return Ok(rows);
                }
                Message::CopyInResponse(_) => {
                    self.copy_refused = true;
                    self.send(|buf| {
                        frontend::copy_fail("COPY FROM STDIN is not supported here", buf)
                            .map_err(Error::encode)
                    })?;
                    self.sync().await?;
                    return Err(Error::unexpected_message());
                }
                Message::CopyOutResponse(_) => {
                    self.copy_refused = true;
                    loop {
                        match self.responses.next().await {
                            Ok(Message::CommandComplete(_)) => break,
                            Ok(_) => {}
                            Err(error) => return Err(self.fail(error).await),
                        }
                    }
                    self.sync().await?;
                    return Err(Error::unexpected_message());
                }
                _ => return Err(self.fail(Error::unexpected_message()).await),
            }
        }
    }

    /// Drops the unread rows and ends the implicit transaction, if there is one.
    pub async fn close(&mut self) -> Result<(), Error> {
        if self.finished {
            return Ok(());
        }
        self.send(|buf| frontend::close(b'P', "", buf).map_err(Error::encode))?;
        self.sync().await
    }

    // After an error the server skips every message up to the next Sync.
    async fn fail(&mut self, error: Error) -> Error {
        if error.is_closed() {
            self.finished = true;
            return error;
        }
        let _ = self.sync().await;
        error
    }

    async fn sync(&mut self) -> Result<(), Error> {
        self.finished = true;
        self.executing = false;
        self.send(|buf| {
            frontend::sync(buf);
            Ok(())
        })?;
        loop {
            match self.responses.next().await {
                Ok(Message::ReadyForQuery(_)) => return Ok(()),
                Ok(_) => {}
                Err(error) if error.as_db_error().is_some() => {}
                Err(error) => return Err(error),
            }
        }
    }

    fn send(&self, encode: impl FnOnce(&mut BytesMut) -> Result<(), Error>) -> Result<(), Error> {
        let buf = self.client.with_buf(|buf| {
            encode(buf)?;
            Ok::<_, Error>(buf.split().freeze())
        })?;
        self.client
            .send_more(RequestMessages::Single(FrontendMessage::Raw(buf)))
    }
}

impl Drop for TextPortal {
    fn drop(&mut self) {
        if !self.finished {
            let _ = self.send(|buf| {
                frontend::close(b'P', "", buf).map_err(Error::encode)?;
                frontend::sync(buf);
                Ok(())
            });
        }
    }
}
