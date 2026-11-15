//! `argus` — one binary: server, worker, migrations, bootstrap, artifact upload, doctor, MCP.
//! The fix runner is deliberately NOT in here: it is its own program (`argus-fix-runner`,
//! docs/adr/0010), so the binary that serves data never contains code that drives a repository.

mod client;
mod repro_run;
mod selftest;
mod triage_eval;
mod upload;

use anyhow::{Context, bail};
use argus_blobstore::BlobStore;
use argus_server::ServerConfig;
use argus_storage_postgres::auth::KeyKind;
use argus_storage_postgres::{Db, migrate};
use argus_worker::email::SmtpConfig;
use argus_worker::{Worker, WorkerConfig};
use clap::{Args, Parser, Subcommand};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

#[derive(Parser)]
#[command(name = "argus", version, about = "Agent-native error and session observability")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Args, Clone)]
struct DbArgs {
    /// Runtime connection (role `argus_app`; never an owner/superuser in production).
    #[arg(long, env = "ARGUS_DATABASE_URL", hide_env_values = true)]
    database_url: String,
    #[arg(long, env = "ARGUS_DB_MAX_CONNECTIONS", default_value_t = 16)]
    db_max_connections: u32,
}

#[derive(Args, Clone)]
struct DataArgs {
    /// Private directory for artifact blobs and derived caches.
    #[arg(long, env = "ARGUS_DATA_DIR", default_value = "./data")]
    data_dir: PathBuf,
}

#[derive(Args, Clone)]
struct ServerArgs {
    #[arg(long, env = "ARGUS_BIND", default_value = "127.0.0.1:8787")]
    bind: SocketAddr,
    /// Built dashboard directory (served as a static SPA).
    #[arg(long, env = "ARGUS_DASHBOARD_DIR")]
    dashboard_dir: Option<PathBuf>,
    #[arg(long, env = "ARGUS_INGEST_RATE", default_value_t = 200.0)]
    ingest_rate_per_sec: f64,
    #[arg(long, env = "ARGUS_INGEST_BURST", default_value_t = 2000.0)]
    ingest_burst: f64,
    #[arg(long, env = "ARGUS_MAX_QUEUED_JOBS", default_value_t = 500_000)]
    max_queued_jobs: i64,
    /// Seconds between writes of one release's traffic row from ingest; batches in between are
    /// counted in memory and written with the next one. 0 writes with every batch.
    #[arg(long, env = "ARGUS_RELEASE_TRAFFIC_INTERVAL_SECS", default_value_t = 1.0)]
    release_traffic_interval_secs: f64,
    /// Allow session cookies over plain HTTP (local development only).
    #[arg(long, env = "ARGUS_INSECURE_COOKIES")]
    insecure_cookies: bool,
    /// Serve the remote MCP endpoint `/mcp` (Streamable HTTP) and its OAuth authorization server
    /// under ARGUS_PUBLIC_URL, for claude.ai connectors and Claude Code (docs/adr/0018).
    #[arg(long, env = "ARGUS_MCP_REMOTE")]
    mcp_remote: bool,
    /// The server is reachable only through a reverse proxy that sets X-Forwarded-For (the
    /// shipped Caddy): per-address limits then use the client's address, not the proxy's.
    #[arg(long, env = "ARGUS_TRUST_FORWARDED_FOR")]
    trust_forwarded_for: bool,
}

#[derive(Args, Clone)]
struct WorkerArgs {
    /// Slots of the event lane (non-error events).
    #[arg(long, env = "ARGUS_WORKER_CONCURRENCY", default_value_t = 4)]
    concurrency: usize,
    /// Slots of the symbolication lane (errors and crashes).
    #[arg(long, env = "ARGUS_WORKER_SYMBOLICATION_CONCURRENCY", default_value_t = 2)]
    symbolication_concurrency: usize,
    /// Slots of the alert delivery lane.
    #[arg(long, env = "ARGUS_WORKER_ALERT_CONCURRENCY", default_value_t = 2)]
    alert_concurrency: usize,
    /// Slots of the triage lane (model calls).
    #[arg(long, env = "ARGUS_WORKER_TRIAGE_CONCURRENCY", default_value_t = 1)]
    triage_concurrency: usize,
    /// Slots of the background lane (release evaluation, monitors, causal links, deletions).
    #[arg(long, env = "ARGUS_WORKER_BACKGROUND_CONCURRENCY", default_value_t = 2)]
    background_concurrency: usize,
    #[arg(long, env = "ARGUS_RETENTION_TIMELINE_DAYS", default_value_t = 14)]
    retention_timeline_days: i64,
    #[arg(long, env = "ARGUS_RETENTION_ERROR_DAYS", default_value_t = 30)]
    retention_error_days: i64,
    /// Seconds an outcome expectation without a fulfilment waits after its deadline for evidence
    /// of lost telemetry before it is judged unmet or unknown (docs/adr/0039).
    #[arg(long, env = "ARGUS_OUTCOME_SETTLE_SECS", default_value_t = argus_domain::outcome::DEFAULT_SETTLE_SECS)]
    outcome_settle_secs: f64,
    /// Do not run retention/partition maintenance in this worker.
    #[arg(long)]
    no_maintenance: bool,
}

/// Alert delivery settings. Read by both commands: the server only needs to know whether
/// e-mail is available (to refuse rules it could never deliver), the worker sends.
#[derive(Args, Clone, Default)]
struct AlertArgs {
    /// Public base URL of the dashboard; Slack and e-mail alerts link to the issue through it.
    #[arg(long, env = "ARGUS_PUBLIC_URL")]
    public_url: Option<String>,
    /// SMTP relay for e-mail alerts. Unset: e-mail alert rules are refused; everything else works.
    #[arg(long, env = "ARGUS_SMTP_HOST")]
    smtp_host: Option<String>,
    /// Default: 587 (starttls), 465 (tls), 25 (none).
    /// A string so that an empty variable (what a compose file passes for "not set") means unset.
    #[arg(long, env = "ARGUS_SMTP_PORT")]
    smtp_port: Option<String>,
    #[arg(long, env = "ARGUS_SMTP_USERNAME")]
    smtp_username: Option<String>,
    #[arg(long, env = "ARGUS_SMTP_PASSWORD", hide_env_values = true)]
    smtp_password: Option<String>,
    /// `alerts@example.com` or `Argus <alerts@example.com>`.
    #[arg(long, env = "ARGUS_SMTP_FROM")]
    smtp_from: Option<String>,
    /// starttls (default) | tls | none
    #[arg(long, env = "ARGUS_SMTP_TLS")]
    smtp_tls: Option<String>,
}

impl AlertArgs {
    fn smtp(&self) -> anyhow::Result<Option<SmtpConfig>> {
        let port = match self.smtp_port.as_deref().map(str::trim).filter(|p| !p.is_empty()) {
            Some(p) => Some(p.parse::<u16>().map_err(|_| anyhow::anyhow!("invalid SMTP configuration: ARGUS_SMTP_PORT must be a port number"))?),
            None => None,
        };
        SmtpConfig::from_parts(
            self.smtp_host.as_deref(),
            port,
            self.smtp_username.as_deref(),
            self.smtp_password.as_deref(),
            self.smtp_from.as_deref(),
            self.smtp_tls.as_deref(),
        )
        .map_err(|e| anyhow::anyhow!("invalid SMTP configuration: {e}"))
    }
}

/// Triage agent (docs/adr/0008). Read by both commands: the server refuses to enable triage
/// for a project without a provider key, the worker makes the model calls.
#[derive(Args, Clone, Default)]
struct TriageArgs {
    /// Anthropic API key for the triage agent. Unset: triage is unavailable; everything else works.
    #[arg(long, env = "ARGUS_TRIAGE_ANTHROPIC_API_KEY", hide_env_values = true)]
    triage_anthropic_api_key: Option<String>,
    /// Base URL of the Messages API (default https://api.anthropic.com). https only, except loopback.
    #[arg(long, env = "ARGUS_TRIAGE_ANTHROPIC_BASE_URL")]
    triage_anthropic_base_url: Option<String>,
    /// Workspace of the requests (`anthropic-workspace-id`, e.g. wrkspc_01…). Required by the provider
    /// for an API key that is not scoped to a workspace; a key created for one workspace needs none.
    #[arg(long, env = "ARGUS_TRIAGE_ANTHROPIC_WORKSPACE_ID")]
    triage_anthropic_workspace_id: Option<String>,
    /// Price overrides: JSON `{"<model>": {"input": 2.0, "output": 10.0}}` in USD per million tokens.
    #[arg(long, env = "ARGUS_TRIAGE_PRICES")]
    triage_prices: Option<String>,
    /// Timeout of one model call in seconds (default 300, 10..900).
    /// A string so that an empty variable (what a compose file passes for "not set") means unset.
    #[arg(long, env = "ARGUS_TRIAGE_TIMEOUT_SECS")]
    triage_timeout_secs: Option<String>,
}

