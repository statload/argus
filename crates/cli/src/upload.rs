//! `argus artifacts …` — build identity, manifest creation and upload.
//!
//! The CLI computes hashes and (for native files) the debug ids actually present in each file,
//! so what the manifest declares is what the server will verify.

use anyhow::{Context, bail};
use argus_domain::artifact::{ArtifactKind, DeclaredDebugId, Manifest, ManifestFile};
use clap::{Args, Subcommand};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};

use crate::client;

#[derive(Args, Clone)]
pub struct UploadAuth {
    #[arg(long, env = "ARGUS_URL", default_value = "http://127.0.0.1:8787")]
    url: String,
    #[arg(long, env = "ARGUS_UPLOAD_KEY", hide_env_values = true)]
    upload_key: String,
}

#[derive(Subcommand)]
#[allow(clippy::large_enum_variant)] // parsed once per process
pub enum ArtifactsCommand {
    /// Print a new immutable artifact set id. Generate it at build start and embed it in the app.
    NewId {
        /// Readable prefix, e.g. `ios-1.2.0-34`.
        #[arg(long, default_value = "build")]
        prefix: String,
    },
    /// Create the manifest, upload every file and finalize the set.
    Upload {
        #[command(flatten)]
        auth: UploadAuth,
        #[arg(long, env = "ARGUS_ARTIFACT_SET_ID")]
        set_id: String,
        /// ios | android | web | node
        #[arg(long)]
        platform: String,
        #[arg(long)]
        release: Option<String>,
        #[arg(long)]
        dist: Option<String>,
        #[arg(long)]
        native_release: Option<String>,
        #[arg(long)]
        native_build: Option<String>,
        #[arg(long)]
        runtime_version: Option<String>,
        /// OTA update id.
        #[arg(long)]
        update_id: Option<String>,
        /// Mark as an OTA update (not embedded in the native binary).
        #[arg(long)]
        ota: bool,
        #[arg(long, env = "ARGUS_GIT_SHA")]
        git_sha: Option<String>,
        /// Artifact set of the native build this OTA update runs on.
        #[arg(long)]
        parent_set_id: Option<String>,
        /// Prefix removed from JS file paths to form `bundle_name` (e.g. the build output dir).
        #[arg(long)]
        strip_prefix: Option<PathBuf>,
        /// Prefix added to `bundle_name` (e.g. `/_next/` or `~/`).
        #[arg(long, default_value = "")]
        url_prefix: String,
        /// Print the manifest and exit without uploading.
        #[arg(long)]
        dry_run: bool,
        /// Files or directories: *.map, *.js/*.bundle/*.jsbundle, *.dSYM, mapping.txt, *.so
        #[arg(required = true)]
        paths: Vec<PathBuf>,
    },
    /// Show the status of an artifact set.
    Status {
        #[command(flatten)]
        auth: UploadAuth,
        set_id: String,
    },
}

struct Found {
    path: PathBuf,
    file: ManifestFile,
}

fn sha256_file(path: &Path) -> anyhow::Result<(String, u64)> {
    let mut f = std::fs::File::open(path).with_context(|| format!("cannot open {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1024 * 1024];
    let mut size = 0u64;
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        size += n as u64;
        hasher.update(&buf[..n]);
    }
    Ok((hex::encode(hasher.finalize()), size))
}

fn classify(path: &Path) -> Option<ArtifactKind> {
    let name = path.file_name()?.to_str()?;
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".map") {
        return Some(ArtifactKind::Sourcemap);
    }
    if lower == "mapping.txt" || lower.ends_with(".mapping.txt") {
        return Some(ArtifactKind::Proguard);
    }
    if lower.ends_with(".so") || lower.ends_with(".so.dbg") {
        return Some(ArtifactKind::Elf);
    }
    if path.components().any(|c| c.as_os_str() == "DWARF") && path.to_string_lossy().contains(".dSYM/") {
        return Some(ArtifactKind::Dsym);
    }
    if lower.ends_with(".js")
        || lower.ends_with(".mjs")
        || lower.ends_with(".cjs")
        || lower.ends_with(".bundle")
        || lower.ends_with(".jsbundle")
        || lower.ends_with(".hbc")
    {
        return Some(ArtifactKind::JsBundle);
    }
    None
}

