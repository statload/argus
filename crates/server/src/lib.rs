//! Argus HTTP server: ingest, artifact upload, query API and the static dashboard.

pub mod artifacts;
pub mod auth;
pub mod causal;
pub mod commits;
pub mod coverage;
pub mod dependencies;
pub mod diagnose;
pub mod error;
pub mod flags;
pub mod flows;
pub mod grouping;
pub mod handoff;
pub mod ingest;
pub mod insight;
pub mod jobs;
pub mod mcp;
pub mod metrics;
pub mod monitoring;
pub mod noise;
pub mod noise_view;
pub mod outcomes;
pub mod priority;
pub mod query;
pub mod quota;
pub mod ratelimit;
pub mod repro;
pub mod session;
pub mod symbolicate;
pub mod symbolication_report;
pub mod traffic;
pub mod triage;

use argus_blobstore::BlobStore;
use argus_storage_postgres::Db;
use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::routing::{get, post, put};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub bind: SocketAddr,
    /// Directory with the built dashboard (index.html + assets). Optional.
    pub dashboard_dir: Option<PathBuf>,
    /// Sustained accepted events per second per project, and burst size.
    pub ingest_rate_per_sec: f64,
    pub ingest_burst: f64,
    /// Ingest answers 503 (backpressure) while more jobs than this are queued.
    pub max_queued_jobs: i64,
    /// `Secure` cookie attribute; disable only for plain-HTTP local development.
    pub secure_cookies: bool,
    /// Path of the `argus` binary. When set, uploaded artifacts are parsed in a separate,
    /// time-limited child process (`argus check-artifact`) instead of inside the server, so a
    /// hostile or pathological file can at worst kill that child.
    pub artifact_checker: Option<PathBuf>,
    /// Wall-clock limit for validating one uploaded artifact.
    pub artifact_check_timeout_secs: u64,
    /// Accept plain-http alert webhook URLs (development/tests only).
    pub allow_insecure_webhooks: bool,
    /// SMTP is configured for the deployment, so `email` alert rules can be delivered.
    /// Without it such rules are refused at creation instead of failing silently later.
    pub email_enabled: bool,
    /// Whether a triage model provider is configured for the deployment, and which models have
    /// a price. Without a provider, enabling triage for a project is refused.
    pub triage: triage::Availability,
    /// How often an ingest transaction may write one release scope's traffic row; batches in
    /// between are counted in memory (`traffic`). Zero writes with every batch: exact at every
    /// commit, but concurrent batches of one release then wait for each other.
    pub release_traffic_interval_secs: f64,
    /// Public base URL (`https://argus.example.com`). When set, the server also serves the
    /// remote MCP endpoint `/mcp` and the OAuth authorization server for it (docs/adr/0018).
    pub mcp_public_url: Option<String>,
    /// Take the client address for per-address limits (sign-in, OAuth registration) from the
    /// last `X-Forwarded-For` entry. Only behind a reverse proxy that sets it and is the only way
    /// to reach the server (the shipped Caddy does): otherwise a client could name any address.
    /// Without it, behind a proxy every client has the proxy's address and shares one bucket.
    pub trust_forwarded_for: bool,
}

impl Default for ServerConfig {
    fn default() -> Self {
        ServerConfig {
            bind: "127.0.0.1:8787".parse().expect("static addr"),
            dashboard_dir: None,
            ingest_rate_per_sec: 200.0,
            ingest_burst: 2000.0,
            max_queued_jobs: 500_000,
            secure_cookies: true,
            artifact_checker: None,
            artifact_check_timeout_secs: 120,
            allow_insecure_webhooks: false,
            email_enabled: false,
            triage: triage::Availability::default(),
            release_traffic_interval_secs: 1.0,
            mcp_public_url: None,
            trust_forwarded_for: false,
        }
    }
}

pub struct AppState {
    pub db: Db,
    pub blobs: BlobStore,
    pub config: ServerConfig,
    pub metrics: metrics::Metrics,
    pub keys: auth::KeyCache,
    pub limiter: ratelimit::Limiter,
    pub login_limiter: ratelimit::Limiter,
    pub backpressure: ratelimit::Backpressure,
    /// Per-project quotas, sampling and the drop counters they produce.
    pub quota: quota::Quota,
    /// What ingest turned away per project, and the newest per-event answers (docs/adr/0022).
    pub ledger: diagnose::ledger::IngestLedger,
    /// Release traffic counted by ingest and not yet written to `release_scopes`.
    pub traffic: traffic::ReleaseTraffic,
    /// Remote MCP endpoint and its OAuth state; `None` when it is off.
    pub mcp: Option<mcp::Remote>,
    /// Ingest committed new jobs: workers are told through `NOTIFY`, outside the ingest
    /// transaction and coalesced (see [`notify_workers`]).
    pub jobs_wake: Arc<tokio::sync::Notify>,
}