impl TriageArgs {
    fn config(&self) -> anyhow::Result<argus_server::triage::EnvConfig> {
        let timeout = match self.triage_timeout_secs.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
            Some(t) => {
                Some(t.parse::<u64>().map_err(|_| anyhow::anyhow!("invalid triage configuration: ARGUS_TRIAGE_TIMEOUT_SECS must be a number of seconds"))?)
            }
            None => None,
        };
        argus_server::triage::EnvConfig::from_parts(argus_server::triage::EnvParts {
            api_key: self.triage_anthropic_api_key.as_deref(),
            base_url: self.triage_anthropic_base_url.as_deref(),
            workspace_id: self.triage_anthropic_workspace_id.as_deref(),
            prices: self.triage_prices.as_deref(),
            timeout_secs: timeout,
        })
        .map_err(|e| anyhow::anyhow!("invalid triage configuration: {e}"))
    }
}

#[derive(Args, Clone)]
struct ApiArgs {
    /// Base URL of the Argus server.
    #[arg(long, env = "ARGUS_URL", default_value = "http://127.0.0.1:8787")]
    url: String,
}

#[derive(Subcommand)]
enum Command {
    /// Apply database migrations (run once per deploy, before server/worker start).
    Migrate {
        /// Owner/migration connection.
        #[arg(long, env = "ARGUS_MIGRATE_DATABASE_URL", hide_env_values = true)]
        migrate_database_url: String,
        /// Also set the login password of the runtime role from ARGUS_APP_DB_PASSWORD.
        #[arg(long)]
        set_app_password: bool,
        /// Change nothing: print how the database compares with this binary as JSON (pending,
        /// unknown = applied by a newer binary, modified) and exit 0 only if migrating is possible.
        #[arg(long, conflicts_with = "set_app_password")]
        plan: bool,
    },
    /// Check a running installation end to end through its public URL: TLS, dashboard login,
    /// artifact upload, an event processed by the worker and resolved through that artifact,
    /// and subject deletion. Works in its own project (keys as `bootstrap --json` prints them,
    /// read from --keys, `-` = stdin), so the application's data is never touched.
    Selftest(selftest::SelftestArgs),
    /// Create a tenant, a project, its keys and (optionally) a dashboard admin user.
    Bootstrap {
        #[command(flatten)]
        db: DbArgs,
        #[arg(long, default_value = "default")]
        tenant: String,
        #[arg(long)]
        project: String,
        #[arg(long)]
        project_name: Option<String>,
        /// Admin e-mail; the password is read from ARGUS_ADMIN_PASSWORD.
        #[arg(long)]
        admin_email: Option<String>,
        /// Public base URL used to print the DSN.
        #[arg(long, env = "ARGUS_PUBLIC_URL", default_value = "http://127.0.0.1:8787")]
        public_url: String,
        /// Print machine readable JSON.
        #[arg(long)]
        json: bool,
    },
    /// Run the HTTP server (ingest, artifact upload, query API, dashboard).
    Server {
        #[command(flatten)]
        db: DbArgs,
        #[command(flatten)]
        data: DataArgs,
        #[command(flatten)]
        server: ServerArgs,
        #[command(flatten)]
        alerts: AlertArgs,
        #[command(flatten)]
        triage: TriageArgs,
    },
    /// Run the processing worker.
    Worker {
        #[command(flatten)]
        db: DbArgs,
        #[command(flatten)]
        data: DataArgs,
        #[command(flatten)]
        worker: WorkerArgs,
        #[command(flatten)]
        alerts: AlertArgs,
        #[command(flatten)]
        triage: TriageArgs,
    },
    /// Run server and worker in one process (development / tiny installs).
    All {
        #[command(flatten)]
        db: DbArgs,
        #[command(flatten)]
        data: DataArgs,
        #[command(flatten)]
        server: ServerArgs,
        #[command(flatten)]
        worker: WorkerArgs,
        #[command(flatten)]
        alerts: AlertArgs,
        #[command(flatten)]
        triage: TriageArgs,
    },
    /// Create an API key for an existing project.
    Key {
        #[command(flatten)]
        db: DbArgs,
        #[arg(long, default_value = "default")]
        tenant: String,
        #[arg(long)]
        project: String,
        /// ingest | upload | read | admin | fix (read + report fix attempts; for a fix runner)
        #[arg(long)]
        kind: String,
        #[arg(long, default_value = "")]
        name: String,
        /// Stop accepting the key after this many days (default: no expiry).
        #[arg(long)]
        expires_days: Option<u32>,
    },
    /// List, revoke and rotate API keys. Revocation of read / admin / fix / upload keys takes effect
    /// on the next request; an ingest key within 30 s (the ingest path caches keys).
    Keys {
        #[command(flatten)]
        db: DbArgs,
        #[arg(long, default_value = "default")]
        tenant: String,
        #[command(subcommand)]
        command: KeysCommand,
    },
    /// Dashboard users: remove a membership, end every session of a user.
    Users {
        #[command(flatten)]
        db: DbArgs,
        #[arg(long, default_value = "default")]
        tenant: String,
        #[command(subcommand)]
        command: UsersCommand,
    },
    /// The audit log of a tenant (key and user lifecycle, settings, deletions, re-runs, MCP), newest first, as JSON lines.
    Audit {
        #[command(flatten)]
        db: DbArgs,
        #[arg(long, default_value = "default")]
        tenant: String,
        #[arg(long)]
        project: Option<String>,
        #[arg(long, default_value_t = 100)]
        limit: i64,
    },
    /// Queue a project's retained error/crash events for reprocessing (e.g. after an upgrade that
    /// changes symbolication or grouping). Occurrence counts are not affected.
    Reprocess {
        #[command(flatten)]
        db: DbArgs,
        #[arg(long, default_value = "default")]
        tenant: String,
        #[arg(long)]
        project: String,
        /// Only events with this symbolication status (e.g. missing_artifact, partial).
        #[arg(long)]
        status: Option<String>,
    },
    /// Build artifact upload and status.
    Artifacts {
        #[command(subcommand)]
        command: upload::ArtifactsCommand,
    },
    /// Fetch one event (raw + derived state) from the query API.
    Event {
        #[command(flatten)]
        api: ApiArgs,
        #[arg(long, env = "ARGUS_API_KEY", hide_env_values = true)]
        api_key: String,
        #[arg(long, env = "ARGUS_PROJECT")]
        project: String,
        event_id: String,
    },
    /// Print the handoff document of an issue: the contract a coding agent works from
    /// (docs/protocol/handoff-v1.md). Argus itself changes no code.
    Handoff {
        #[command(flatten)]
        api: ApiArgs,
        #[arg(long, env = "ARGUS_API_KEY", hide_env_values = true)]
        api_key: String,
        #[arg(long, env = "ARGUS_PROJECT")]
        project: String,
        /// json (the document) or markdown
        #[arg(long, default_value = "json")]
        format: String,
        /// Issue UUID or short numeric id.
        issue: String,
    },
    /// Print the reproduction recipe of an issue: the steps one failing session took, with
    /// evidence (docs/protocol/repro-v1.md). A recipe, not a replay. `repro tests` writes the
    /// generated tests, `repro run` runs the browser reproduction and reports it (docs/adr/0040).
    #[command(args_conflicts_with_subcommands = true)]
    Repro {
        #[command(subcommand)]
        command: Option<ReproCommand>,
        #[command(flatten)]
        api: ApiArgs,
        #[arg(long, env = "ARGUS_API_KEY", hide_env_values = true)]
        api_key: Option<String>,
        #[arg(long, env = "ARGUS_PROJECT")]
        project: Option<String>,
        /// Distil from this failing session of the issue instead of the one Argus picks.
        #[arg(long)]
        session: Option<String>,
        /// json (the document) or markdown
        #[arg(long, default_value = "markdown")]
        format: String,
        /// Issue UUID or short numeric id.
        issue: Option<String>,
    },
    /// Report a fix attempt for an issue, or move it on (merged, release named, abandoned).
    /// Needs a `fix` or admin key; `report` also takes the project's upload key (the build
    /// pipeline's one secret, ADR 0038 §6), read from ARGUS_UPLOAD_KEY when no API key is given.
    FixAttempt {
        #[command(flatten)]
        api: ApiArgs,
        #[arg(long, env = "ARGUS_API_KEY", hide_env_values = true)]
        api_key: Option<String>,
        #[arg(long, env = "ARGUS_PROJECT")]
        project: String,
        #[command(subcommand)]
        command: FixAttemptCommand,
    },
    /// Post a wire-v1 batch JSON file to the ingest endpoint (fixtures, smoke tests).
    Send {
        #[command(flatten)]
        api: ApiArgs,
        #[arg(long, env = "ARGUS_INGEST_KEY", hide_env_values = true)]
        ingest_key: String,
        file: PathBuf,
    },
    /// Internal: validate one artifact file and print the verdict as JSON (run by the server in a
    /// separate process so untrusted files are never parsed inside it).
    #[command(hide = true)]
    CheckArtifact {
        #[arg(long)]
        kind: String,
        #[arg(long)]
        path: PathBuf,
        #[arg(long)]
        debug_id: Option<String>,
    },
    /// Job queue per lane, dead-lettered jobs and their safe re-run (operator view, direct database access).
    Jobs {
        #[command(flatten)]
        db: DbArgs,
        #[command(subcommand)]
        command: JobsCommand,
    },
    /// "Why does Argus not show my error?": the server's diagnosis of one project — arrival, what
    /// ingest refused or dropped, the queue and the worker, dead letters, the issue's state,
    /// symbolication, the browser → backend trace, SDK self-reports and client clocks — each with
    /// a fix step (docs/adr/0022). The app side is `argus-build doctor`.
    Diagnose {
        #[command(flatten)]
        api: ApiArgs,
        #[arg(long, env = "ARGUS_API_KEY", hide_env_values = true)]
        api_key: String,
        #[arg(long, env = "ARGUS_PROJECT")]
        project: String,
        /// One event id: what happened to it.
        #[arg(long)]
        event: Option<String>,
        #[arg(long)]
        release: Option<String>,
        #[arg(long)]
        platform: Option<String>,
        #[arg(long)]
        environment: Option<String>,
        #[arg(long)]
        session: Option<String>,
        /// The last N minutes (server receive time).
        #[arg(long, default_value_t = 60)]
        minutes: i64,
        /// Print the `argus.diagnosis` document as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Operator alarms (docs/adr/0027): worker lag per lane, failing / timing-out / dead-lettered
    /// jobs, lost leases, artifact and symbolication errors per project, disk of the data
    /// directory. Prints every check; exits 1 when one is an alarm (warnings exit 0). Run by
    /// `install.sh alarm-check` on a timer, which adds the host's disks and the backup.
    Alarms {
        #[command(flatten)]
        db: DbArgs,
        #[command(flatten)]
        data: DataArgs,
        /// Rates (failures, dead letters, symbolication) over the last N minutes.
        #[arg(long, default_value_t = 15)]
        window_minutes: i64,
        /// Used share of the data directory's file system that raises the disk alarm.
        #[arg(long, env = "ARGUS_DISK_ALARM_PCT", default_value_t = 85.0)]
        disk_alarm_pct: f64,
        /// Print `{at, status, alarms: [...]}` as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Capacity report (docs/adr/0027): this installation's traffic, bytes per event, what each
    /// day of retention and sampling costs, when the disk fills, how busy each worker lane was in
    /// its busiest minute; with --profile, also the throughput the machine shape sustained in a
    /// load measurement (scripts/capacity-load). Every statement names the numbers it rests on.
    Capacity {
        #[command(flatten)]
        db: DbArgs,
        #[command(flatten)]
        data: DataArgs,
        #[command(flatten)]
        worker: WorkerArgs,
        /// Results of a load run (`results.json` of scripts/capacity-load, or its `capacity_profile`).
        #[arg(long)]
        profile: Option<PathBuf>,
        #[arg(long, env = "ARGUS_DISK_ALARM_PCT", default_value_t = 85.0)]
        disk_alarm_pct: f64,
        /// markdown | json
        #[arg(long, default_value = "markdown")]
        format: String,
    },
    /// Evaluate the triage agent on recorded cases with a known cause (scripts/triage-eval,
    /// docs/adr/0036): the production engine (prompt, tools, budget, validation) against each
    /// case's recorded evidence; prints right / wrong direction / vague per case, invented and
    /// misattributed references, rounds, tokens, cost and time. `--provider stub` needs no key.
    TriageEval {
        /// Directory of `argus.triage_eval_case` files.
        #[arg(long, default_value = "scripts/triage-eval/cases")]
        cases: PathBuf,
        /// Only these case ids (repeatable).
        #[arg(long = "case")]
        only: Vec<String>,
        /// stub | anthropic
        #[arg(long, default_value = "stub")]
        provider: String,
        #[arg(long, default_value = argus_server::triage::DEFAULT_MODEL)]
        model: String,
        /// Hard cap on the whole evaluation's spend, reserved before every call as in production.
        #[arg(long, default_value_t = 5.0)]
        max_total_usd: f64,
        #[arg(long, default_value_t = argus_server::triage::MAX_ROUNDS)]
        max_rounds: u8,
        /// Also write the full report (scorecard, per-case results and stored documents) here.
        #[arg(long)]
        out: Option<PathBuf>,
        #[command(flatten)]
        triage: TriageArgs,
    },
    /// Check database, schema version, blob store and queue health.
    Doctor {
        #[command(flatten)]
        db: DbArgs,
        #[command(flatten)]
        data: DataArgs,
    },
    /// Model Context Protocol server over stdio (read-only tools backed by the query API).
    Mcp {
        #[command(flatten)]
        api: ApiArgs,
        #[arg(long, env = "ARGUS_API_KEY", hide_env_values = true)]
        api_key: String,
        /// Default project (id or slug) when a tool call does not name one.
        #[arg(long, env = "ARGUS_PROJECT")]
        project: Option<String>,
    },
}

#[derive(Subcommand)]
enum KeysCommand {
    /// Keys of the tenant (or one project) as JSON lines: prefix, kind, name, created / expires / revoked. Never a token.
    List {
        #[arg(long)]
        project: Option<String>,
    },
    /// Revoke the key whose token starts with this prefix (the first 17 characters, as `list` shows).
    Revoke { prefix: String },
    /// Issue a replacement key (same kind, project and name) and let the old one expire after
    /// `--grace-hours` (0: revoked now). Prints the new token once.
    Rotate {
        prefix: String,
        #[arg(long, default_value_t = 0)]
        grace_hours: u32,
    },
}

#[derive(Subcommand)]
enum UsersCommand {
    /// Remove the user's membership of the tenant: their sessions and MCP connections stop reaching it at once.
    Remove { email: String },
    /// End every dashboard session of the user (sign out everywhere).
    RevokeSessions { email: String },
}

/// Who the audit log names for an operator action taken with direct database access.
const CLI_ACTOR: &str = "operator:cli";

#[derive(Subcommand)]
enum JobsCommand {
    /// Queued / due / running / dead jobs and the oldest due job's age, per lane (JSON lines).
    Stats,
    /// Wait (due → claimed), run time, throughput, failures, timeouts, lease loss and dead
    /// letters per lane and job kind over the last N minutes, across the installation (JSON
    /// lines: one per lane with `kind` "*", then one per kind). docs/adr/0027.
    Metrics {
        #[arg(long, default_value_t = 60)]
        minutes: i64,
        /// Only this tenant (name).
        #[arg(long)]
        tenant: Option<String>,
        /// With --tenant: only this project.
        #[arg(long, requires = "tenant")]
        project: Option<String>,
    },
    /// Dead-lettered jobs, newest first, with the reason of the last attempt (JSON lines).
    Dead {
        #[arg(long)]
        kind: Option<String>,
        /// Tenant name; default: every tenant.
        #[arg(long)]
        tenant: Option<String>,
        #[arg(long, default_value_t = 50)]
        limit: i64,
    },
    /// Queue dead jobs again with a fresh attempt budget. Safe to repeat: a job that is no longer
    /// dead is left alone, and job effects are applied at most once.
    Rerun {
        /// Job ids (from `argus jobs dead`).
        ids: Vec<i64>,
        /// Instead of ids: every dead job of this kind.
        #[arg(long, conflicts_with = "ids")]
        kind: Option<String>,
    },
}

#[derive(Args)]
struct ReproTarget {
    #[command(flatten)]
    api: ApiArgs,
    /// A read key (`repro tests`), a fix or admin key (`repro run`). Without one, the project's
    /// upload key in ARGUS_UPLOAD_KEY (the build pipeline's one secret, docs/adr/0038 §6).
    #[arg(long, env = "ARGUS_API_KEY", hide_env_values = true)]
    api_key: Option<String>,
    #[arg(long, env = "ARGUS_PROJECT")]
    project: String,
}

#[derive(Subcommand)]
enum ReproCommand {
    /// Write the tests Argus generated for an issue (Playwright regression test, steps module,
    /// runtime, manifest, config example) into a directory.
    Tests {
        #[command(flatten)]
        target: ReproTarget,
        /// Directory to write into (created).
        #[arg(long, default_value = "argus-repro")]
        out: PathBuf,
        /// Generate from this failing session of the issue (default: the one the recipe picks).
        #[arg(long)]
        session: Option<String>,
        /// Issue UUID or short numeric id.
        issue: String,
    },
    /// Run an issue's browser reproduction in a fresh, sandboxed Chromium against a base URL and
    /// report what it observed. Argus groups the observed failure like an occurrence: `reproduced`
    /// only on this issue's fingerprint. Exit 0 when the verdict is what the run was for
    /// (`reproduced`; with --verify-fix `passed`), 1 when it is not, 2 when the run could not report.
    /// Needs a `fix` or admin key, or the project's upload key (ARGUS_UPLOAD_KEY).
    Run(Box<ReproRunArgs>),
}

#[derive(Args)]
struct ReproRunArgs {
    #[command(flatten)]
    target: ReproTarget,
    /// Base URL of the build under test (wins over the config file's `baseUrl`).
    #[arg(long)]
    base_url: Option<String>,
    /// The app-specific config (routes, values, targets, storageState). Default:
    /// argus-repro.config.json in --project-dir, when there is one.
    #[arg(long)]
    config: Option<PathBuf>,
    /// The app's project: Playwright is resolved from its node_modules.
    #[arg(long, default_value = ".")]
    project_dir: PathBuf,
    /// Keep the generated files and the result here (default: a temporary directory).
    #[arg(long)]
    out: Option<PathBuf>,
    /// Chromium / Chrome executable (default: Playwright's own).
    #[arg(long, env = "ARGUS_REPRO_BROWSER")]
    browser: Option<String>,
    #[arg(long, default_value = "node")]
    node: String,
    /// Seconds the whole run may take.
    #[arg(long, default_value_t = 180)]
    timeout: u64,
    /// A fix check: the run is against the build that carries the fix, and `passed` is what it is for.
    #[arg(long)]
    verify_fix: bool,
    #[arg(long)]
    fix_attempt: Option<String>,
    /// What is under test, as the build reports it (recorded with the run).
    #[arg(long)]
    release: Option<String>,
    #[arg(long)]
    artifact_set: Option<String>,
    #[arg(long)]
    commit: Option<String>,
    /// Generate from this failing session of the issue (default: the one the recipe picks).
    #[arg(long)]
    session: Option<String>,
    /// Run the project's queued "run again" requests (each names its base URL) instead of an issue.
    #[arg(long, conflicts_with = "issue")]
    queued: bool,
    /// Issue UUID or short numeric id.
    #[arg(required_unless_present = "queued")]
    issue: Option<String>,
}

#[derive(Subcommand)]
enum FixAttemptCommand {
    /// List the attempts of an issue with their stage.
    List { issue: String },
    /// Register a pull request and/or commit as an attempt to fix the issue.
    Register {
        issue: String,
        #[arg(long)]
        pr_url: Option<String>,
        #[arg(long)]
        commit_sha: Option<String>,
        #[arg(long)]
        branch: Option<String>,
        #[arg(long)]
        agent: Option<String>,
        #[arg(long)]
        summary: Option<String>,
    },
    /// Record that the attempt was merged, which release carries it, or that it was abandoned.
    /// Naming the release marks the issue resolved in it and starts fix verification.
    Update {
        issue: String,
        attempt: String,
        /// merged | abandoned
        #[arg(long)]
        state: Option<String>,
        #[arg(long)]
        merge_commit_sha: Option<String>,
        /// The release that carries the fix, exactly as the SDK reports it.
        #[arg(long)]
        release: Option<String>,
        #[arg(long)]
        pr_url: Option<String>,
    },
    /// For a CI step after a merge or a deploy (docs/fix-runner.md, "Reporting from CI"): find
    /// every attempt of the project that names this pull request, branch or commit and record
    /// what happened. Needs no Argus ids; matching nothing is not an error. In GitHub Actions the
    /// defaults come from the environment (GITHUB_SERVER_URL / GITHUB_REPOSITORY / the PR number,
    /// GITHUB_HEAD_REF, GITHUB_SHA) when the flags are not given.
    Report {
        #[arg(long)]
        pr_url: Option<String>,
        #[arg(long)]
        branch: Option<String>,
        /// The change's commit (a fix runner reports its branch head).
        #[arg(long)]
        commit_sha: Option<String>,
        /// merged | abandoned
        #[arg(long)]
        state: Option<String>,
        #[arg(long)]
        merge_commit_sha: Option<String>,
        /// The release that carries the fix once it is deployed, exactly as the SDK reports it.
        /// Naming it marks the issue resolved in it and starts fix verification.
        #[arg(long)]
        release: Option<String>,
        /// Do not fill unset flags from GITHUB_* variables.
        #[arg(long)]
        no_ci_env: bool,
    },
}

/// What a GitHub Actions run knows about the change, for `fix-attempt report` flags left unset.
/// Only for the events where it means "this pull request": `pull_request` / `pull_request_target`
/// (the PR number from GITHUB_REF `refs/pull/<n>/merge`, the head branch from GITHUB_HEAD_REF).
fn github_change(env: &dyn Fn(&str) -> Option<String>) -> (Option<String>, Option<String>) {
    let event = env("GITHUB_EVENT_NAME").unwrap_or_default();
    if !matches!(event.as_str(), "pull_request" | "pull_request_target") {
        return (None, None);
    }
    let number = env("GITHUB_REF").and_then(|r| r.strip_prefix("refs/pull/").and_then(|r| r.split('/').next()).map(str::to_string));
    let pr = match (env("GITHUB_SERVER_URL"), env("GITHUB_REPOSITORY"), number) {
        (Some(server), Some(repo), Some(n)) if n.bytes().all(|b| b.is_ascii_digit()) => Some(format!("{}/{repo}/pull/{n}", server.trim_end_matches('/'))),
        _ => None,
    };
    (pr, env("GITHUB_HEAD_REF").filter(|b| !b.is_empty()))
}

/// Only the fields that were given: the API refuses a body that changes nothing.
fn given(fields: &[(&str, &Option<String>)]) -> serde_json::Value {
    serde_json::Value::Object(fields.iter().filter_map(|(k, v)| v.as_ref().map(|v| (k.to_string(), serde_json::Value::String(v.clone())))).collect())
}

fn init_logging() {
    use tracing_subscriber::EnvFilter;
    let filter = EnvFilter::try_from_env("ARGUS_LOG").unwrap_or_else(|_| EnvFilter::new("info,sqlx=warn"));
    // Logs go to stderr: stdout is reserved for command output and the MCP stdio transport.
    let builder = tracing_subscriber::fmt().with_env_filter(filter).with_writer(std::io::stderr);
    if std::env::var("ARGUS_LOG_FORMAT").is_ok_and(|v| v == "json") {
        builder.json().init();
    } else {
        builder.init();
    }
}

async fn open(db: &DbArgs) -> anyhow::Result<Db> {
    let db = Db::connect(&db.database_url, db.db_max_connections).await.context("cannot connect to Postgres")?;
    let status = migrate::status(db.pool()).await.context("cannot read the schema version")?;
    if !status.is_current() {
        bail!("database schema does not match this binary: {}", status.summary());
    }
    Ok(db)
}

fn server_config(a: &ServerArgs, email_enabled: bool, triage: argus_server::triage::Availability, mcp_public_url: Option<String>) -> ServerConfig {
    ServerConfig {
        mcp_public_url,
        trust_forwarded_for: a.trust_forwarded_for,
        email_enabled,
        triage,
        bind: a.bind,
        dashboard_dir: a.dashboard_dir.clone(),
        ingest_rate_per_sec: a.ingest_rate_per_sec,
        ingest_burst: a.ingest_burst,
        max_queued_jobs: a.max_queued_jobs,
        secure_cookies: !a.insecure_cookies,
        allow_insecure_webhooks: false,
        artifact_checker: std::env::current_exe().ok(),
        artifact_check_timeout_secs: 120,
        release_traffic_interval_secs: a.release_traffic_interval_secs,
    }
}

fn worker_config(a: &WorkerArgs, alerts: &AlertArgs, triage: &TriageArgs) -> anyhow::Result<WorkerConfig> {
    let mut c = WorkerConfig {
        triage: triage.config()?.runtime,
        concurrency: a.concurrency.max(1),
        // Zero is allowed for the other lanes: their jobs are then left to another worker.
        slots: argus_worker::LaneSlots {
            symbolication: a.symbolication_concurrency,
            alert: a.alert_concurrency,
            triage: a.triage_concurrency,
            background: a.background_concurrency,
        },
        maintenance: !a.no_maintenance,
        public_url: alerts.public_url.as_deref().map(str::trim).filter(|u| !u.is_empty()).map(str::to_string),
        smtp: alerts.smtp()?,
        outcome_settle_secs: a.outcome_settle_secs.max(0.0),
        ..Default::default()
    };
    c.retention.timeline_days = a.retention_timeline_days;
    c.retention.error_days = a.retention_error_days;
    Ok(c)
}

async fn run_server(db: Db, blobs: BlobStore, args: &ServerArgs, alerts: &AlertArgs, triage: &TriageArgs) -> anyhow::Result<()> {
    let mcp_public_url = if args.mcp_remote {
        let url = alerts
            .public_url
            .as_deref()
            .map(str::trim)
            .filter(|u| !u.is_empty())
            .context("ARGUS_MCP_REMOTE needs ARGUS_PUBLIC_URL (the https URL clients reach this server at)")?;
        argus_server::mcp::parse_public_url(url).map_err(|e| anyhow::anyhow!("ARGUS_PUBLIC_URL {e}"))?;
        tracing::info!(endpoint = %format!("{}/mcp", url.trim_end_matches('/')), "remote MCP endpoint enabled");
        Some(url.to_string())
    } else {
        None
    };
    let state = argus_server::build_state(db, blobs, server_config(args, alerts.smtp()?.is_some(), triage.config()?.availability, mcp_public_url));
    // Queue depth for ingest backpressure is refreshed off the request path.
    let bp = state.clone();
    tokio::spawn(async move {
        loop {
            if let Ok(q) = bp.db.queue_stats().await {
                bp.backpressure.update(q.queued, bp.config.max_queued_jobs);
            }
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    });
    // Drop counters (quota / sampling) are kept in memory and persisted in the background, so
    // ingest never writes a counter row per event. A hard kill loses at most one interval.
    let quota = state.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(argus_server::quota::FLUSH_INTERVAL).await;
            if let Err(e) = quota.quota.flush(&quota.db).await {
                tracing::warn!(error = %e, "persisting ingest drop counters failed; will retry");
            }
            if let Err(e) = quota.ledger.flush(&quota.db).await {
                tracing::warn!(error = %e, "persisting ingest rejection counters failed; will retry");
            }
        }
    });
    // Release traffic that no later batch carried along (the release went quiet) is written
    // here. Same trade as above: ingest does not take the release's row lock per batch, and a
    // hard kill loses at most one interval of a traffic counter, never an event.
    let traffic_interval = state.traffic.interval();
    if !traffic_interval.is_zero() {
        let traffic = state.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(traffic_interval).await;
                if let Err(e) = traffic.traffic.flush(&traffic.db).await {
                    tracing::warn!(error = %e, "persisting release traffic failed; will retry");
                }
            }
        });
    }
    let served = argus_server::serve(state.clone()).await;
    // Graceful shutdown: write what the last interval counted.
    if let Err(e) = state.quota.flush(&state.db).await {
        tracing::warn!(error = %e, "persisting ingest drop counters at shutdown failed");
    }
    if let Err(e) = state.ledger.flush(&state.db).await {
        tracing::warn!(error = %e, "persisting ingest rejection counters at shutdown failed");
    }
    if let Err(e) = state.traffic.flush(&state.db).await {
        tracing::warn!(error = %e, "persisting release traffic at shutdown failed");
    }
    served
}

