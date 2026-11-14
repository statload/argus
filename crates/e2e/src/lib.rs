//! End-to-end test harness: real Postgres (fresh database per test), real HTTP server on a
//! random port, real worker, filesystem blob store. The app connects as the `argus_app` role,
//! so row level security is exercised exactly as in production.
//!
//! Requires a reachable Postgres: `scripts/dev-pg.sh start` (or set `ARGUS_TEST_PG` to an
//! admin URL of a throwaway cluster).

pub mod schema;

use argus_blobstore::BlobStore;
use argus_storage_postgres::auth::KeyKind;
use argus_storage_postgres::sqlx::{self, Connection, PgConnection, Row};
use argus_storage_postgres::{Db, migrate};
use argus_worker::{Worker, WorkerConfig};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::Mutex;
use uuid::Uuid;

const APP_PASSWORD: &str = "argus_app_test";
static SETUP: Mutex<bool> = Mutex::const_new(false);

pub struct Tenant {
    pub tenant_id: Uuid,
    pub project_id: Uuid,
    pub slug: String,
    pub ingest_key: String,
    pub upload_key: String,
    pub read_key: String,
    pub admin_key: String,
}

pub struct Harness {
    pub base: String,
    pub db: Db,
    pub blobs: BlobStore,
    pub worker: Arc<Worker>,
    /// The server's state, for what has no HTTP surface (flushing in-memory counters).
    pub server: argus_server::SharedState,
    pub http: reqwest::Client,
    pub a: Tenant,
    /// The test database, as the runtime role (what a worker process connects with).
    pub app_url: String,
    /// The test database, as the cluster's superuser: fault injection (row locks held on
    /// purpose, backends terminated, connections refused) acts through it.
    pub owner_url: String,
    /// Name of the test database.
    pub db_name: String,
    /// Root of the filesystem blob store, for a worker in another process.
    pub blob_dir: PathBuf,
    /// The role that ran the migrations and owns the schema: the cluster's superuser, or a
    /// plain role (`Options::schema_owner_not_superuser`).
    pub schema_owner: String,
    _tmp: tempfile::TempDir,
}

/// What a test can vary about the harness beyond the server settings.
#[derive(Default)]
pub struct Options {
    pub config: argus_server::ServerConfig,
    pub worker: WorkerConfig,
    /// Also serve the remote MCP endpoint (public URL = the harness's own address).
    pub remote_mcp: bool,
    /// Run the migrations as a fresh role that is neither superuser nor BYPASSRLS and owns the
    /// database (managed Postgres: RDS's master user). FORCE row level security then binds the
    /// owner too, which a superuser-owned schema never shows.
    pub schema_owner_not_superuser: bool,
}

pub fn admin_url() -> String {
    std::env::var("ARGUS_TEST_PG").unwrap_or_else(|_| "postgres://postgres@127.0.0.1:54329/postgres".into())
}

fn with_db(url: &str, db: &str, user: Option<(&str, &str)>) -> String {
    // postgres://user[:pw]@host:port/dbname → swap credentials and database.
    let (scheme, rest) = url.split_once("://").expect("postgres url");
    let (creds, hostpart) = rest.split_once('@').expect("user@host in url");
    let host = hostpart.split('/').next().unwrap_or(hostpart);
    let creds = match user {
        Some((u, p)) => format!("{u}:{p}"),
        None => creds.to_string(),
    };
    format!("{scheme}://{creds}@{host}/{db}")
}

pub fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures").canonicalize().expect("fixtures dir")
}