fn is_hermes_map(path: &Path) -> bool {
    // Hermes-composed maps carry Metro's function map; that is what makes them "hermes" maps.
    let mut head = vec![0u8; 256 * 1024];
    let n = std::fs::File::open(path).and_then(|mut f| f.read(&mut head)).unwrap_or(0);
    let head = &head[..n];
    let needle = b"x_facebook_sources";
    head.windows(needle.len()).any(|w| w == needle) || std::fs::read(path).is_ok_and(|all| all.len() > n && all.windows(needle.len()).any(|w| w == needle))
}

fn bundle_name(path: &Path, strip_prefix: Option<&Path>, url_prefix: &str) -> String {
    let rel =
        strip_prefix.and_then(|p| path.strip_prefix(p).ok()).map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from(path.file_name().unwrap_or_default()));
    let rel = rel.to_string_lossy().replace('\\', "/");
    format!("{url_prefix}{}", rel.trim_start_matches('/'))
}

fn collect(paths: &[PathBuf], strip_prefix: Option<&Path>, url_prefix: &str) -> anyhow::Result<Vec<Found>> {
    let mut files: Vec<PathBuf> = Vec::new();
    for p in paths {
        if !p.exists() {
            bail!("{} does not exist", p.display());
        }
        if p.is_dir() {
            for entry in walkdir::WalkDir::new(p).follow_links(false) {
                let entry = entry?;
                if entry.file_type().is_file() && classify(entry.path()).is_some() {
                    files.push(entry.path().to_path_buf());
                }
            }
        } else {
            files.push(p.clone());
        }
    }
    files.sort();
    files.dedup();

    let mut out = Vec::new();
    for path in files {
        let Some(mut kind) = classify(&path) else { bail!("{}: cannot tell what kind of artifact this is", path.display()) };
        if kind == ArtifactKind::Sourcemap && is_hermes_map(&path) {
            kind = ArtifactKind::HermesSourcemap;
        }
        let (sha256, size) = sha256_file(&path)?;
        if size == 0 {
            bail!("{} is empty", path.display());
        }
        let name =
            strip_prefix.and_then(|p| path.strip_prefix(p).ok()).unwrap_or(&path).to_string_lossy().replace('\\', "/").trim_start_matches('/').to_string();
        let mut file = ManifestFile { kind, name, bundle_name: None, sha256, size, debug_id: None, debug_ids: vec![] };
        match kind {
            ArtifactKind::Sourcemap | ArtifactKind::HermesSourcemap => {
                let generated = path.with_extension(""); // foo.js.map -> foo.js
                file.bundle_name = Some(bundle_name(&generated, strip_prefix, url_prefix));
            }
            ArtifactKind::JsBundle => {
                file.name = bundle_name(&path, strip_prefix, url_prefix);
            }
            ArtifactKind::Dsym | ArtifactKind::Elf | ArtifactKind::Proguard => {
                // Validate locally with the same code the server runs, and declare what is inside.
                let checked = argus_symbolication::artifact_check::check(kind, &path, None).map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))?;
                file.debug_ids = checked.debug_ids.into_iter().map(|(debug_id, arch)| DeclaredDebugId { debug_id, arch }).collect();
            }
        }
        out.push(Found { path, file });
    }
    // The same file reached through two paths must not appear twice under one name.
    out.sort_by(|a, b| a.file.name.cmp(&b.file.name));
    out.dedup_by(|a, b| a.file.name == b.file.name);
    if out.is_empty() {
        bail!("no artifacts found in the given paths");
    }
    Ok(out)
}

fn print_set(set: &Value) {
    println!("artifact set {}  status={}", set["artifact_set_id"].as_str().unwrap_or("?"), set["status"].as_str().unwrap_or("?"));
    for f in set["files"].as_array().into_iter().flatten() {
        let ids: Vec<&str> = f["debug_ids"].as_array().into_iter().flatten().filter_map(|d| d["debug_id"].as_str()).collect();
        println!(
            "  {:<9} {:<17} {}{}{}",
            f["state"].as_str().unwrap_or("?"),
            f["kind"].as_str().unwrap_or("?"),
            f["name"].as_str().unwrap_or("?"),
            if ids.is_empty() { String::new() } else { format!("  [{}]", ids.join(", ")) },
            f["detail"].as_str().map(|d| format!("  — {d}")).unwrap_or_default(),
        );
    }
}