async fn run_worker(db: Db, blobs: BlobStore, args: &WorkerArgs, alerts: &AlertArgs, triage: &TriageArgs) -> anyhow::Result<()> {
    let worker = Worker::new(db, blobs, worker_config(args, alerts, triage)?);
    let (tx, rx) = tokio::sync::watch::channel(false);
    tokio::spawn(async move {
        argus_server::shutdown_signal().await;
        let _ = tx.send(true);
    });
    worker.run(rx).await
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    init_logging();
    match cli.command {
        Command::Migrate { migrate_database_url, plan: true, .. } => {
            let status = migrate::status_at(&migrate_database_url).await?;
            let action = if status.is_current() {
                "none"
            } else if status.can_migrate() {
                "migrate"
            } else {
                "refuse"
            };
            let mut out = serde_json::to_value(&status)?;
            out["action"] = action.into();
            out["summary"] = status.summary().into();
            println!("{out}");
            if action == "refuse" {
                std::process::exit(2);
            }
        }
        Command::Selftest(args) => selftest::run(args).await?,
        Command::Migrate { migrate_database_url, set_app_password, plan: false } => {
            let ran = migrate::run(&migrate_database_url).await?;
            if ran.is_empty() {
                println!("schema up to date (version {})", migrate::latest_version());
            } else {
                println!("applied: {}", ran.join(", "));
            }
            if set_app_password {
                let pw = std::env::var("ARGUS_APP_DB_PASSWORD").context("ARGUS_APP_DB_PASSWORD is not set")?;
                migrate::set_app_role_password(&migrate_database_url, &pw).await?;
                println!("runtime role argus_app can now log in");
            }
        }
        Command::Bootstrap { db, tenant, project, project_name, admin_email, public_url, json } => {
            let db = open(&db).await?;
            let tenant_id = match db.find_tenant_by_name(&tenant).await? {
                Some(id) => id,
                None => db.create_tenant(&tenant).await?,
            };
            let proj = match db.find_project(tenant_id, &project).await? {
                Some(p) => p,
                None => db.create_project(tenant_id, &project, project_name.as_deref().unwrap_or(&project)).await?,
            };
            let ingest = db.issue_api_key(tenant_id, proj.id, KeyKind::Ingest, "bootstrap", None, "operator:bootstrap").await?;
            let upload = db.issue_api_key(tenant_id, proj.id, KeyKind::Upload, "bootstrap", None, "operator:bootstrap").await?;
            let read = db.issue_api_key(tenant_id, proj.id, KeyKind::Read, "bootstrap", None, "operator:bootstrap").await?;
            let admin = db.issue_api_key(tenant_id, proj.id, KeyKind::Admin, "bootstrap", None, "operator:bootstrap").await?;
            if let Some(email) = &admin_email {
                let pw = std::env::var("ARGUS_ADMIN_PASSWORD").context("ARGUS_ADMIN_PASSWORD is not set")?;
                let hash = argus_server::session::hash_password(&pw).map_err(anyhow::Error::msg)?;
                let email = email.trim().to_ascii_lowercase();
                db.create_user(tenant_id, &email, &hash, "owner").await?;
                db.audit(tenant_id, None, "operator:bootstrap", "user.add", Some(&email), serde_json::json!({ "role": "owner" })).await?;
            }
            let dsn = match public_url.split_once("://") {
                Some((scheme, rest)) => format!("{scheme}://{ingest}@{}", rest.trim_end_matches('/')),
                None => format!("https://{ingest}@{public_url}"),
            };
            if json {
                println!(
                    "{}",
                    serde_json::json!({ "tenant_id": tenant_id, "project_id": proj.id, "project": proj.slug, "dsn": dsn,
                                        "ingest_key": ingest, "upload_key": upload, "read_key": read, "admin_key": admin, "admin_email": admin_email })
                );
            } else {
                println!("project      {} ({})", proj.slug, proj.id);
                println!("DSN          {dsn}");
                println!("ingest key   {ingest}   (public: embed in apps)");
                println!("upload key   {upload}   (secret: CI artifact upload)");
                println!("read key     {read}   (secret: MCP / query API, read only)");
                println!("admin key    {admin}   (secret: issue state, deletion requests)");
                if let Some(email) = admin_email {
                    println!("dashboard    {email} (password from ARGUS_ADMIN_PASSWORD)");
                }
                println!("\nKeys are shown once; only their hashes are stored.");
            }
        }
        Command::Server { db, data, server, alerts, triage } => {
            let blobs = BlobStore::open_fs(&data.data_dir).await.context("cannot open data dir")?;
            run_server(open(&db).await?, blobs, &server, &alerts, &triage).await?;
        }
        Command::Worker { db, data, worker, alerts, triage } => {
            let blobs = BlobStore::open_fs(&data.data_dir).await.context("cannot open data dir")?;
            run_worker(open(&db).await?, blobs, &worker, &alerts, &triage).await?;
        }
        Command::All { db, data, server, worker, alerts, triage } => {
            let blobs = BlobStore::open_fs(&data.data_dir).await.context("cannot open data dir")?;
            let db = open(&db).await?;
            tokio::try_join!(run_server(db.clone(), blobs.clone(), &server, &alerts, &triage), run_worker(db, blobs, &worker, &alerts, &triage))?;
        }
        Command::Key { db, tenant, project, kind, name, expires_days } => {
            let db = open(&db).await?;
            let kind = KeyKind::parse(&kind).context("kind must be ingest|upload|read|admin|fix")?;
            let tenant_id = db.find_tenant_by_name(&tenant).await?.context("tenant not found")?;
            let proj = db.find_project(tenant_id, &project).await?.context("project not found")?;
            let expires = expires_days.map(|d| chrono::Utc::now() + chrono::Duration::days(i64::from(d)));
            println!("{}", db.issue_api_key(tenant_id, proj.id, kind, &name, expires, CLI_ACTOR).await?);
        }
        Command::Keys { db, tenant, command } => {
            let db = open(&db).await?;
            let tenant_id = db.find_tenant_by_name(&tenant).await?.context("tenant not found")?;
            match command {
                KeysCommand::List { project } => {
                    let project_id = match project {
                        Some(p) => Some(db.find_project(tenant_id, &p).await?.context("project not found")?.id),
                        None => None,
                    };
                    for k in db.list_api_keys(tenant_id, project_id).await? {
                        println!("{}", serde_json::to_string(&k)?);
                    }
                }
                KeysCommand::Revoke { prefix } => {
                    let n = db.revoke_api_key_as(tenant_id, &prefix, CLI_ACTOR).await?;
                    anyhow::ensure!(n > 0, "no live key with prefix {prefix} in tenant {tenant}");
                    eprintln!("revoked {prefix}");
                }
                KeysCommand::Rotate { prefix, grace_hours } => {
                    let grace = chrono::Duration::hours(i64::from(grace_hours));
                    let token = db.rotate_api_key(tenant_id, &prefix, grace, CLI_ACTOR).await?.with_context(|| format!("no live key with prefix {prefix}"))?;
                    println!("{token}");
                    eprintln!("{prefix} {}", if grace_hours == 0 { "revoked".to_string() } else { format!("expires in {grace_hours} h") });
                }
            }
        }
        Command::Users { db, tenant, command } => {
            let db = open(&db).await?;
            let tenant_id = db.find_tenant_by_name(&tenant).await?.context("tenant not found")?;
            match command {
                UsersCommand::Remove { email } => {
                    anyhow::ensure!(db.remove_membership(tenant_id, &email, CLI_ACTOR).await?, "{email} is not a member of {tenant}");
                }
                UsersCommand::RevokeSessions { email } => {
                    eprintln!("ended {} session(s)", db.revoke_user_sessions(&email, CLI_ACTOR).await?);
                }
            }
        }
        Command::Audit { db, tenant, project, limit } => {
            let db = open(&db).await?;
            let tenant_id = db.find_tenant_by_name(&tenant).await?.context("tenant not found")?;
            let project_id = match project {
                Some(p) => Some(db.find_project(tenant_id, &p).await?.context("project not found")?.id),
                None => None,
            };
            for row in db.list_audit(tenant_id, project_id, limit).await? {
                println!("{row}");
            }
        }
        Command::Reprocess { db, tenant, project, status } => {
            let db = open(&db).await?;
            let tenant_id = db.find_tenant_by_name(&tenant).await?.context("tenant not found")?;
            let proj = db.find_project(tenant_id, &project).await?.context("project not found")?;
            let mut tx = db.tenant_tx(tenant_id).await?;
            let n = argus_storage_postgres::errors::enqueue_reprocess_all(&mut tx, tenant_id, proj.id, status.as_deref()).await?;
            tx.commit().await?;
            println!("queued {n} event(s) for reprocessing");
        }
        Command::Jobs { db, command } => {
            let db = open(&db).await?;
            match command {
                JobsCommand::Stats => {
                    for l in db.lane_stats().await? {
                        println!("{}", serde_json::to_string(&l)?);
                    }
                }
                JobsCommand::Metrics { minutes, tenant, project } => {
                    use argus_storage_postgres::job_metrics::MetricsScope;
                    let scope = match tenant {
                        None => MetricsScope::Installation,
                        Some(name) => {
                            let tenant_id = db.find_tenant_by_name(&name).await?.context("tenant not found")?;
                            match project {
                                Some(p) => {
                                    MetricsScope::Project { tenant_id, project_id: db.find_project(tenant_id, &p).await?.context("project not found")?.id }
                                }
                                None => MetricsScope::Tenant { tenant_id },
                            }
                        }
                    };
                    let report = db.job_metrics(scope, minutes.clamp(1, 14 * 24 * 60) * 60).await?;
                    for k in report.lanes().iter().chain(report.kinds.iter()) {
                        println!("{}", serde_json::to_string(k)?);
                    }
                }
                JobsCommand::Dead { kind, tenant, limit } => {
                    let tenant_id = match tenant {
                        Some(name) => Some(db.find_tenant_by_name(&name).await?.context("tenant not found")?),
                        None => None,
                    };
                    for j in db.dead_jobs(tenant_id, None, kind.as_deref(), limit.clamp(1, 10_000)).await? {
                        println!("{}", serde_json::to_string(&j)?);
                    }
                }
                JobsCommand::Rerun { ids, kind } => {
                    if let Some(kind) = kind {
                        println!("queued {} dead {kind} job(s) again", db.rerun_dead_jobs_of_kind(&kind, None, None).await?);
                    } else if ids.is_empty() {
                        bail!("give job ids or --kind");
                    } else {
                        for id in ids {
                            let outcome = serde_json::to_value(db.rerun_dead_job(id, None, None).await?)?;
                            println!("{id}: {}", outcome.as_str().unwrap_or("?"));
                        }
                    }
                }
            }
        }
        Command::Artifacts { command } => upload::run(command).await?,
        Command::Event { api, api_key, project, event_id } => {
            let v = client::get_json(&api.url, &api_key, &format!("/api/v1/projects/{project}/events/{event_id}"), &[]).await?;
            println!("{}", serde_json::to_string_pretty(&v)?);
        }
        Command::Handoff { api, api_key, project, format, issue } => {
            let path = format!("/api/v1/projects/{project}/issues/{issue}/handoff");
            match format.as_str() {
                // The document itself, without the envelope: what an agent is handed.
                "json" => println!("{}", serde_json::to_string_pretty(&client::get_json(&api.url, &api_key, &path, &[]).await?["data"])?),
                "markdown" => print!("{}", client::get_text(&api.url, &api_key, &path, &[("format", "markdown".to_string())]).await?),
                _ => bail!("--format must be json or markdown"),
            }
        }
        Command::Repro { command: Some(command), .. } => return repro_command(command).await,
        Command::Repro { command: None, api, api_key, project, session, format, issue } => {
            let (Some(api_key), Some(project), Some(issue)) = (api_key, project, issue) else {
                bail!("argus repro <issue> needs --api-key (ARGUS_API_KEY), --project (ARGUS_PROJECT) and the issue");
            };
            let path = format!("/api/v1/projects/{project}/issues/{issue}/repro");
            let mut query: Vec<(&str, String)> = session.into_iter().map(|s| ("session", s)).collect();
            match format.as_str() {
                // The document itself, without the envelope.
                "json" => println!("{}", serde_json::to_string_pretty(&client::get_json(&api.url, &api_key, &path, &query).await?["data"])?),
                "markdown" => {
                    query.push(("format", "markdown".to_string()));
                    print!("{}", client::get_text(&api.url, &api_key, &path, &query).await?)
                }
                _ => bail!("--format must be json or markdown"),
            }
        }
        Command::FixAttempt { mut api, api_key, project, command } => {
            // `report` is a build pipeline's call; list / register / update need a fix or admin key.
            let api_key = if matches!(command, FixAttemptCommand::Report { .. }) {
                let (url, key) = pipeline_target(&api.url, api_key, &|k| std::env::var(k).ok())?;
                api.url = url;
                key
            } else {
                api_key.filter(|k| !k.is_empty()).ok_or_else(|| anyhow::anyhow!("a key is needed: --api-key / ARGUS_API_KEY (a fix or admin key)"))?
            };
            let base = |issue: &str| format!("/api/v1/projects/{project}/issues/{issue}/fix-attempts");
            let v = match command {
                FixAttemptCommand::List { issue } => client::get_json(&api.url, &api_key, &base(&issue), &[]).await?,
                FixAttemptCommand::Register { issue, pr_url, commit_sha, branch, agent, summary } => {
                    let body = given(&[("pr_url", &pr_url), ("commit_sha", &commit_sha), ("branch", &branch), ("agent", &agent), ("summary", &summary)]);
                    client::send_json(reqwest::Method::POST, &api.url, &api_key, &base(&issue), &body).await?
                }
                FixAttemptCommand::Update { issue, attempt, state, merge_commit_sha, release, pr_url } => {
                    let body = given(&[("state", &state), ("merge_commit_sha", &merge_commit_sha), ("release", &release), ("pr_url", &pr_url)]);
                    client::send_json(reqwest::Method::PATCH, &api.url, &api_key, &format!("{}/{attempt}", base(&issue)), &body).await?
                }
                FixAttemptCommand::Report { pr_url, branch, commit_sha, state, merge_commit_sha, release, no_ci_env } => {
                    let (ci_pr, ci_branch) = if no_ci_env { (None, None) } else { github_change(&|k| std::env::var(k).ok()) };
                    let (pr_url, branch) = (pr_url.or(ci_pr), branch.or(ci_branch));
                    let body = given(&[
                        ("pr_url", &pr_url),
                        ("branch", &branch),
                        ("commit_sha", &commit_sha),
                        ("state", &state),
                        ("merge_commit_sha", &merge_commit_sha),
                        ("release", &release),
                    ]);
                    client::send_json(reqwest::Method::POST, &api.url, &api_key, &format!("/api/v1/projects/{project}/fix-attempts/report"), &body).await?
                }
            };
            println!("{}", serde_json::to_string_pretty(&v)?);
        }
        Command::Send { api, ingest_key, file } => {
            let body = tokio::fs::read(&file).await.with_context(|| format!("cannot read {}", file.display()))?;
            let v = client::post_bytes(&api.url, &ingest_key, "/v1/events", body, "application/json").await?;
            println!("{}", serde_json::to_string_pretty(&v)?);
        }
        Command::CheckArtifact { kind, path, debug_id } => {
            let verdict = match argus_domain::artifact::ArtifactKind::parse(&kind) {
                Some(kind) => argus_symbolication::artifact_check::check(kind, &path, debug_id.as_deref()),
                None => Err(format!("unknown artifact kind {kind}")),
            };
            println!("{}", serde_json::to_string(&verdict)?);
        }
        Command::TriageEval { cases, only, provider, model, max_total_usd, max_rounds, out, triage } => {
            triage_eval::run(triage_eval::Options {
                cases,
                only,
                provider,
                model,
                max_total_usd,
                max_rounds,
                out,
                api_key: triage.triage_anthropic_api_key,
                base_url: triage.triage_anthropic_base_url,
                workspace_id: triage.triage_anthropic_workspace_id,
                prices: triage.triage_prices,
            })
            .await?
        }
        Command::Doctor { db, data } => doctor(&db, &data).await?,
        Command::Alarms { db, data, window_minutes, disk_alarm_pct, json } => {
            use argus_storage_postgres::ops::{AlarmThresholds, Level, evaluate};
            let db = open(&db).await?;
            let thresholds = AlarmThresholds { window_secs: window_minutes.clamp(1, 24 * 60) * 60, disk_used_pct: disk_alarm_pct, ..Default::default() };
            let inputs = db.alarm_inputs(thresholds.window_secs).await?;
            let alarms = evaluate(&inputs, disk_usage(&data.data_dir), &thresholds);
            let worst = alarms.iter().map(|a| a.level).max().unwrap_or(Level::Ok);
            if json {
                println!("{}", serde_json::json!({ "at": inputs.at, "status": worst, "window_minutes": thresholds.window_secs / 60, "alarms": alarms }));
            } else {
                for a in &alarms {
                    let mark = match a.level {
                        Level::Ok => "ok   ",
                        Level::Warn => "WARN ",
                        Level::Alarm => "ALARM",
                    };
                    println!("{mark} {}: {}", a.check, a.summary);
                    if let Some(fix) = &a.fix {
                        println!("      fix: {fix}");
                    }
                }
            }
            if worst == Level::Alarm {
                std::process::exit(1);
            }
        }
        Command::Capacity { db, data, worker, profile, disk_alarm_pct, format } => {
            use argus_storage_postgres::capacity::{Settings, report};
            use argus_storage_postgres::jobs::Lane;
            let profile = match profile {
                Some(p) => {
                    let v: serde_json::Value = serde_json::from_slice(&tokio::fs::read(&p).await.with_context(|| format!("cannot read {}", p.display()))?)
                        .with_context(|| format!("{} is not JSON", p.display()))?;
                    Some(v.get("capacity_profile").cloned().unwrap_or(v))
                }
                None => None,
            };
            let db = open(&db).await?;
            let snapshot = db.capacity_snapshot().await?;
            let c = worker_config(&worker, &AlertArgs::default(), &TriageArgs::default())?;
            let settings = Settings {
                timeline_days: c.retention.timeline_days,
                error_days: c.retention.error_days,
                slots: Lane::ALL.iter().map(|l| (*l, c.slots_of(*l))).collect(),
                disk_alarm_pct,
            };
            let r = report(&snapshot, disk_usage(&data.data_dir), settings, profile.as_ref());
            match format.as_str() {
                "json" => println!("{}", serde_json::to_string_pretty(&serde_json::json!({ "report": r, "snapshot": snapshot }))?),
                "markdown" => print!("{}", r.markdown(&snapshot)),
                _ => bail!("--format must be markdown or json"),
            }
        }
        Command::Diagnose { api, api_key, project, event, release, platform, environment, session, minutes, json } => {
            let mut query: Vec<(&str, String)> = vec![("minutes", minutes.to_string())];
            for (k, v) in [("event_id", event), ("release", release), ("platform", platform), ("environment", environment), ("session_id", session)] {
                if let Some(v) = v {
                    query.push((k, v));
                }
            }
            let v = client::get_json(&api.url, &api_key, &format!("/api/v1/projects/{project}/diagnose"), &query).await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&v["data"])?);
            } else {
                print!("{}", render_diagnosis(&v["data"]));
            }
            if v["data"]["verdict"]["status"] == "problems" {
                std::process::exit(1);
            }
        }
        Command::Mcp { api, api_key, project } => argus_mcp::serve_stdio(argus_mcp::McpConfig { base_url: api.url, api_key, default_project: project }).await?,
    }
    Ok(())
}

