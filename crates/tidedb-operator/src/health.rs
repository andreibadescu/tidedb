//! The operator's health endpoints, for the kubelet's liveness and readiness probes.
//!
//! In plain words: Kubernetes asks two questions. *Is it alive?* If not, it restarts the
//! container. *Is it ready?* If not, it shows the pod as not ready (`kubectl get deployment`,
//! `helm --wait`). The operator answers from what its reconcile passes report:
//!
//! - `GET /health/live`: 200 unless a pass has been running for longer than the stuck limit
//!   ([`STUCK_AFTER`]). A pass normally takes milliseconds, so one that runs for minutes is
//!   stuck, and a restart is safe (each pass starts from what it reads).
//! - `GET /health/ready`: 200 when the latest finished pass succeeded; 503 before the first pass
//!   has finished and after a failed one, with the error.
//!
//! Liveness never looks at the nodes or the API server: restarting the operator would not fix
//! them, and the TideDBCluster's status already says what blocks it.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::get;

/// How long a pass may run before the operator counts as stuck.
pub const STUCK_AFTER: Duration = Duration::from_secs(300);

#[derive(Default)]
struct Passes {
    /// When the running pass started.
    running_since: Option<Instant>,
    /// How the latest finished pass ended.
    last: Option<Result<(), String>>,
}

/// What the reconcile passes report, shared with the HTTP endpoints.
pub struct Health {
    passes: Mutex<Passes>,
    stuck_after: Duration,
}

/// A running pass. Dropping it (even without [`Pass::finish`], when the pass's future is
/// dropped) clears the running mark.
pub struct Pass<'a> {
    health: &'a Health,
}

impl Pass<'_> {
    /// Records how the pass ended.
    pub fn finish(self, result: Result<(), String>) {
        self.health.passes.lock().unwrap().last = Some(result);
    }
}

impl Drop for Pass<'_> {
    fn drop(&mut self) {
        self.health.passes.lock().unwrap().running_since = None;
    }
}

impl Health {
    /// `stuck_after` is [`STUCK_AFTER`] except in tests.
    pub fn new(stuck_after: Duration) -> Self {
        Self {
            passes: Mutex::new(Passes::default()),
            stuck_after,
        }
    }

    pub fn start_pass(&self) -> Pass<'_> {
        self.passes.lock().unwrap().running_since = Some(Instant::now());
        Pass { health: self }
    }

    /// `Err` with the reason when a pass has been running for longer than the stuck limit.
    pub fn live(&self) -> Result<(), String> {
        match self.passes.lock().unwrap().running_since {
            Some(since) if since.elapsed() > self.stuck_after => Err(format!(
                "a reconcile pass has been running for {} s (limit {} s)",
                since.elapsed().as_secs(),
                self.stuck_after.as_secs()
            )),
            _ => Ok(()),
        }
    }

    /// `Err` with the reason before the first pass has finished and after a failed pass.
    pub fn ready(&self) -> Result<(), String> {
        match &self.passes.lock().unwrap().last {
            None => Err("no reconcile pass has finished yet".into()),
            Some(Ok(())) => Ok(()),
            Some(Err(e)) => Err(format!("the last reconcile pass failed: {e}")),
        }
    }
}

fn answer(result: Result<(), String>, ok: &'static str) -> (StatusCode, String) {
    match result {
        Ok(()) => (StatusCode::OK, format!("{ok}\n")),
        Err(e) => (StatusCode::SERVICE_UNAVAILABLE, format!("{e}\n")),
    }
}

/// The routes `/health/live` and `/health/ready`.
pub fn router(health: Arc<Health>) -> Router {
    Router::new()
        .route(
            "/health/live",
            get(|State(h): State<Arc<Health>>| async move { answer(h.live(), "live") }),
        )
        .route(
            "/health/ready",
            get(|State(h): State<Arc<Health>>| async move { answer(h.ready(), "ready") }),
        )
        .with_state(health)
}

/// Serves the health endpoints on `listener` until the process ends.
pub async fn serve(listener: tokio::net::TcpListener, health: Arc<Health>) -> std::io::Result<()> {
    axum::serve(listener, router(health)).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ready_follows_the_last_pass() {
        let h = Health::new(STUCK_AFTER);
        assert_eq!(
            h.ready(),
            Err("no reconcile pass has finished yet".to_string())
        );
        let pass = h.start_pass();
        assert!(h.ready().is_err(), "a running first pass is not ready yet");
        pass.finish(Ok(()));
        assert_eq!(h.ready(), Ok(()));
        h.start_pass()
            .finish(Err("tidedbclusters \"tidedb\" not found".into()));
        assert_eq!(
            h.ready(),
            Err("the last reconcile pass failed: tidedbclusters \"tidedb\" not found".into())
        );
        // A running pass keeps the previous answer until it ends.
        let pass = h.start_pass();
        assert!(h.ready().is_err());
        pass.finish(Ok(()));
        assert_eq!(h.ready(), Ok(()));
        assert_eq!(h.live(), Ok(()));
    }

    #[test]
    fn a_stuck_pass_fails_liveness_until_it_ends() {
        let h = Health::new(Duration::from_millis(50));
        assert_eq!(h.live(), Ok(()), "no pass yet");
        let pass = h.start_pass();
        assert_eq!(h.live(), Ok(()), "a pass that just started");
        std::thread::sleep(Duration::from_millis(80));
        let stuck = h.live().unwrap_err();
        assert!(stuck.contains("has been running for"), "{stuck}");
        // Dropped without finishing (its future was dropped): no longer running.
        drop(pass);
        assert_eq!(h.live(), Ok(()));
        assert!(h.ready().is_err(), "a dropped pass reports no result");
    }
}
