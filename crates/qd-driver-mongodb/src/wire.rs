//! One message each way: a command as one BSON document, and the server's answer as another, in the
//! frame MongoDB calls `OP_MSG`. Written after `src/cmap/conn/wire` of the crate `mongodb` 3.11
//! (Apache-2.0).

use std::io;
use std::ops::Range;

use bson::{RawBsonRef, RawDocument, RawDocumentBuf};
use qd_core::{DbError, DocumentBatch, Error, Result};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

const HEADER: usize = 16;
const OP_MSG: i32 = 2013;
/// The section with the one document of a command or an answer.
const BODY: u8 = 0;
const CHECKSUM_PRESENT: u32 = 1;
/// The server's own limit is 48,000,000 bytes.
const MOST_BYTES: usize = 64 * 1024 * 1024;

pub(crate) trait Io: AsyncRead + AsyncWrite + Unpin + Send + Sync {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send + Sync> Io for T {}

pub(crate) enum Failure {
    Io(io::Error),
    /// What came is not an answer of MongoDB.
    NotMongoDb,
}

impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl Failure {
    /// The server closed the connection.
    pub fn closed(&self) -> bool {
        use io::ErrorKind::{BrokenPipe, ConnectionAborted, ConnectionReset, UnexpectedEof};
        matches!(self, Self::Io(error) if matches!(
            error.kind(),
            BrokenPipe | ConnectionAborted | ConnectionReset | UnexpectedEof
        ))
    }
}

/// Sends `command` and waits for its answer.
pub(crate) async fn exchange(
    stream: &mut dyn Io,
    id: i32,
    command: &RawDocument,
) -> std::result::Result<Reply, Failure> {
    let body = command.as_bytes();
    let length = HEADER + 4 + 1 + body.len();
    let mut message = Vec::with_capacity(length);
    for number in [length as i32, id, 0, OP_MSG] {
        message.extend_from_slice(&number.to_le_bytes());
    }
    message.extend_from_slice(&0u32.to_le_bytes());
    message.push(BODY);
    message.extend_from_slice(body);
    stream.write_all(&message).await?;
    stream.flush().await?;

    let mut header = [0; HEADER];
    stream.read_exact(&mut header).await?;
    let number = |at: usize| i32::from_le_bytes(header[at..at + 4].try_into().expect("4 bytes"));
    let (length, answers, kind) = (number(0) as usize, number(8), number(12));
    if kind != OP_MSG || answers != id || !(HEADER + 5..=MOST_BYTES).contains(&length) {
        return Err(Failure::NotMongoDb);
    }
    let mut bytes = vec![0; length - HEADER];
    stream.read_exact(&mut bytes).await?;
    Reply::parse(bytes).ok_or(Failure::NotMongoDb)
}

/// The server's answer, kept in one piece: the documents of a batch are ranges of it.
pub(crate) struct Reply {
    bytes: Vec<u8>,
    body: Range<usize>,
}

impl Reply {
    fn parse(bytes: Vec<u8>) -> Option<Self> {
        let flags = u32::from_le_bytes(bytes.get(..4)?.try_into().ok()?);
        let end = bytes.len() - if flags & CHECKSUM_PRESENT == 0 { 0 } else { 4 };
        if *bytes.get(4)? != BODY {
            return None;
        }
        let body = 5..end;
        RawDocument::from_bytes(bytes.get(body.clone())?).ok()?;
        Some(Self { bytes, body })
    }

    pub fn body(&self) -> &RawDocument {
        RawDocument::from_bytes(&self.bytes[self.body.clone()]).expect("checked when it came")
    }

    /// The server's refusal, if this is one.
    pub fn refusal(&self) -> Option<Refusal> {
        Refusal::of(self.body())
    }

    /// The documents of the array at `cursor.<key>`, and the cursor's id: 0 at the end.
    pub fn into_batch(self, key: &str) -> Result<(DocumentBatch, i64)> {
        let (at, id) = self
            .batch(key)
            .ok_or_else(|| unreadable("the answer has no documents"))?;
        let batch = DocumentBatch::new(self.bytes, at)
            .ok_or_else(|| unreadable("a document lies outside the answer"))?;
        Ok((batch, id))
    }