/// The text form of an `argus.diagnosis` document.
fn render_diagnosis(d: &serde_json::Value) -> String {
    let mut out = format!(
        "Argus diagnosis — project {} — {} … {} (server time)\n\n",
        d["project"].as_str().unwrap_or("?"),
        d["scope"]["from"].as_str().unwrap_or("?"),
        d["scope"]["to"].as_str().unwrap_or("?")
    );
    for c in d["checks"].as_array().into_iter().flatten() {
        let mark = match c["status"].as_str() {
            Some("pass") => "PASS",
            Some("fail") => "FAIL",
            Some("warn") => "WARN",
            _ => "  ? ",
        };
        out.push_str(&format!("{mark}  {}: {}\n", c["title"].as_str().unwrap_or("?"), c["summary"].as_str().unwrap_or("")));
        if let Some(cause) = c["cause"].as_str() {
            out.push_str(&format!("      cause: {cause}\n"));
        }
        if let Some(fix) = c["fix"].as_str() {
            out.push_str(&format!("      fix:   {fix}\n"));
        }
    }
    out.push_str(&format!("\n{}: {}\n", d["verdict"]["status"].as_str().unwrap_or("?"), d["verdict"]["summary"].as_str().unwrap_or("")));
    out
}

/// Size and free space of the file system holding `path`, from POSIX `df -Pk` (coreutils in the
/// image, BSD df on macOS): no unsafe statvfs call for one operator command.
fn disk_usage(path: &std::path::Path) -> Option<argus_storage_postgres::ops::DiskUsage> {
    let out = std::process::Command::new("df").arg("-Pk").arg(path).output().ok()?;
    if !out.status.success() {
        return None;
    }
    parse_df(&String::from_utf8_lossy(&out.stdout))
}