pub async fn run(cmd: ArtifactsCommand) -> anyhow::Result<()> {
    match cmd {
        ArtifactsCommand::NewId { prefix } => {
            let clean: String = prefix.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')).take(80).collect();
            println!("{}-{}", if clean.is_empty() { "build" } else { &clean }, uuid::Uuid::now_v7().simple());
        }
        ArtifactsCommand::Status { auth, set_id } => {
            let set = client::get_json(&auth.url, &auth.upload_key, &format!("/v1/artifact-sets/{set_id}"), &[]).await?;
            print_set(&set);
        }
        ArtifactsCommand::Upload {
            auth,
            set_id,
            platform,
            release,
            dist,
            native_release,
            native_build,
            runtime_version,
            update_id,
            ota,
            git_sha,
            parent_set_id,
            strip_prefix,
            url_prefix,
            dry_run,
            paths,
        } => {
            let found = collect(&paths, strip_prefix.as_deref(), &url_prefix)?;
            let manifest = Manifest {
                schema_version: 1,
                artifact_set_id: set_id.clone(),
                platform,
                release,
                dist,
                native_release,
                native_build,
                runtime_version,
                update_id,
                is_embedded: Some(!ota),
                git_sha,
                parent_artifact_set_id: parent_set_id,
                files: found.iter().map(|f| f.file.clone()).collect(),
            }
            .normalize()
            .map_err(|e| anyhow::anyhow!("invalid manifest: {e}"))?;
            if dry_run {
                println!("{}", serde_json::to_string_pretty(&manifest)?);
                return Ok(());
            }

            let http = client::http()?;
            let res = http
                .post(client::join(&auth.url, "/v1/artifact-sets"))
                .bearer_auth(&auth.upload_key)
                .json(&manifest)
                .send()
                .await
                .context("cannot reach server")?;
            let set = client::into_json(res).await?;

            let mut uploaded = std::collections::HashSet::new();
            for f in set["files"].as_array().into_iter().flatten() {
                let (Some(sha), Some(state)) = (f["sha256"].as_str(), f["state"].as_str()) else { continue };
                if state == "uploaded" || !uploaded.insert(sha.to_string()) {
                    continue;
                }
                let local = found.iter().find(|x| x.file.sha256 == sha).with_context(|| format!("server asks for unknown blob {sha}"))?;
                eprintln!("uploading {} ({} bytes)", local.path.display(), local.file.size);
                let file = tokio::fs::File::open(&local.path).await?;
                let res = http
                    .put(client::join(&auth.url, &format!("/v1/artifact-sets/{set_id}/files/{sha}")))
                    .bearer_auth(&auth.upload_key)
                    .header("content-type", "application/octet-stream")
                    .header("content-length", local.file.size)
                    .body(reqwest::Body::from(file))
                    .send()
                    .await?;
                let answer = client::into_json(res).await.with_context(|| format!("upload of {} failed", local.path.display()))?;
                // The project's artifact storage quota made room by evicting older builds (docs/adr/0034 §3).
                for e in answer["evicted"].as_array().into_iter().flatten() {
                    eprintln!(
                        "storage quota: evicted build {}{} ({} bytes freed); its events show \"artifact missing\" (evicted by quota) until it is uploaded again",
                        e["artifact_set_id"].as_str().unwrap_or("?"),
                        e["release"].as_str().map(|r| format!(" of release {r}")).unwrap_or_default(),
                        e["freed_bytes"].as_i64().unwrap_or(0)
                    );
                }
                if let (Some(used), Some(quota)) = (answer["storage"]["used_bytes"].as_i64(), answer["storage"]["quota_bytes"].as_i64()) {
                    eprintln!("project artifact storage: {used} of {quota} bytes");
                }
            }

            let res = http.post(client::join(&auth.url, &format!("/v1/artifact-sets/{set_id}/finalize"))).bearer_auth(&auth.upload_key).send().await?;
            let done = client::into_json(res).await?;
            print_set(&done);
            if let Some(n) = done["reprocess_queued"].as_u64().filter(|n| *n > 0) {
                println!("{n} waiting event(s) queued for reprocessing");
            }
            if done["status"] != "ready" {
                bail!("artifact set is not ready");
            }
        }
    }
    Ok(())
}