    fn batch(&self, key: &str) -> Option<(Vec<Range<u32>>, i64)> {
        let cursor = self.body().get_document("cursor").ok()?;
        let id = number(cursor, "id")?;
        let start = self.bytes.as_ptr() as usize;
        let mut at = Vec::new();
        for element in cursor.get_array(key).ok()? {
            let RawBsonRef::Document(document) = element.ok()? else {
                return None;
            };
            let from = document.as_bytes().as_ptr() as usize - start;
            at.push(from as u32..(from + document.as_bytes().len()) as u32);
        }
        Some((at, id))
    }
}

pub(crate) fn unreadable(what: &str) -> Error {
    Error::ConnectionLost {
        message: format!("querydo cannot read what the server sent: {what}"),
    }
}

/// A whole number under `key`, which servers send as an `int`, a `long` or a `double`.
pub(crate) fn number(document: &RawDocument, key: &str) -> Option<i64> {
    match document.get(key).ok()?? {
        RawBsonRef::Int32(number) => Some(number.into()),
        RawBsonRef::Int64(number) => Some(number),
        RawBsonRef::Double(number) if number.fract() == 0.0 && number.abs() < 9e15 => {
            Some(number as i64)
        }
        _ => None,
    }
}

pub(crate) struct Refusal {
    pub code: i64,
    name: Option<String>,
    message: String,
    labels: Vec<String>,
    /// The values that two documents have, and no two may.
    pub duplicate: Option<RawDocumentBuf>,
}

impl Refusal {
    pub fn of(answer: &RawDocument) -> Option<Self> {
        if number(answer, "ok") == Some(1) {
            return None;
        }
        let text = |key: &str| answer.get_str(key).ok().map(str::to_owned);
        let labels = answer.get_array("errorLabels").ok().into_iter();
        let labels = labels.flat_map(|labels| labels.into_iter().flatten());
        Some(Self {
            code: number(answer, "code").unwrap_or(0),
            name: text("codeName"),
            message: text("errmsg").unwrap_or_else(|| "the server refused the command".into()),
            labels: labels
                .filter_map(|label| label.as_str().map(str::to_owned))
                .collect(),
            duplicate: answer.get_document("keyValue").ok().map(ToOwned::to_owned),
        })
    }

    pub fn message(&self) -> &str {
        &self.message
    }

    /// Servers say with a label what a transaction can still become.
    pub fn has_label(&self, label: &str) -> bool {
        self.labels.iter().any(|it| it == label)
    }

    pub const UNAUTHORIZED: i64 = 13;
    pub const CURSOR_NOT_FOUND: i64 = 43;
    pub const COMMAND_NOT_FOUND: i64 = 59;
    pub const NAMESPACE_NOT_FOUND: i64 = 26;
    pub const INDEX_NOT_FOUND: i64 = 27;
    pub const WRITE_CONFLICT: i64 = 112;
    pub const LOCK_TIMEOUT: i64 = 24;
    pub const NAMESPACE_EXISTS: i64 = 48;
    /// Of a command that says how long it may take.
    pub const TIME_IS_UP: i64 = 50;
    pub const NOT_ON_A_VIEW: i64 = 166;
    pub const QUERY_PLAN_KILLED: i64 = 175;
    pub const NO_SUCH_TRANSACTION: i64 = 251;
    pub const TRANSACTION_COMMITTED: i64 = 256;
    /// Of an index that was dropped, or whose collection was, before it was ready.
    pub const INDEX_BUILD_ABORTED: i64 = 276;
    pub const MECHANISM_UNAVAILABLE: i64 = 334;
    /// The collection is not the one whose id the command has.
    pub const OTHER_COLLECTION: i64 = 361;

    /// The user, or what proves who it is, is not one the server knows.
    pub fn unknown_user(&self) -> bool {
        matches!(self.code, 11 | 18)
    }

    /// Another server is the primary now, or this one is going down: the same command may be sent
    /// again, to the primary. The list of the crate `mongodb` (`src/error.rs`).
    pub fn not_primary(&self) -> bool {
        matches!(
            self.code,
            91 | 189 | 10058 | 10107 | 11600 | 11602 | 13435 | 13436
        )
    }

    pub fn into_error(self) -> Error {
        let code = match self.name {
            Some(name) => Some(name),
            None if self.code != 0 => Some(self.code.to_string()),
            None => None,
        };
        Error::Database(DbError {
            code,
            message: self.message,
            detail: None,
            hint: None,
            position: None,
        })
    }