fn parse_df(text: &str) -> Option<argus_storage_postgres::ops::DiskUsage> {
    // Filesystem 1024-blocks Used Available Capacity Mounted-on; the name may contain spaces, so
    // the numbers are read from the end.
    let line = text.lines().nth(1)?;
    let cols: Vec<&str> = line.split_whitespace().collect();
    let n = cols.len();
    if n < 6 {
        return None;
    }
    let total: u64 = cols[n - 5].parse().ok()?;
    let avail: u64 = cols[n - 3].parse().ok()?;
    Some(argus_storage_postgres::ops::DiskUsage { total_bytes: total * 1024, free_bytes: avail * 1024 })
}

async fn doctor(db_args: &DbArgs, data: &DataArgs) -> anyhow::Result<()> {
    let mut failed = false;
    let mut check = |name: &str, result: Result<String, String>| match result {
        Ok(msg) => println!("ok    {name}: {msg}"),
        Err(msg) => {
            failed = true;
            println!("FAIL  {name}: {msg}");
        }
    };
    match Db::connect(&db_args.database_url, 2).await {
        Err(e) => check("database", Err(e.to_string())),
        Ok(db) => {
            check("database", Ok("connected".into()));
            check(
                "schema",
                match migrate::status(db.pool()).await {
                    Ok(s) if s.is_current() => Ok(s.summary()),
                    Ok(s) => Err(s.summary()),
                    Err(e) => Err(e.to_string()),
                },
            );
            // The runtime role must be bound by row level security.
            let role: Result<(String, bool, bool), _> = {
                use argus_storage_postgres::sqlx::Row;
                argus_storage_postgres::sqlx::query("SELECT current_user::text, rolsuper, rolbypassrls FROM pg_roles WHERE rolname = current_user")
                    .fetch_one(db.pool())
                    .await
                    .map(|r| (r.get(0), r.get(1), r.get(2)))
            };
            match role {
                Ok((name, superuser, bypass)) if superuser || bypass => check(
                    "tenant isolation",
                    Err(format!("role {name} bypasses row level security (superuser={superuser}, bypassrls={bypass}); use the argus_app role")),
                ),
                Ok((name, ..)) => check("tenant isolation", Ok(format!("role {name} is subject to row level security"))),
                Err(e) => check("tenant isolation", Err(e.to_string())),
            }
            match db.queue_stats().await {
                Ok(q) => check(
                    "queue",
                    // Dead-lettered jobs need a human, but the service itself is healthy: report, don't fail.
                    Ok(format!(
                        "queued {}, running {}, oldest {:.0}s{}",
                        q.queued,
                        q.running,
                        q.oldest_queued_age_secs.unwrap_or(0.0),
                        if q.dead > 0 { format!(" — WARNING: {} dead-lettered job(s), see jobs.last_error", q.dead) } else { String::new() }
                    )),
                ),
                Err(e) => check("queue", Err(e.to_string())),
            }
        }
    }
    match BlobStore::open_fs(&data.data_dir).await {
        Ok(store) => {
            let probe = store.temp_path();
            let ok = tokio::fs::write(&probe, b"probe").await.is_ok();
            let _ = tokio::fs::remove_file(&probe).await;
            check(
                "data dir",
                if ok { Ok(format!("{} is writable", data.data_dir.display())) } else { Err(format!("{} is not writable", data.data_dir.display())) },
            );
        }
        Err(e) => check("data dir", Err(e.to_string())),
    }
    if failed {
        bail!("doctor found problems");
    }
    Ok(())
}

