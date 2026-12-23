//! A batch read token by token (querydo patch): each result set with its full column
//! metadata, its rows, the end of every statement with its row count, and the server's errors
//! where they come, while the rest of the batch goes on.

use crate::tds::codec::{DoneStatus, TokenColMetaData, TokenDone, TokenError, TokenRow};
use crate::tds::stream::ReceivedToken;
use futures_util::{
    ready,
    stream::{BoxStream, Stream, StreamExt},
};
use std::{
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
};

/// What the server sends for a batch, in its order.
#[derive(Debug)]
pub enum BatchItem {
    /// A result set starts.
    Columns(Arc<TokenColMetaData<'static>>),
    /// A row of the current result set.
    Row(TokenRow<'static>),
    /// A statement ended: `DONE`, or `DONEINPROC` and `DONEPROC` inside a procedure.
    Done(BatchDone),
    /// The server refused a statement. Whether the batch goes on depends on the error.
    Error(TokenError),
}

/// The end of a statement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BatchDone {
    /// The rows the statement returned or changed, when the server counted them.
    pub rows: Option<u64>,
    /// The server's code of the statement (`CurCmd` of MS-TDS).
    pub command: u16,
    /// More of the batch follows.
    pub more: bool,
    /// The statement failed.
    pub error: bool,
    /// The server stopped the batch for an Attention.
    pub attention: bool,
    /// `DONEINPROC` or `DONEPROC`.
    pub in_procedure: bool,
}

impl BatchDone {
    fn new(done: &TokenDone, in_procedure: bool) -> Self {
        let status = done.status();
        Self {
            rows: status
                .contains(DoneStatus::Count)
                .then(|| done.rows()),
            command: done.command(),
            more: status.contains(DoneStatus::More),
            error: status.intersects(DoneStatus::Error | DoneStatus::SrvError),
            attention: status.contains(DoneStatus::Attention),
            in_procedure,
        }
    }
}

/// Ends with the end of the server's answer. A server error comes as [`BatchItem::Error`],
/// never as an `Err`: an `Err` means the connection failed.
pub struct BatchStream<'a> {
    tokens: BoxStream<'a, crate::Result<ReceivedToken>>,
    errors: bool,
    ended: bool,
}

impl std::fmt::Debug for BatchStream<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BatchStream")
            .field("errors", &self.errors)
            .field("ended", &self.ended)
            .finish_non_exhaustive()
    }
}

impl<'a> BatchStream<'a> {
    pub(crate) fn new(tokens: BoxStream<'a, crate::Result<ReceivedToken>>) -> Self {
        Self {
            tokens,
            errors: false,
            ended: false,
        }
    }
}

impl Stream for BatchStream<'_> {
    type Item = crate::Result<BatchItem>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        loop {
            if this.ended {
                return Poll::Ready(None);
            }
            let token = match ready!(this.tokens.poll_next_unpin(cx)) {
                None => {
                    this.ended = true;
                    return Poll::Ready(None);
                }
                // The token stream ends on the first server error of the answer, which this
                // stream has already given as an item.
                Some(Err(crate::Error::Server(_))) if this.errors => {
                    this.ended = true;
                    return Poll::Ready(None);
                }
                Some(Err(error)) => {
                    this.ended = true;
                    return Poll::Ready(Some(Err(error)));
                }
                Some(Ok(token)) => token,
            };
            let item = match token {
                ReceivedToken::NewResultset(meta) => BatchItem::Columns(meta),
                ReceivedToken::Row(row) => BatchItem::Row(row),
                ReceivedToken::Done(done) => BatchItem::Done(BatchDone::new(&done, false)),
                ReceivedToken::DoneInProc(done) | ReceivedToken::DoneProc(done) => {
                    BatchItem::Done(BatchDone::new(&done, true))
                }
                ReceivedToken::Error(error) => {
                    this.errors = true;
                    BatchItem::Error(error)
                }
                _ => continue,
            };
            return Poll::Ready(Some(Ok(item)));
        }
    }
}
