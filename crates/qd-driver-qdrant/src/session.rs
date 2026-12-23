use std::sync::Arc;

use qd_core::{
    CollectionInfo, ConnectErrorKind, ConnectionConfig, Error, MapQuery, Neighbours, Point,
    PointFilter, PointId, PointQuery, Result, ServerInfo,
};
use qd_driver::{BoxFuture, Canceller, Execution, PointSession};
use secrecy::SecretString;
use serde::Deserialize;
use tokio::sync::watch;

use crate::answer::{self, parse};
use crate::body;
use crate::http::{Http, Request};
use crate::map;
use crate::read::{Points, and, filter_text, has_sort_value, payload_of, raw};

/// The oldest Qdrant with `points/query`, which finds similar points.
pub(crate) const OLDEST: (u64, u64, u64) = (1, 10, 0);

pub(crate) struct QdrantSession {
    http: Http,
    server: ServerInfo,
    cancel: Arc<Cancel>,
}

struct Cancel(watch::Sender<u64>);

impl Canceller for Cancel {
    fn cancel(&self) -> BoxFuture<'_, Result<()>> {
        self.0.send_modify(|count| *count = count.wrapping_add(1));
        Box::pin(async { Ok(()) })
    }
}

impl QdrantSession {
    /// `GET /` for the version, then `GET /collections`: the first answers whatever the key.
    pub async fn connect(config: &ConnectionConfig, secret: Option<&SecretString>) -> Result<Self> {
        let target = crate::target(config)?;
        let (cancel, cancels) = watch::channel(0);
        let mut http = Http::new(target, secret.cloned(), cancels);
        let keyed = http.keyed();
        let found = http.send(Request::Version).await.map_err(connecting)?;
        if !found.status.is_success() {
            return Err(answer::refused(&found, keyed));
        }
        let version = answer::version(&found)?.ok_or_else(|| {
            other(format!(
                "the server at port {} answers HTTP but is not Qdrant",
                http.port()
            ))
        })?;
        if crate::version(&version).is_some_and(|found| found < OLDEST) {
            return Err(other(format!(
                "this server runs Qdrant {version}; querydo needs 1.10 or newer"
            )));
        }
        let listed = http.send(Request::Collections).await.map_err(connecting)?;
        answer::result(&listed, keyed)?;
        let server = ServerInfo {
            product: "Qdrant".into(),
            version,
            tls: http.tls.clone(),
        };
        Ok(Self {
            http,
            server,
            cancel: Arc::new(Cancel(cancel)),
        })
    }

    async fn count_text(&mut self, collection: &str, filter: Option<&str>) -> Result<u64> {
        #[derive(Deserialize)]
        struct Counted {
            count: u64,
        }
        let filter = filter.map(raw).transpose()?;
        let request = body::Count {
            filter: filter.as_deref(),
            exact: true,
        };
        let found = self.http.send(Request::Count(collection, &request)).await?;
        let counted: Counted = parse(answer::result(&found, self.http.keyed())?.get())?;
        Ok(counted.count)
    }
}

/// Before the session exists, a dropped connection means the server could not be reached.
fn connecting(error: Error) -> Error {
    match error {
        Error::ConnectionLost { message } => Error::Connect {
            kind: ConnectErrorKind::Network,
            message,
        },
        other => other,
    }
}

fn other(message: String) -> Error {
    Error::Connect {
        kind: ConnectErrorKind::Other,
        message,
    }
}

impl PointSession for QdrantSession {
    fn server(&self) -> &ServerInfo {
        &self.server
    }

    fn canceller(&self) -> Arc<dyn Canceller> {
        self.cancel.clone()
    }

    fn collections(&mut self) -> BoxFuture<'_, Result<Vec<String>>> {
        Box::pin(async move {
            let found = self.http.send(Request::Collections).await?;
            answer::collections(answer::result(&found, self.http.keyed())?)
        })
    }

    fn collection<'a>(&'a mut self, name: &'a str) -> BoxFuture<'a, Result<CollectionInfo>> {
        Box::pin(async move {
            let found = self.http.send(Request::Collection(name)).await?;
            answer::collection(name, answer::result(&found, self.http.keyed())?)
        })
    }

    fn count<'a>(
        &'a mut self,
        collection: &'a str,
        filter: Option<&'a PointFilter>,
    ) -> BoxFuture<'a, Result<u64>> {
        Box::pin(async move {
            let filter = filter_text(filter)?;
            self.count_text(collection, filter.as_deref()).await
        })
    }

    fn left_out<'a>(
        &'a mut self,
        info: &'a CollectionInfo,
        query: &'a PointQuery,
    ) -> BoxFuture<'a, Result<u64>> {
        Box::pin(async move {
            let Some(order) = &query.order else {
                return Ok(0);
            };
            if query.similar.is_some() {
                return Ok(0);
            }
            let filter = filter_text(query.filter.as_ref())?;
            let all = self.count_text(&info.name, filter.as_deref()).await?;
            let sorted = and(filter.as_deref(), &has_sort_value(info, &order.key));
            let kept = self.count_text(&info.name, Some(&sorted)).await?;
            Ok(all.saturating_sub(kept))
        })
    }

    fn read<'a>(
        &'a mut self,
        info: &'a CollectionInfo,
        query: &'a PointQuery,
    ) -> BoxFuture<'a, Result<Box<dyn Execution + 'a>>> {
        Box::pin(async move {
            let points = Points::start(&mut self.http, info, query).await?;
            Ok(Box::new(points) as Box<dyn Execution + 'a>)
        })
    }

    fn point<'a>(
        &'a mut self,
        collection: &'a str,
        id: &'a PointId,
        with_vectors: bool,
    ) -> BoxFuture<'a, Result<Option<Point>>> {
        Box::pin(async move {
            if !with_vectors {
                return payload_of(&mut self.http, collection, id).await;
            }
            let found = self.http.send(Request::Point(collection, id)).await?;
            if found.status.as_u16() == 404 {
                return match answer::refused(&found, self.http.keyed()) {
                    Error::Database(error) if error.message.contains("Collection `") => {
                        Err(Error::Database(error))
                    }
                    _ => Ok(None),
                };
            }
            answer::point(answer::result(&found, self.http.keyed())?).map(Some)
        })
    }

    fn neighbours<'a>(
        &'a mut self,
        info: &'a CollectionInfo,
        query: &'a MapQuery,
        limit: usize,
    ) -> BoxFuture<'a, Result<Neighbours>> {
        Box::pin(map::neighbours(
            &mut self.http,
            &self.server,
            info,
            query,
            limit,
        ))
    }

    fn missing_vector<'a>(&'a mut self, query: &'a MapQuery) -> BoxFuture<'a, Result<Option<u64>>> {
        Box::pin(map::missing_vector(&mut self.http, &self.server, query))
    }

    fn payloads<'a>(
        &'a mut self,
        collection: &'a str,
        ids: &'a [PointId],
        page: usize,
    ) -> BoxFuture<'a, Result<Vec<String>>> {
        Box::pin(map::payloads(&mut self.http, collection, ids, page))
    }

    fn close(mut self: Box<Self>) -> BoxFuture<'static, Result<()>> {
        self.http.close();
        Box::pin(async { Ok(()) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dropped_connections_before_the_session_are_network_errors() {
        assert_eq!(
            connecting(Error::ConnectionLost {
                message: "the server closed the connection".into()
            }),
            Error::Connect {
                kind: ConnectErrorKind::Network,
                message: "the server closed the connection".into()
            }
        );
        assert_eq!(connecting(Error::Cancelled), Error::Cancelled);
    }
}