pub fn sha256(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

pub fn now_iso() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

impl Harness {
    pub async fn start() -> Harness {
        Self::start_with(argus_server::ServerConfig::default()).await
    }

    pub async fn start_with(config: argus_server::ServerConfig) -> Harness {
        Self::start_custom(config, WorkerConfig::default()).await
    }

    /// Like `start_with`, with worker settings a test needs (SMTP relay, public URL). Owner,
    /// lease and the private-target switch are always the harness's own.
    pub async fn start_custom(config: argus_server::ServerConfig, worker_config: WorkerConfig) -> Harness {
        // Release traffic is written with every batch, so a test reads exact counts right after
        // an ingest (production defers it; see `start_deferring_release_traffic`).
        Self::start_inner(config, worker_config, 0.0, false).await
    }

    /// A server that also serves the remote MCP endpoint and its OAuth server, with the harness's
    /// own `http://127.0.0.1:<port>` as public URL.
    pub async fn start_with_remote_mcp() -> Harness {
        Self::start_with_remote_mcp_config(argus_server::ServerConfig::default()).await
    }

    /// As `start_with_remote_mcp`, with the given server settings.
    pub async fn start_with_remote_mcp_config(config: argus_server::ServerConfig) -> Harness {
        Self::start_inner(config, WorkerConfig::default(), 0.0, true).await
    }

    /// A server that defers release traffic like production does, with the given interval.
    /// Nothing flushes in the background here: tests call `server.traffic.flush` themselves.
    pub async fn start_deferring_release_traffic(interval_secs: f64) -> Harness {
        Self::start_inner(argus_server::ServerConfig::default(), WorkerConfig::default(), interval_secs, false).await
    }

    /// A harness with everything [`Options`] can vary.
    pub async fn start_options(o: Options) -> Harness {
        Self::start_full(o.config, o.worker, 0.0, o.remote_mcp, o.schema_owner_not_superuser).await
    }

    async fn start_inner(config: argus_server::ServerConfig, worker_config: WorkerConfig, release_traffic_interval_secs: f64, remote_mcp: bool) -> Harness {
        Self::start_full(config, worker_config, release_traffic_interval_secs, remote_mcp, false).await
    }

    async fn start_full(
        mut config: argus_server::ServerConfig,
        worker_config: WorkerConfig,
        release_traffic_interval_secs: f64,
        remote_mcp: bool,
        plain_owner: bool,
    ) -> Harness {
        let admin = admin_url();
        let name = format!("argus_t_{}", Uuid::new_v4().simple());
        let owner_url = with_db(&admin, &name, None);
        let schema_owner;
        {
            // Serialize cluster-level setup (role creation, stale database cleanup).
            let mut first = SETUP.lock().await;
            let mut conn = PgConnection::connect(&admin)
                .await
                .unwrap_or_else(|e| panic!("cannot reach test Postgres at {admin}: {e}\nstart one with scripts/dev-pg.sh start"));
            if !*first {
                *first = true;
                let stale = sqlx::query("SELECT datname FROM pg_database WHERE datname LIKE 'argus\\_t\\_%'").fetch_all(&mut conn).await.unwrap();
                for row in stale {
                    let db: String = row.get(0);
                    let _ = sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DROP DATABASE IF EXISTS {db} WITH (FORCE)"))).execute(&mut conn).await;
                }
                // Owner roles of plain-owner runs, now that their databases are gone.
                let roles = sqlx::query("SELECT rolname FROM pg_roles WHERE rolname LIKE 'argus\\_t\\_%\\_owner'").fetch_all(&mut conn).await.unwrap();
                for row in roles {
                    let role: String = row.get(0);
                    let _ = sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DROP ROLE IF EXISTS {role}"))).execute(&mut conn).await;
                }
            }
            if plain_owner {
                // The runtime role is cluster-wide; a plain owner could not create it.
                let role = format!("{name}_owner");
                for sql in [
                    "DO $$ BEGIN IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'argus_app') THEN CREATE ROLE argus_app NOLOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOBYPASSRLS; END IF; END $$".to_string(),
                    format!("CREATE ROLE {role} LOGIN NOSUPERUSER NOBYPASSRLS NOCREATEROLE NOCREATEDB PASSWORD '{APP_PASSWORD}'"),
                    format!("CREATE DATABASE {name} OWNER {role}"),
                ] {
                    sqlx::raw_sql(sqlx::AssertSqlSafe(sql)).execute(&mut conn).await.unwrap();
                }
                migrate::run(&with_db(&admin, &name, Some((&role, APP_PASSWORD)))).await.expect("migrations as a plain owner");
                schema_owner = role;
            } else {
                sqlx::raw_sql(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}"))).execute(&mut conn).await.unwrap();
                migrate::run(&owner_url).await.expect("migrations");
                schema_owner = sqlx::query("SELECT current_user::text").fetch_one(&mut conn).await.unwrap().get(0);
            }
            // Altering a cluster role needs more than a plain owner has: done as the superuser.
            migrate::set_app_role_password(&owner_url, APP_PASSWORD).await.unwrap();
        }
        let app_url = with_db(&admin, &name, Some(("argus_app", APP_PASSWORD)));
        // Server and worker share it: every lane slot, the job listener and the requests.
        let db = Db::connect(&app_url, 24).await.expect("connect as argus_app");

        let tmp = tempfile::tempdir().unwrap();
        let blobs = BlobStore::open_fs(tmp.path()).await.unwrap();
        let a = Self::make_tenant(&db, "tenant-a", "app").await;

        config.bind = "127.0.0.1:0".parse().unwrap();
        config.secure_cookies = false;
        config.allow_insecure_webhooks = true;
        config.release_traffic_interval_secs = release_traffic_interval_secs;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        if remote_mcp {
            config.mcp_public_url = Some(base.clone());
        }
        let state = argus_server::build_state(db.clone(), blobs.clone(), config);
        let server = state.clone();
        tokio::spawn(async move {
            let _ = argus_server::serve_on(listener, state).await;
        });

        let worker = Worker::new(
            db.clone(),
            blobs.clone(),
            // No debounce: a drain also evaluates the releases the drained events touched.
            WorkerConfig {
                owner: "test-worker".into(),
                concurrency: 4,
                lease_secs: 30.0,
                allow_private_webhook_targets: true,
                release_eval_delay_secs: 0.0,
                triage_delay_secs: 0.0,
                priority_delay_secs: 0.0,
                causal_link_delay_secs: 0.0,
                outcome_settle_secs: 0.0,
                monitoring: argus_server::monitoring::Config { delay_secs: 0.0, ..worker_config.monitoring },
                ..worker_config
            },
        );
        let blob_dir = tmp.path().to_path_buf();
        Harness { base, db, blobs, worker, server, http: reqwest::Client::new(), a, app_url, owner_url, db_name: name, blob_dir, schema_owner, _tmp: tmp }
    }

    pub async fn make_tenant(db: &Db, name: &str, slug: &str) -> Tenant {
        let tenant_id = db.create_tenant(name).await.unwrap();
        let project = db.create_project(tenant_id, slug, slug).await.unwrap();
        let key = |kind| db.create_api_key(tenant_id, Some(project.id), kind, "test");
        Tenant {
            tenant_id,
            project_id: project.id,
            slug: slug.into(),
            ingest_key: key(KeyKind::Ingest).await.unwrap(),
            upload_key: key(KeyKind::Upload).await.unwrap(),
            read_key: key(KeyKind::Read).await.unwrap(),
            admin_key: key(KeyKind::Admin).await.unwrap(),
        }
    }

    pub fn url(&self, path: &str) -> String {
        format!("{}{}", self.base, path)
    }

    /// Posts a batch; returns (status, body).
    pub async fn ingest_as(&self, key: &str, events: Vec<Value>, defaults: Value) -> (u16, Value) {
        let batch = json!({ "schema_version": 1, "batch_id": Uuid::now_v7(), "sdk": {"name": "e2e", "version": "0"}, "defaults": defaults, "events": events });
        let res = self.http.post(self.url("/v1/events")).bearer_auth(key).json(&batch).send().await.unwrap();
        let status = res.status().as_u16();
        (status, res.json().await.unwrap_or(Value::Null))
    }

    pub async fn ingest(&self, events: Vec<Value>, defaults: Value) -> Value {
        let (status, body) = self.ingest_as(&self.a.ingest_key, events, defaults).await;
        assert_eq!(status, 200, "ingest failed: {body}");
        body
    }

    /// Runs the worker until the queue is empty.
    pub async fn drain(&self) -> argus_worker::BatchOutcome {
        self.worker.drain(200).await.expect("worker drain")
    }

    pub async fn get_as(&self, key: &str, path: &str) -> (u16, Value) {
        let res = self.http.get(self.url(path)).bearer_auth(key).send().await.unwrap();
        let status = res.status().as_u16();
        (status, res.json().await.unwrap_or(Value::Null))
    }

    /// GET on tenant A's project with its read key; asserts 200 and returns the envelope.
    pub async fn get(&self, path: &str) -> Value {
        let (status, body) = self.get_as(&self.a.read_key, &format!("/api/v1/projects/{}{}", self.a.slug, path)).await;
        assert_eq!(status, 200, "GET {path} failed: {body}");
        body
    }

    pub async fn event(&self, event_id: &str) -> Value {
        self.get(&format!("/events/{event_id}")).await["data"].clone()
    }

    /// Registers a manifest, uploads every file and finalizes. Returns the finalize response.
    pub async fn upload_set(&self, t: &Tenant, mut manifest: Value, files: &[(&str, Vec<u8>)]) -> Value {
        for (name, bytes) in files {
            let entry = manifest["files"].as_array_mut().unwrap().iter_mut().find(|f| f["name"] == *name).unwrap_or_else(|| panic!("{name} not in manifest"));
            entry["sha256"] = json!(sha256(bytes));
            entry["size"] = json!(bytes.len());
        }
        let set_id = manifest["artifact_set_id"].as_str().unwrap().to_string();
        let res = self.http.post(self.url("/v1/artifact-sets")).bearer_auth(&t.upload_key).json(&manifest).send().await.unwrap();
        assert!(res.status().is_success(), "manifest rejected: {}", res.text().await.unwrap());
        for (name, bytes) in files {
            let res = self
                .http
                .put(self.url(&format!("/v1/artifact-sets/{set_id}/files/{}", sha256(bytes))))
                .bearer_auth(&t.upload_key)
                .body(bytes.clone())
                .send()
                .await
                .unwrap();
            assert!(res.status().is_success(), "upload of {name} rejected: {}", res.text().await.unwrap());
        }
        let res = self.http.post(self.url(&format!("/v1/artifact-sets/{set_id}/finalize"))).bearer_auth(&t.upload_key).send().await.unwrap();
        assert!(res.status().is_success(), "finalize rejected: {}", res.text().await.unwrap());
        res.json().await.unwrap()
    }

    /// Scalar query as the runtime role inside tenant A (RLS applies).
    pub async fn count(&self, sql: &'static str) -> i64 {
        let mut tx = self.db.tenant_tx(self.a.tenant_id).await.unwrap();
        sqlx::query(sql).fetch_one(&mut *tx).await.unwrap().get::<i64, _>(0)
    }
}

/// Minimal webhook receiver: records every request (headers + body) it gets.
pub async fn webhook_receiver(status: u16) -> (String, std::sync::Arc<tokio::sync::Mutex<Vec<(String, String)>>>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/hook", listener.local_addr().unwrap());
    let seen = std::sync::Arc::new(tokio::sync::Mutex::new(Vec::new()));
    let store = seen.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else { break };
            let store = store.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    let n = sock.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&buf).to_string();
                    if let Some((head, body)) = text.split_once("\r\n\r\n") {
                        let len = head
                            .lines()
                            .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0)))
                            .unwrap_or(0);
                        if body.len() >= len {
                            store.lock().await.push((head.to_string(), body.to_string()));
                            break;
                        }
                    }
                }
                let _ = sock.write_all(format!("HTTP/1.1 {status} X\r\ncontent-length: 0\r\nconnection: close\r\n\r\n").as_bytes()).await;
            });
        }
    });
    (url, seen)
}

