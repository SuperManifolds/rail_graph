//! The MCP HTTP server: streamable HTTP on 127.0.0.1 behind a bearer token.

use std::future::Future;
use std::net::{Ipv4Addr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use tokio_util::sync::CancellationToken;

use super::auth::{self, SharedToken};
use super::presence::Presence;
use super::read_tools::{AgentServer, ConflictRuns};
use crate::file_access::SharedRoots;
use crate::project_state::ProjectState;

/// Path of the MCP endpoint.
pub const MCP_PATH: &str = "/mcp";
/// Longest wait for a stopped server to close its listener.
const STOP_TIMEOUT: Duration = Duration::from_secs(5);

/// A running server. Dropping the handle does not stop it; call
/// [`Self::stop_and_wait`].
pub struct ServerHandle {
    cancel: CancellationToken,
    pub addr: SocketAddr,
    task: tauri::async_runtime::JoinHandle<()>,
}

impl ServerHandle {
    /// Stop the server and wait until it has closed its listener, so its
    /// port can be bound again, or until `STOP_TIMEOUT` has passed.
    pub async fn stop_and_wait(self) {
        self.cancel.cancel();
        let mut task = self.task;
        let mut timeout = tauri::async_runtime::spawn_blocking(|| std::thread::sleep(STOP_TIMEOUT));
        std::future::poll_fn(|cx| {
            let stopped = Pin::new(&mut task).poll(cx).is_ready();
            if stopped || Pin::new(&mut timeout).poll(cx).is_ready() {
                return Poll::Ready(());
            }
            Poll::Pending
        })
        .await;
    }
}

/// Build the HTTP router: the MCP service behind the bearer-token check.
/// Stateless JSON responses; browser `Origin` headers are rejected and only
/// loopback `Host` headers are accepted.
fn router(
    state: Arc<ProjectState>,
    roots: SharedRoots,
    presence: Arc<Presence>,
    token: SharedToken,
    cancel: &CancellationToken,
) -> axum::Router {
    let config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_sse_keep_alive(None)
        .with_cancellation_token(cancel.child_token())
        .enforce_origin_validation();
    let conflict_runs = Arc::new(ConflictRuns::default());
    let service: StreamableHttpService<AgentServer, LocalSessionManager> = StreamableHttpService::new(
        move || {
            Ok(AgentServer::new(
                Arc::clone(&state),
                roots.clone(),
                Arc::clone(&presence),
            )
            .with_conflict_runs(Arc::clone(&conflict_runs)))
        },
        Arc::new(LocalSessionManager::default()),
        config,
    );
    axum::Router::new()
        .route_service(MCP_PATH, service)
        .layer(axum::middleware::from_fn_with_state(token, auth::require_bearer))
}

/// Bind `127.0.0.1:port` (0 picks a free port) and serve until stopped.
/// File tools may use only the folders in `roots`; UI tools reach the
/// windows through `presence`. Requests must carry `token`, read on every
/// request, so a new token takes effect at once.
///
/// # Errors
/// When the port cannot be bound.
pub async fn start(
    state: Arc<ProjectState>,
    roots: SharedRoots,
    presence: Arc<Presence>,
    port: u16,
    token: SharedToken,
) -> Result<ServerHandle, String> {
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port))
        .await
        .map_err(|e| format!("Could not listen on 127.0.0.1:{port}: {e}"))?;
    let addr = listener
        .local_addr()
        .map_err(|e| format!("Could not read the bound address: {e}"))?;
    let cancel = CancellationToken::new();
    let app = router(state, roots, presence, token, &cancel);
    let shutdown = cancel.clone();
    let task = tauri::async_runtime::spawn(async move {
        let result = axum::serve(listener, app)
            .with_graceful_shutdown(async move { shutdown.cancelled_owned().await })
            .await;
        if let Err(e) = result {
            log::error!("Agent API server stopped: {e}");
        }
    });
    log::info!("Agent API listening on http://{addr}{MCP_PATH}");
    Ok(ServerHandle { cancel, addr, task })
}
