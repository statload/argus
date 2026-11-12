//! End-to-end test harness: real Postgres (fresh database per test), real HTTP server on a
//! random port, real worker, filesystem blob store. The app connects as the `argus_app` role,
//! so row level security is exercised exactly as in production.
//!
//! Requires a reachable Postgres: `scripts/dev-pg.sh start` (or set `ARGUS_TEST_PG` to an
//! admin URL of a throwaway cluster).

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
    pub http: reqwest::Client,
    pub a: Tenant,
    _tmp: tempfile::TempDir,
}

fn admin_url() -> String {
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

    pub async fn start_with(mut config: argus_server::ServerConfig) -> Harness {
        let admin = admin_url();
        let name = format!("argus_t_{}", Uuid::new_v4().simple());
        let owner_url = with_db(&admin, &name, None);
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
            }
            sqlx::raw_sql(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}"))).execute(&mut conn).await.unwrap();
            migrate::run(&owner_url).await.expect("migrations");
            migrate::set_app_role_password(&owner_url, APP_PASSWORD).await.unwrap();
        }
        let app_url = with_db(&admin, &name, Some(("argus_app", APP_PASSWORD)));
        let db = Db::connect(&app_url, 8).await.expect("connect as argus_app");

        let tmp = tempfile::tempdir().unwrap();
        let blobs = BlobStore::open_fs(tmp.path()).await.unwrap();
        let a = Self::make_tenant(&db, "tenant-a", "app").await;

        config.bind = "127.0.0.1:0".parse().unwrap();
        config.secure_cookies = false;
        config.allow_insecure_webhooks = true;
        let state = argus_server::build_state(db.clone(), blobs.clone(), config);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let _ = argus_server::serve_on(listener, state).await;
        });

        let worker = Worker::new(
            db.clone(),
            blobs.clone(),
            WorkerConfig { owner: "test-worker".into(), concurrency: 4, lease_secs: 30.0, allow_private_webhook_targets: true, ..Default::default() },
        );
        Harness { base, db, blobs, worker, http: reqwest::Client::new(), a, _tmp: tmp }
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