/// Where and with which key a build pipeline's call goes (docs/adr/0038 §6): an API key given
/// (`--api-key` / ARGUS_API_KEY: read, fix or admin) goes to `--url` / ARGUS_URL as always. Without
/// one, the project's upload key (ARGUS_UPLOAD_KEY) is used, and with a DSN in ARGUS_DSN the call
/// goes to the DSN's host: in the split deployment that is the public ingest hostname, which serves
/// exactly the pipeline routes (ARGUS_INGEST_PIPELINE=on); ARGUS_URL there is the private hostname
/// behind Cloudflare Access that CI cannot pass.
fn pipeline_target(url: &str, api_key: Option<String>, env: &dyn Fn(&str) -> Option<String>) -> anyhow::Result<(String, String)> {
    if let Some(key) = api_key.filter(|k| !k.is_empty()) {
        return Ok((url.to_string(), key));
    }
    let Some(key) = env("ARGUS_UPLOAD_KEY").filter(|k| !k.is_empty()) else {
        bail!("a key is needed: --api-key / ARGUS_API_KEY, or the project's upload key in ARGUS_UPLOAD_KEY");
    };
    let host = env("ARGUS_DSN").filter(|d| !d.is_empty()).and_then(|dsn| dsn_origin(&dsn));
    Ok((host.unwrap_or_else(|| url.to_string()), key))
}