    /// Whether the server says in `error` that it cannot take a filter. The numbers without a name
    /// are of the parsers. A sort it cannot do has the code of a filter it cannot read.
    pub fn is_of_a_filter(error: &DbError) -> bool {
        let of_the_sort = ["cannot sort with keys", "too many compound keys"];
        if of_the_sort.iter().any(|of| error.message.contains(of)) {
            return false;
        }
        error.code.as_deref().is_some_and(|code| {
            matches!(
                code,
                "BadValue"
                    | "FailedToParse"
                    | "TypeMismatch"
                    | "IndexNotFound"
                    | "InvalidPipelineOperator"
                    | "JSInterpreterFailure"
                    | "NoQueryExecutionPlans"
            ) || code.starts_with("Location")
                || code.bytes().all(|b| b.is_ascii_digit())
        })
    }

    pub fn mentions(&self, words: &str) -> bool {
        self.message.contains(words)
    }
}

#[cfg(test)]
mod tests {
    use bson::rawdoc;

    use super::*;

    fn framed(body: &RawDocument, flags: u32, tail: &[u8]) -> Vec<u8> {
        let mut bytes = flags.to_le_bytes().to_vec();
        bytes.push(BODY);
        bytes.extend_from_slice(body.as_bytes());
        bytes.extend_from_slice(tail);
        bytes
    }

    #[test]
    fn a_batch_is_the_documents_of_the_answer() {
        let one = rawdoc! { "_id": 1 };
        let two = rawdoc! { "_id": 2, "name": "x" };
        let body = rawdoc! {
            "cursor": { "firstBatch": [one.clone(), two.clone()], "id": 7_i64, "ns": "a.b" },
            "ok": 1.0,
        };
        for (flags, tail) in [(0, &b""[..]), (CHECKSUM_PRESENT, b"\x01\x02\x03\x04")] {
            let reply = Reply::parse(framed(&body, flags, tail)).unwrap();
            assert!(reply.refusal().is_none());
            let (batch, id) = reply.into_batch("firstBatch").unwrap();
            assert_eq!(id, 7);
            assert_eq!(
                batch.iter().collect::<Vec<_>>(),
                [one.as_bytes(), two.as_bytes()]
            );
        }
        let reply = Reply::parse(framed(&body, 0, b"")).unwrap();
        assert!(reply.into_batch("nextBatch").is_err());
    }

    #[test]
    fn broken_answers_are_no_answers() {
        let body = rawdoc! { "ok": 1 };
        assert!(Reply::parse(Vec::new()).is_none());
        assert!(Reply::parse(vec![0; 5]).is_none());
        let mut cut = framed(&body, 0, b"");
        cut.pop();
        assert!(Reply::parse(cut).is_none());
        assert!(Reply::parse(framed(&body, 0, b"more")).is_none());
        let mut other = framed(&body, 0, b"");
        other[4] = 1;
        assert!(Reply::parse(other).is_none());
    }

    #[test]
    fn a_refusal_keeps_the_words_of_the_server() {
        let body = rawdoc! {
            "ok": 0.0, "errmsg": "unknown operator: $gtt", "code": 2, "codeName": "BadValue",
        };
        let refusal = Reply::parse(framed(&body, 0, b"")).unwrap().refusal();
        assert_eq!(
            refusal.unwrap().into_error().to_string(),
            "unknown operator: $gtt (BadValue)"
        );
        let bare = rawdoc! { "ok": 0, "errmsg": "no", "code": 40324 };
        let refusal = Reply::parse(framed(&bare, 0, b"")).unwrap().refusal();
        assert_eq!(refusal.unwrap().into_error().to_string(), "no (40324)");
    }

    #[test]
    fn a_sort_the_server_cannot_do_is_not_the_filters() {
        let refused = |message: &str, code: i32, name: &str| {
            let body = rawdoc! { "ok": 0.0, "errmsg": message, "code": code, "codeName": name };
            let refusal = Reply::parse(framed(&body, 0, b"")).unwrap().refusal();
            match refusal.unwrap().into_error() {
                Error::Database(error) => Refusal::is_of_a_filter(&error),
                other => panic!("{other}"),
            }
        };
        let sort = "Executor error :: caused by :: cannot sort with keys that are parallel arrays";
        assert!(!refused(sort, 2, "BadValue"));
        assert!(!refused("too many compound keys", 13103, "Location13103"));
        assert!(refused("unknown operator: $sort", 2, "BadValue"));
        assert!(refused("unknown operator: $gtt", 2, "BadValue"));
    }
}