pub type SharedState = Arc<AppState>;

pub fn build_state(db: Db, blobs: BlobStore, config: ServerConfig) -> SharedState {
    Arc::new(AppState {
        limiter: ratelimit::Limiter::new(config.ingest_rate_per_sec, config.ingest_burst),
        // 10 attempts burst, one more every 30 s, per client address + e-mail.
        login_limiter: ratelimit::Limiter::new(1.0 / 30.0, 10.0),
        backpressure: ratelimit::Backpressure::default(),
        quota: quota::Quota::default(),
        ledger: diagnose::ledger::IngestLedger::default(),
        // Negative or non-finite settings mean "no deferral".
        traffic: traffic::ReleaseTraffic::new(std::time::Duration::try_from_secs_f64(config.release_traffic_interval_secs).unwrap_or_default()),
        mcp: config.mcp_public_url.as_deref().map(|url| mcp::Remote::new(url).unwrap_or_else(|e| panic!("invalid public URL for remote MCP: {e}"))),
        db,
        blobs,
        config,
        metrics: metrics::Metrics::default(),
        keys: auth::KeyCache::default(),
        jobs_wake: Arc::new(tokio::sync::Notify::new()),
    })
}

/// Tells the workers that ingest committed new jobs (docs/adr/0019 §2). Not in the ingest
/// transaction: a transaction that issues `NOTIFY` takes a cluster-wide lock at commit, which
/// would serialize every ingest commit. Bursts coalesce into one `NOTIFY` per round trip, and a
/// lost one costs at most the workers' poll interval.
async fn notify_workers(state: SharedState) {
    loop {
        state.jobs_wake.notified().await;
        if let Err(e) = state.db.wake_workers(argus_storage_postgres::jobs::WAKE_INGEST).await {
            tracing::debug!(error = %e, "could not notify workers; they find the jobs by polling");
        }
    }
}

pub fn router(state: SharedState) -> Router {
    let ingest = Router::new()
        .route("/v1/events", post(ingest::post_events).options(ingest::preflight))
        .layer(DefaultBodyLimit::max(argus_domain::limits::MAX_REQUEST_COMPRESSED));

    let artifacts = Router::new()
        .route("/v1/artifact-sets", post(artifacts::create_set).layer(DefaultBodyLimit::max(argus_domain::limits::MAX_MANIFEST_BYTES)))
        .route("/v1/artifact-sets/{set_id}", get(artifacts::get_set))
        .route("/v1/artifact-sets/{set_id}/finalize", post(artifacts::finalize))
        .route("/v1/artifact-sets/{set_id}/files/{sha256}", put(artifacts::put_file).layer(DefaultBodyLimit::disable()));

    let mut app = Router::new()
        .route("/health", get(metrics::health))
        .route("/ready", get(metrics::ready))
        .route("/metrics", get(metrics::prometheus))
        .merge(ingest)
        .merge(artifacts)
        .merge(commits::api::upload_router())
        .nest("/api/v1", query::router().merge(session::router()).merge(mcp::connections::router()))
        .merge(mcp::router(&state));

    if let Some(dir) = &state.config.dashboard_dir {
        let index = dir.join("index.html");
        app = app.fallback_service(tower_http::services::ServeDir::new(dir).fallback(tower_http::services::ServeFile::new(index)));
    }
    app.with_state(state)
}

pub async fn serve(state: SharedState) -> anyhow::Result<()> {
    let listener = tokio::net::TcpListener::bind(state.config.bind).await.map_err(|e| anyhow::anyhow!("cannot listen on {}: {e}", state.config.bind))?;
    serve_on(listener, state).await
}

/// Serves on an already bound listener (tests bind port 0).
pub async fn serve_on(listener: tokio::net::TcpListener, state: SharedState) -> anyhow::Result<()> {
    tracing::info!(addr = %listener.local_addr()?, "argus server listening");
    let notifier = tokio::spawn(notify_workers(state.clone()));
    let _stop_notifier = AbortOnDrop(notifier);
    axum::serve(listener, router(state).into_make_service_with_connect_info::<SocketAddr>()).with_graceful_shutdown(shutdown_signal()).await?;
    Ok(())
}

struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

pub async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut s) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            s.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! { _ = ctrl_c => {}, _ = terminate => {} }
}