/// `https://<key>@host[:port][/…]` → `https://host[:port]`; `None` when it does not parse.
fn dsn_origin(dsn: &str) -> Option<String> {
    let u = reqwest::Url::parse(dsn.trim()).ok()?;
    let host = u.host_str()?;
    if !matches!(u.scheme(), "http" | "https") {
        return None;
    }
    Some(match u.port() {
        Some(port) => format!("{}://{host}:{port}", u.scheme()),
        None => format!("{}://{host}", u.scheme()),
    })
}

/// `argus repro tests` / `argus repro run` (docs/adr/0040). Exits 1 when a run's verdict is not
/// what it was for, 2 when a run could not be reported.
async fn repro_command(command: ReproCommand) -> anyhow::Result<()> {
    let env = |k: &str| std::env::var(k).ok();
    match command {
        ReproCommand::Tests { target, out, session, issue } => {
            let (url, key) = pipeline_target(&target.api.url, target.api_key, &env)?;
            let generated = repro_run::fetch_tests(&url, &key, &target.project, &issue, session.as_deref()).await?;
            if generated["manifest"]["status"] != "generated" {
                bail!("no test generated for issue {issue}: {}", generated["manifest"]["reason"].as_str().unwrap_or("no reason given"));
            }
            repro_run::write_files(&out, &generated)?;
            for f in generated["files"].as_array().into_iter().flatten() {
                println!("{}", out.join(f["path"].as_str().unwrap_or_default()).display());
            }
            Ok(())
        }
        ReproCommand::Run(run) => {
            let ReproRunArgs {
                target,
                base_url,
                config,
                project_dir,
                out,
                browser,
                node,
                timeout,
                verify_fix,
                fix_attempt,
                release,
                artifact_set,
                commit,
                session,
                queued,
                issue,
            } = *run;
            let (url, key) = pipeline_target(&target.api.url, target.api_key, &env)?;
            let args = repro_run::RunArgs {
                url,
                key,
                project: target.project,
                base_url,
                config,
                project_dir,
                out,
                browser,
                node,
                timeout: Duration::from_secs(timeout.max(10)),
                verify_fix,
                fix_attempt,
                release,
                artifact_set,
                commit,
                session,
            };
            let mut all_as_meant = true;
            let jobs: Vec<(String, Option<String>, Option<String>)> = if queued {
                let v = client::get_json(&args.url, &args.key, &format!("/api/v1/projects/{}/repro/run-requests", args.project), &[]).await?;
                v["data"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|r| {
                        Some((r["issue_id"].as_str()?.to_string(), r["id"].as_str().map(str::to_string), r["base_url"].as_str().map(str::to_string)))
                    })
                    .collect()
            } else {
                vec![(issue.unwrap_or_default(), None, None)]
            };
            if queued && jobs.is_empty() {
                println!("no queued run requests");
            }
            for (issue, request, base) in jobs {
                match repro_run::run_issue(&args, &issue, request.as_deref(), base.as_deref()).await {
                    Ok(stored) => all_as_meant &= repro_run::print_verdict(&stored, args.verify_fix),
                    Err(e) => {
                        eprintln!("argus repro run {issue}: {e:#}");
                        std::process::exit(2);
                    }
                }
            }
            if !all_as_meant {
                std::process::exit(1);
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod pipeline_target_tests {
    use super::pipeline_target;
    use std::collections::HashMap;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let m: HashMap<String, String> = pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        move |k: &str| m.get(k).cloned()
    }

    #[test]
    fn an_api_key_keeps_argus_url_and_the_upload_key_goes_to_the_dsn_host() {
        let private = "https://argus.example.com";
        let both = env(&[("ARGUS_UPLOAD_KEY", "argus_uk_1"), ("ARGUS_DSN", "https://argus_ik_1@argus-in.example.com")]);
        // A fix or admin key: the private hostname as before, whatever else is set.
        assert_eq!(pipeline_target(private, Some("argus_fk_1".into()), &both).unwrap(), (private.to_string(), "argus_fk_1".to_string()));
        // The upload key alone: the DSN's host (the public ingest hostname of a split deployment).
        assert_eq!(pipeline_target(private, None, &both).unwrap(), ("https://argus-in.example.com".to_string(), "argus_uk_1".to_string()));
        assert_eq!(pipeline_target(private, Some(String::new()), &both).unwrap().0, "https://argus-in.example.com");
        // A port is kept; a DSN that does not parse, or none, leaves ARGUS_URL.
        let port = env(&[("ARGUS_UPLOAD_KEY", "u"), ("ARGUS_DSN", "http://k@127.0.0.1:57931/")]);
        assert_eq!(pipeline_target(private, None, &port).unwrap().0, "http://127.0.0.1:57931");
        assert_eq!(pipeline_target(private, None, &env(&[("ARGUS_UPLOAD_KEY", "u"), ("ARGUS_DSN", "not a dsn")])).unwrap().0, private);
        assert_eq!(pipeline_target(private, None, &env(&[("ARGUS_UPLOAD_KEY", "u")])).unwrap().0, private);
        // No key at all: refused with what to set; the error never names a key value.
        let e = pipeline_target(private, None, &env(&[("ARGUS_DSN", "https://secret@argus-in.example.com")])).unwrap_err().to_string();
        assert!(e.contains("ARGUS_UPLOAD_KEY") && !e.contains("secret"), "{e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_github_pull_request_run_names_its_change_and_nothing_else_does() {
        let env = |vars: &'static [(&'static str, &'static str)]| move |k: &str| vars.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string());
        let pr = env(&[
            ("GITHUB_EVENT_NAME", "pull_request"),
            ("GITHUB_REF", "refs/pull/12/merge"),
            ("GITHUB_SERVER_URL", "https://github.com/"),
            ("GITHUB_REPOSITORY", "acme/app"),
            ("GITHUB_HEAD_REF", "argus/fix-7"),
        ]);
        assert_eq!(github_change(&pr), (Some("https://github.com/acme/app/pull/12".into()), Some("argus/fix-7".into())));
        // A push or a deploy workflow has no pull request: nothing is guessed.
        let push = env(&[
            ("GITHUB_EVENT_NAME", "push"),
            ("GITHUB_REF", "refs/heads/main"),
            ("GITHUB_SERVER_URL", "https://github.com"),
            ("GITHUB_REPOSITORY", "acme/app"),
        ]);
        assert_eq!(github_change(&push), (None, None));
        let odd = env(&[
            ("GITHUB_EVENT_NAME", "pull_request"),
            ("GITHUB_REF", "refs/pull/x/merge"),
            ("GITHUB_SERVER_URL", "https://github.com"),
            ("GITHUB_REPOSITORY", "a/b"),
        ]);
        assert_eq!(github_change(&odd), (None, None));
    }

    #[test]
    fn df_output_of_linux_and_macos_is_read_from_the_end() {
        let linux = "Filesystem     1024-blocks     Used Available Capacity Mounted on\n/dev/nvme0n1p1    30297152 10250000  20030768      34% /\n";
        let d = parse_df(linux).unwrap();
        assert_eq!((d.total_bytes, d.free_bytes), (30_297_152 * 1024, 20_030_768 * 1024));
        // A device name with a space (macOS volumes) and the usual header.
        let mac = "Filesystem 1024-blocks Used Available Capacity  Mounted on\nmap auto_home 0 0 0 100% /System/Volumes/Data/home\n";
        assert_eq!(parse_df(mac).unwrap().total_bytes, 0);
        assert!(parse_df("garbage").is_none());
    }

    #[test]
    fn the_new_operator_commands_parse() {
        Cli::try_parse_from(["argus", "alarms", "--database-url", "postgres://x", "--json", "--window-minutes", "30"]).unwrap();
        Cli::try_parse_from(["argus", "capacity", "--database-url", "postgres://x", "--profile", "r.json", "--format", "json"]).unwrap();
        Cli::try_parse_from(["argus", "jobs", "--database-url", "postgres://x", "metrics", "--minutes", "5"]).unwrap();
        assert!(Cli::try_parse_from(["argus", "jobs", "--database-url", "postgres://x", "metrics", "--project", "app"]).is_err(), "--project needs --tenant");
    }
}