/// One message accepted by [`smtp_sink`].
#[derive(Debug, Clone)]
pub struct SunkMail {
    /// The `AUTH` command line as sent, if any.
    pub auth: Option<String>,
    pub recipients: Vec<String>,
    /// Headers + body exactly as transmitted.
    pub data: String,
}

/// Minimal SMTP sink on a loopback port (no TLS): speaks just enough ESMTP for a client to hand
/// over a message and records it. `RCPT TO:<reject@…>` is refused with 550 to exercise failures.
pub async fn smtp_sink() -> (u16, std::sync::Arc<tokio::sync::Mutex<Vec<SunkMail>>>) {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = std::sync::Arc::new(tokio::sync::Mutex::new(Vec::new()));
    let store = seen.clone();
    tokio::spawn(async move {
        loop {
            let Ok((sock, _)) = listener.accept().await else { break };
            let store = store.clone();
            tokio::spawn(async move {
                let (read, mut write) = sock.into_split();
                let mut lines = BufReader::new(read).lines();
                let mut mail = SunkMail { auth: None, recipients: Vec::new(), data: String::new() };
                let _ = write.write_all(b"220 sink ESMTP\r\n").await;
                while let Ok(Some(line)) = lines.next_line().await {
                    let upper = line.to_ascii_uppercase();
                    let reply: &[u8] = if upper.starts_with("EHLO") {
                        b"250-sink\r\n250 AUTH PLAIN\r\n"
                    } else if upper.starts_with("AUTH") {
                        mail.auth = Some(line.clone());
                        b"235 ok\r\n"
                    } else if upper.starts_with("RCPT TO:") {
                        if upper.contains("<REJECT@") {
                            b"550 no such user\r\n"
                        } else {
                            mail.recipients.push(line[8..].trim().trim_matches(['<', '>']).to_string());
                            b"250 ok\r\n"
                        }
                    } else if upper == "DATA" {
                        let _ = write.write_all(b"354 go ahead\r\n").await;
                        while let Ok(Some(l)) = lines.next_line().await {
                            if l == "." {
                                break;
                            }
                            mail.data.push_str(&l);
                            mail.data.push('\n');
                        }
                        store.lock().await.push(mail.clone());
                        b"250 queued\r\n"
                    } else if upper == "QUIT" {
                        let _ = write.write_all(b"221 bye\r\n").await;
                        break;
                    } else {
                        b"250 ok\r\n"
                    };
                    let _ = write.write_all(reply).await;
                }
            });
        }
    });
    (port, seen)
}
