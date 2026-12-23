//! MCP over a pair of streams, and the only file that uses `rmcp`: it speaks both lifecycles of the
//! protocol, the one with `initialize` and the one of 2026-07-28 without.

use std::pin::{Pin, pin};
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
    ToolAnnotations,
};
use rmcp::service::{RequestContext, ServerInitializeError};
use rmcp::{ErrorData, RoleServer, ServerHandler, ServiceExt};
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::watch;
use tokio::time::timeout;

use crate::tools::{Call, INSTRUCTIONS, Outcome, Tools, definitions};

/// For the calls under way when the client closes its side: it may still read.
const LAST_ANSWERS: Duration = Duration::from_millis(300);
/// For closing the connections. Claude Code sends `SIGTERM` 100 ms after `SIGINT`, and kills
/// the server 400 ms after that.
const CLOSE: Duration = Duration::from_millis(80);

#[derive(Debug, thiserror::Error)]
#[error("the MCP client did not start the protocol: {0}")]
pub struct ServeError(String);

/// Answers the client until it closes `input` or `stop` ends, then closes every connection. Nothing
/// but MCP messages goes to `output`.
///
/// A read of the real stdin cannot be cancelled, so the shell ends its process after this
/// instead of waiting for its runtime.
pub async fn serve<R, W>(
    tools: Tools,
    input: R,
    output: W,
    stop: impl Future<Output = ()>,
) -> Result<(), ServeError>
where
    R: AsyncRead + Send + Unpin + 'static,
    W: AsyncWrite + Send + Unpin + 'static,
{
    let tools = Arc::new(tools);
    let ended = watch::Sender::new(false);
    let mut input_ended = ended.subscribe();
    let input = Input { input, ended };
    let handler = Handler(Arc::clone(&tools));
    let mut stop = pin!(stop);
    let mut started = Ok(());
    tokio::select! {
        biased;
        () = &mut stop => {}
        running = handler.serve((input, output)) => match running {
            Ok(running) => {
                let mut waiting = pin!(running.waiting());
                tokio::select! {
                    biased;
                    () = &mut stop => {}
                    _ = &mut waiting => {}
                    () = async { let _ = input_ended.wait_for(|ended| *ended).await; } => {
                        let _ = timeout(LAST_ANSWERS, &mut waiting).await;
                    }
                }
            }
            Err(ServerInitializeError::ConnectionClosed(_)) => {}
            Err(error) => started = Err(ServeError(error.to_string())),
        },
    }
    tools.stop();
    let _ = timeout(CLOSE, tools.close()).await;
    started
}

/// The client's side, which says when it ends: `rmcp` then waits seconds for the calls under
/// way, longer than a client does.
struct Input<R> {
    input: R,
    ended: watch::Sender<bool>,
}

impl<R: AsyncRead + Unpin> AsyncRead for Input<R> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let before = buffer.filled().len();
        let read = Pin::new(&mut self.input).poll_read(context, buffer);
        let ended = match &read {
            Poll::Ready(Ok(())) => buffer.filled().len() == before && buffer.remaining() > 0,
            Poll::Ready(Err(_)) => true,
            Poll::Pending => false,
        };
        if ended {
            self.ended.send_replace(true);
        }
        read
    }
}

struct Handler(Arc<Tools>);

impl ServerHandler for Handler {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("querydo", env!("CARGO_PKG_VERSION")))
            .with_instructions(INSTRUCTIONS)
    }

    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let tools = definitions().map(|definition| {
            let Value::Object(arguments) = definition.arguments else {
                unreachable!("a schema is an object");
            };
            let annotations = ToolAnnotations::new()
                .read_only(true)
                .destructive(false)
                .idempotent(true)
                .open_world(false);
            Tool::new(definition.name, definition.description, Arc::new(arguments))
                .with_annotations(annotations)
        });
        Ok(ListToolsResult::with_all_items(tools.into()))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let client = context.client_info();
        let call = Call {
            tool: request.name.into_owned(),
            arguments: request.arguments.unwrap_or_default(),
            client: client.map(|client| format!("{} {}", client.name, client.version)),
        };
        let answer = self.0.call(call, context.ct.cancelled()).await;
        let content = vec![ContentBlock::text(answer.text)];
        let result = match answer.outcome {
            Outcome::Error => CallToolResult::error(content),
            Outcome::Ok | Outcome::NotChecked | Outcome::Cancelled => {
                CallToolResult::success(content)
            }
        };
        Ok(result.into())
    }
}
