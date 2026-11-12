# ADR 0001 — Mimari temel ve RFC v0.3'ten sapmalar

Durum: kabul · 2026-11-12 · Kaynak: `docs/rfc/architecture-rfc-v0.3.md`

## Karar
RFC v0.3 §2 karar tablosu olduğu gibi uygulanır: bağımsız monorepo, Rust (axum/Tokio/SQLx) backend, Postgres,
Postgres lease kuyruğu, dosya sistemi/S3 uyumlu özel artifact deposu, kendi TS collector'larımız, tek Expo native
modül, sürümlü kendi JSON batch protokolümüz, deterministik fingerprint, salt-okunur MCP, statik React dashboard,
tek sunucu Compose dağıtımı. ClickHouse, mobil Rust core ve web WASM **yok**; eklenmeleri ayrı ADR + benchmark ister.

## Uygulamada alınan somut kararlar
| Konu | Karar | Neden |
|---|---|---|
| Tek binary | `argus server|worker|all|migrate|bootstrap|artifacts|mcp|doctor` | RFC §4: server ve worker aynı image'ın iki komutu |
| Ek crate'ler | `crates/blobstore`, `crates/e2e` (RFC dizin tablosunda yok) | Blob deposu server+worker tarafından paylaşılıyor; e2e gerçek PG ile kabul testleri |
| Sorgu katmanı | MCP, query API'nin HTTP istemcisidir (PAT ile) | RFC §17: MCP ayrı SQL katmanı olmamalı; tek yetkilendirme yolu |
| SQLx | Runtime sorgular, derleme zamanı makrosu yok | Offline cache/CI drift yükü yok; doğruluk e2e testleriyle |
| Migration | Gömülü, ileri-yönlü, advisory lock'lu kendi runner'ımız | Tek yetkili job; server/worker şema uyuşmazlığında başlamaz |
| Event → job | RFC'nin (A) seçeneği: kabul edilen event başına bir job | (B) batch-job alternatifi ölçüm + ADR olmadan varsayılan olamaz (RFC §11) |
| Retention | 14 gün `events` (haftalık partition drop) + 30 gün `error_events` projeksiyonu | RFC §20'nin önerdiği ikinci yol |
| Android exit-info | Sunucu sınıflandırır: `crash` / `anr` / `observation` | Tek occurrence kuralı istemci sürümünden bağımsız düzeltilebilir |
| Varsayılan port | 8787 | — |

## Bilinçli olarak yapılmayanlar (RFC kapsamında ama henüz yok)
- S3/R2 blob adaptörü (yalnız dosya sistemi adaptörü var; arayüz hazır).
- Upload anındaki artifact doğrulaması ayrı, süre limitli child process'te (`argus check-artifact`, env'siz) çalışır; ancak
  **bellek/CPU rlimit'i yok** (container limitine dayanır) ve worker'ın symbolication'ı hâlâ process içi blocking pool'dadır.
- Alerting: generic imzalı webhook var (yeni issue / regresyon, cooldown dedup, SSRF koruması, at-least-once). Slack/Telegram'a özel
  adaptör, spike kuralı, incident birleştirme ve mesaj güncelleme yok.
- Triage agent ve fix runner (RFC §18, P3), OTLP receiver, pgvector.
- Hosted çok kullanıcılı SaaS kimlik doğrulaması (RFC: ayrı güvenlik kapısı).
