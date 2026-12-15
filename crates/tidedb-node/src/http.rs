//! HTTP serve loop with two ways to stop:
//!
//! * graceful (`stop` token): stop accepting, let in-flight requests finish within the drain
//!   timeout, then close;
//! * crash (abort the returned task): every connection task is dropped at once, the way a
//!   killed process would drop them. The in-process test cluster relies on this.
//!
//! With TLS, each connection finishes its TLS handshake in its own task, within
//! [`HANDSHAKE_TIMEOUT`], so a slow or silent client cannot hold up the accept loop.

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use hyper::server::conn::http1;
use hyper_util::rt::TokioIo;
use hyper_util::service::TowerToHyperService;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpListener;
use tokio::task::{JoinHandle, JoinSet};
use tokio_rustls::TlsAcceptor;
use tokio_util::sync::CancellationToken;
use tracing::Instrument;

use crate::metrics::Metrics;

/// Time a client has to complete the TLS handshake after connecting.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// TLS for one listener: the acceptor, and where to count failed handshakes.
pub struct TlsServer {
    pub acceptor: TlsAcceptor,
    /// `client` or `peer`, the `api` label of `tidedb_tls_handshake_failures_total`.
    pub api: &'static str,
    pub metrics: Arc<Metrics>,
}

pub fn serve(
    listener: TcpListener,
    router: Router,
    tls: Option<TlsServer>,
    stop: CancellationToken,
    drain: Duration,
    span: tracing::Span,
) -> JoinHandle<()> {
    tokio::spawn(accept_loop(listener, router, tls.map(Arc::new), stop, drain).instrument(span))
}

async fn accept_loop(
    listener: TcpListener,
    router: Router,
    tls: Option<Arc<TlsServer>>,
    stop: CancellationToken,
    drain: Duration,
) {
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            _ = stop.cancelled() => break,
            Some(_) = connections.join_next(), if !connections.is_empty() => {}
            accepted = listener.accept() => match accepted {
                Ok((stream, remote)) => {
                    let _ = stream.set_nodelay(true);
                    let router = router.clone();
                    let stop = stop.clone();
                    let tls = tls.clone();
                    connections.spawn(async move {
                        let Some(tls) = tls else {
                            return serve_connection(stream, router, stop).await;
                        };
                        let handshake = tokio::time::timeout(HANDSHAKE_TIMEOUT, tls.acceptor.accept(stream));
                        let error = tokio::select! {
                            _ = stop.cancelled() => return,
                            done = handshake => match done {
                                Ok(Ok(stream)) => return serve_connection(stream, router, stop).await,
                                Ok(Err(e)) => e.to_string(),
                                Err(_) => format!("no handshake within {HANDSHAKE_TIMEOUT:?}"),
                            },
                        };
                        // Normal noise on an exposed port (scanners, plain HTTP): debug level.
                        tracing::debug!(api = tls.api, %remote, error, "TLS handshake failed");
                        tls.metrics.tls_handshake_failures.inc(&[tls.api]);
                    }.in_current_span());
                }
                Err(e) => {
                    tracing::warn!(error = %e, "accept failed");
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            },
        }
    }
    drop(listener);
    let drained = tokio::time::timeout(drain, async {
        while connections.join_next().await.is_some() {}
    })
    .await;
    if drained.is_err() {
        tracing::warn!(
            remaining = connections.len(),
            "drain timeout reached; closing remaining connections"
        );
    }
}

/// Serves HTTP/1.1 on one connection, plain or TLS, until it closes or the server stops.
async fn serve_connection<S>(stream: S, router: Router, stop: CancellationToken)
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let service = TowerToHyperService::new(router);
    let conn = http1::Builder::new().serve_connection(TokioIo::new(stream), service);
    let mut conn = std::pin::pin!(conn);
    tokio::select! {
        _ = conn.as_mut() => {}
        _ = stop.cancelled() => {
            conn.as_mut().graceful_shutdown();
            let _ = conn.as_mut().await;
        }
    }
}
