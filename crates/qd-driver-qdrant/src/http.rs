//! The only way this crate reaches the server: [`Http::send`] takes one of eight [`Request`]s, all
//! of them reads. No function takes a method or a path as text.

use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use http_body_util::{BodyExt, Full, LengthLimitError, Limited};
use hyper::body::Bytes;
use hyper::client::conn::http1::{self, SendRequest};
use hyper::header::{self, HeaderValue};
use hyper::{Method, StatusCode};
use hyper_util::rt::TokioIo;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use qd_core::{ConnectErrorKind, Error, PointId, Result, TlsInfo, TlsMode};
use rustls::ClientConfig;
use rustls::pki_types::ServerName;
use secrecy::{ExposeSecret, SecretString};
use serde::Serialize;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio_rustls::TlsConnector;

use crate::body;

/// Past this an answer is refused: pages shrink long before it.
const MOST_BYTES: usize = 256 * 1024 * 1024;

/// What a name may hold and still go into a path as it is: the unreserved characters of RFC 3986.
const SEGMENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

pub(crate) enum Request<'a> {
    /// `GET /`: the server's version.
    Version,
    /// `GET /collections`
    Collections,
    /// `GET /collections/{name}`
    Collection(&'a str),
    /// `GET /collections/{name}/points/{id}`
    Point(&'a str, &'a PointId),
    /// `POST /collections/{name}/points/scroll`
    Scroll(&'a str, &'a body::Scroll<'a>),
    /// `POST /collections/{name}/points/count`
    Count(&'a str, &'a body::Count<'a>),
    /// `POST /collections/{name}/points/query`
    Query(&'a str, &'a body::Query<'a>),
    /// `POST /collections/{name}/points/search/matrix/offsets`
    Matrix(&'a str, &'a body::Matrix<'a>),
}

impl Request<'_> {
    fn parts(&self) -> Result<(Method, String, Option<Vec<u8>>)> {
        let collection =
            |name: &str| format!("/collections/{}", utf8_percent_encode(name, SEGMENT));
        Ok(match self {
            Self::Version => (Method::GET, "/".to_owned(), None),
            Self::Collections => (Method::GET, "/collections".to_owned(), None),
            Self::Collection(name) => (Method::GET, collection(name), None),
            Self::Point(name, id) => (
                Method::GET,
                format!(
                    "{}/points/{}",
                    collection(name),
                    utf8_percent_encode(&id.to_string(), SEGMENT)
                ),
                None,
            ),
            Self::Scroll(name, body) => post(collection(name) + "/points/scroll", body)?,
            Self::Count(name, body) => post(collection(name) + "/points/count", body)?,
            Self::Query(name, body) => post(collection(name) + "/points/query", body)?,
            Self::Matrix(name, body) => {
                post(collection(name) + "/points/search/matrix/offsets", body)?
            }
        })
    }
}

fn post(path: String, body: &impl Serialize) -> Result<(Method, String, Option<Vec<u8>>)> {
    let body = serde_json::to_vec(body)
        .map_err(|err| Error::InvalidConfig(format!("cannot write the request: {err}")))?;
    Ok((Method::POST, path, Some(body)))
}

pub(crate) struct Answer {
    pub status: StatusCode,
    pub body: Bytes,
}

impl Answer {
    pub fn text(&self) -> std::result::Result<&str, Error> {
        std::str::from_utf8(&self.body).map_err(|_| Error::ConnectionLost {
            message: "the server's answer is not UTF-8".into(),
        })
    }
}

/// Where and how to connect, from [`crate::settings`].
pub(crate) struct Target {
    pub host: String,
    pub port: u16,
    pub tls: Option<(Arc<ClientConfig>, ServerName<'static>)>,
    pub mode: TlsMode,
    pub connect_timeout: Duration,
}

/// One HTTP/1.1 connection at a time, opened again when the server has closed it: Qdrant closes a
/// connection after 5 s without a request.
pub(crate) struct Http {
    target: Target,
    /// Kept until the session closes: every request carries it.
    key: Option<SecretString>,
    open: Option<Open>,
    cancels: watch::Receiver<u64>,
    pub tls: Option<TlsInfo>,
}

struct Open {
    sender: SendRequest<Full<Bytes>>,
    task: JoinHandle<()>,
    seen: Arc<Seen>,
}

impl Drop for Open {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// What came in on a connection: how much, and its first bytes, which say what the server
/// speaks when it does not speak HTTP/1.1.
#[derive(Default)]
struct Seen {
    read: AtomicU64,
    first: Mutex<Vec<u8>>,
}

const FIRST: usize = 16;

impl Seen {
    fn note(&self, bytes: &[u8]) {
        self.read.fetch_add(bytes.len() as u64, Ordering::Relaxed);
        let mut first = self.first.lock().unwrap_or_else(|p| p.into_inner());
        let room = FIRST.saturating_sub(first.len());
        first.extend_from_slice(&bytes[..room.min(bytes.len())]);
    }

    fn first(&self) -> Vec<u8> {
        self.first.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }
}

enum Failure {
    Hyper(hyper::Error),
    Body(Box<dyn std::error::Error + Send + Sync>),
}

impl Failure {
    /// The server closed the connection: on one that waited, what Qdrant does after 5 s.
    fn closed(&self) -> bool {
        match self {
            Self::Hyper(err) => err.is_incomplete_message() || err.is_canceled() || err.is_closed(),
            Self::Body(err) => err
                .downcast_ref::<hyper::Error>()
                .is_some_and(|err| err.is_incomplete_message() || err.is_closed()),
        }
    }
}

impl Http {
    pub fn new(target: Target, key: Option<SecretString>, cancels: watch::Receiver<u64>) -> Self {
        Self {
            target,
            key,
            open: None,
            cancels,
            tls: None,
        }
    }

    pub fn keyed(&self) -> bool {
        self.key.is_some()
    }

    pub fn port(&self) -> u16 {
        self.target.port
    }

    /// A cancel while it runs closes the connection and returns [`Error::Cancelled`]; the next
    /// request opens another.
    pub async fn send(&mut self, request: Request<'_>) -> Result<Answer> {
        let mut cancels = self.cancels.clone();
        cancels.borrow_and_update();
        let answer = {
            let work = self.exchange(&request);
            let cancelled = async {
                if cancels.changed().await.is_err() {
                    std::future::pending::<()>().await;
                }
            };
            tokio::select! {
                answer = work => Some(answer),
                () = cancelled => None,
            }
        };
        match answer {
            Some(answer) => answer,
            None => {
                self.open = None;
                Err(Error::Cancelled)
            }
        }
    }

    pub fn close(&mut self) {
        self.open = None;
    }

    async fn exchange(&mut self, request: &Request<'_>) -> Result<Answer> {
        let (method, path, body) = request.parts()?;
        let mut retried = false;
        loop {
            let fresh = self.ready().await?;
            let http = self.request(&method, &path, body.as_deref())?;
            let open = self.open.as_mut().expect("ready opens a connection");
            let seen = open.seen.clone();
            let before = seen.read.load(Ordering::Relaxed);
            let failure = match exchange(&mut open.sender, http).await {
                Ok(answer) => return Ok(answer),
                Err(failure) => failure,
            };
            self.open = None;
            let nothing_came = seen.read.load(Ordering::Relaxed) == before;
            // Every request reads, so sending it again changes nothing on the server.
            if failure.closed() && nothing_came && !fresh && !retried {
                retried = true;
                continue;
            }
            return Err(self.explain(failure, &seen.first(), fresh));
        }
    }

    /// Whether the connection is a new one.
    async fn ready(&mut self) -> Result<bool> {
        if let Some(open) = &mut self.open
            && !open.sender.is_closed()
            && open.sender.ready().await.is_ok()
        {
            return Ok(false);
        }
        self.open = None;
        let open = tokio::time::timeout(self.target.connect_timeout, self.connect())
            .await
            .map_err(|_| {
                network(format!(
                    "no answer from {} within {} s",
                    self.place(),
                    self.target.connect_timeout.as_secs()
                ))
            })??;
        self.open = Some(open);
        Ok(true)
    }

    async fn connect(&mut self) -> Result<Open> {
        let tcp = TcpStream::connect((self.target.host.as_str(), self.target.port))
            .await
            .map_err(|err| network(format!("cannot reach {}: {err}", self.place())))?;
        let _ = tcp.set_nodelay(true);
        let seen = Arc::new(Seen::default());
        let (sender, task) = match &self.target.tls {
            None => {
                self.tls = None;
                handshake(Recorded::new(tcp, seen.clone())).await?
            }
            Some((config, name)) => {
                let stream = TlsConnector::from(config.clone())
                    .connect(name.clone(), tcp)
                    .await
                    .map_err(tls_failed)?;
                self.tls = Some(qd_driver::tls::info(stream.get_ref().1, self.target.mode));
                handshake(Recorded::new(stream, seen.clone())).await?
            }
        };
        Ok(Open { sender, task, seen })
    }

    fn request(
        &self,
        method: &Method,
        path: &str,
        body: Option<&[u8]>,
    ) -> Result<hyper::Request<Full<Bytes>>> {
        let mut request = hyper::Request::builder()
            .method(method.clone())
            .uri(path)
            .header(header::HOST, self.host_header())
            .header(header::USER_AGENT, "querydo")
            .header(header::ACCEPT, "application/json");
        if body.is_some() {
            request = request.header(header::CONTENT_TYPE, "application/json");
        }
        if let Some(key) = &self.key {
            let mut value = HeaderValue::from_str(key.expose_secret()).map_err(|_| {
                Error::InvalidConfig("the API key holds characters a header cannot carry".into())
            })?;
            value.set_sensitive(true);
            request = request.header("api-key", value);
        }
        request
            .body(Full::new(Bytes::copy_from_slice(body.unwrap_or_default())))
            .map_err(|err| Error::InvalidConfig(format!("cannot write the request: {err}")))
    }

    fn host_header(&self) -> String {
        let host = &self.target.host;
        if host.contains(':') {
            format!("[{host}]:{}", self.target.port)
        } else {
            format!("{host}:{}", self.target.port)
        }
    }

    fn place(&self) -> String {
        self.host_header()
    }

    fn explain(&self, failure: Failure, first: &[u8], fresh: bool) -> Error {
        if fresh && speaks_tls(first) {
            return other("the server does not speak plain HTTP on this port; it may need TLS");
        }
        if fresh && speaks_http2(first) {
            return other(format!(
                "{} is the gRPC port of Qdrant; querydo uses the HTTP port, usually 6333",
                self.target.port
            ));
        }
        match failure {
            Failure::Hyper(err) if err.is_parse() => other(format!(
                "the server at {} does not answer as HTTP/1.1",
                self.place()
            )),
            Failure::Body(err) if err.is::<LengthLimitError>() => {
                Error::Unsupported(format!("answers over {} MB", MOST_BYTES / 1024 / 1024))
            }
            failure if failure.closed() => Error::ConnectionLost {
                message: "the server closed the connection".into(),
            },
            Failure::Hyper(err) => Error::ConnectionLost {
                message: err.to_string(),
            },
            Failure::Body(err) => Error::ConnectionLost {
                message: err.to_string(),
            },
        }
    }
}

async fn exchange(
    sender: &mut SendRequest<Full<Bytes>>,
    request: hyper::Request<Full<Bytes>>,
) -> std::result::Result<Answer, Failure> {
    let response = sender.send_request(request).await.map_err(Failure::Hyper)?;
    let status = response.status();
    let body = Limited::new(response.into_body(), MOST_BYTES)
        .collect()
        .await
        .map_err(Failure::Body)?
        .to_bytes();
    Ok(Answer { status, body })
}

async fn handshake<T>(io: Recorded<T>) -> Result<(SendRequest<Full<Bytes>>, JoinHandle<()>)>
where
    T: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (sender, connection) = http1::handshake(TokioIo::new(io))
        .await
        .map_err(|err| network(err.to_string()))?;
    let task = tokio::spawn(async move {
        let _ = connection.await;
    });
    Ok((sender, task))
}

/// A TLS record: an alert or a handshake, version 3.x.
fn speaks_tls(first: &[u8]) -> bool {
    first.len() >= 3 && matches!(first[0], 0x15 | 0x16) && first[1] == 0x03
}

/// An HTTP/2 SETTINGS or GOAWAY frame on stream 0: what a gRPC server sends first.
fn speaks_http2(first: &[u8]) -> bool {
    first.len() >= 9 && matches!(first[3], 0x04 | 0x07) && first[5..9] == [0, 0, 0, 0]
}

fn tls_failed(err: io::Error) -> Error {
    let found = err
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<rustls::Error>());
    match found {
        // What came back is no TLS: a plain HTTP server answering the hello with 400.
        Some(rustls::Error::InvalidMessage(_)) => qd_driver::tls::no_tls(),
        Some(found) => qd_driver::tls::handshake_error(found),
        None if err.kind() == io::ErrorKind::UnexpectedEof => qd_driver::tls::no_tls(),
        None => network(err.to_string()),
    }
}

fn network(message: String) -> Error {
    Error::Connect {
        kind: ConnectErrorKind::Network,
        message,
    }
}

fn other(message: impl Into<String>) -> Error {
    Error::Connect {
        kind: ConnectErrorKind::Other,
        message: message.into(),
    }
}

struct Recorded<T> {
    inner: T,
    seen: Arc<Seen>,
}

impl<T> Recorded<T> {
    fn new(inner: T, seen: Arc<Seen>) -> Self {
        Self { inner, seen }
    }
}

impl<T: AsyncRead + Unpin> AsyncRead for Recorded<T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        let poll = Pin::new(&mut self.inner).poll_read(cx, buf);
        if let Poll::Ready(Ok(())) = &poll {
            self.seen.note(&buf.filled()[before..]);
        }
        poll
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for Recorded<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_cannot_change_the_path() {
        let id = PointId::Number(7);
        for (name, path) in [
            ("products", "/collections/products/points/7"),
            ("a#b", "/collections/a%23b/points/7"),
            ("50%", "/collections/50%25/points/7"),
            ("../x", "/collections/..%2Fx/points/7"),
            ("x?y=1", "/collections/x%3Fy%3D1/points/7"),
            (
                "žlutý kůň",
                "/collections/%C5%BElut%C3%BD%20k%C5%AF%C5%88/points/7",
            ),
        ] {
            let (method, found, body) = Request::Point(name, &id).parts().unwrap();
            assert_eq!((method, found.as_str(), body), (Method::GET, path, None));
        }
    }

    #[test]
    fn first_bytes_tell_tls_and_grpc_apart() {
        assert!(speaks_tls(b"\x15\x03\x03\x00\x02\x022"));
        assert!(!speaks_tls(b"HTTP/1.1 200 OK"));
        let settings = b"\x00\x00\x12\x04\x00\x00\x00\x00\x00\x00\x04\x00\x10\x00\x00";
        assert!(speaks_http2(settings));
        assert!(!speaks_http2(b"HTTP/1.1 400 Bad"));
        assert!(!speaks_tls(settings));
    }
}
