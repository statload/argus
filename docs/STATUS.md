# Durum: RFC v0.3 kabul matrisine karşı ne doğrulandı?

Son güncelleme: 2026-11-12. "Geçiyor" = bu repodaki otomatik test gerçek Postgres + gerçek HTTP sunucu + gerçek worker ile geçiyor.
"Yazıldı, doğrulanmadı" = kod var ama iddia edilen ortamda (cihaz, gerçek framework build'i, üretim) çalıştırılmadı.

## Aşamalar
| Aşama | Durum |
|---|---|
| **P0-A** server temeli: ingest, artifact upload, symbolication worker, sonuç API'si | **Geçiyor** (`crates/e2e/tests/p0a.rs`, 8 test) + gerçek binary ile duman testi |
| **P0-B** cihazdan gerçek crash zinciri | **Yazıldı, cihazda doğrulanmadı.** Expo modülü + RN SDK kodu var; saf mantık (snapshot codec, UUIDv5, dedup) Swift/Kotlin testleriyle ve KSCrash 2.6.1 ile macOS'ta uçtan uca denendi. iOS/Android cihaz, `pod install`, Gradle/R8 build'i çalıştırılmadı |
| **P1** browser/Next/node capture, gruplama, query API, MCP, dashboard, alerting | **Geçiyor.** Server tarafı `product.rs` (11 test). Capture yolları **gerçek** Next 15.5 + tRPC 11 + BullMQ 6 + headless Chrome ile: `scripts/p1-real-e2e.sh` → 11 hata yolu, 11 issue, doğru TS dosya/satır/fonksiyon, tarayıcı→sunucu trace'i, Node fatal çıkış kodu korunuyor |
| **P2** SNK geçişi | Başlanmadı (SNK reposuna dokunulmadı) |
| **P3** triage agent | Başlanmadı. Salt-okunur kanıt paketi (`get_investigation_bundle`) hazır |
| **P4** ClickHouse, mobil Rust core, fix runner, hosted auth | Kapsam dışı (ADR gerekir) |

## RFC §23 test matrisi
| Test | Durum | Kanıt |
|---|---|---|
| P0-A HTTP ingest + artifact upload + worker restart | Geçiyor | `p0a::js_event_before_artifact_then_reprocess`, `worker_crash_after_claim_…` |
| Server commit sonrası ACK kaybı | Geçiyor | `p0a::ack_loss_retry_creates_one_occurrence` |
| Missing/wrong map → açık durum, yanlış satır yok | Geçiyor | `p0a::js_event_…`, `wrong_or_missing_dsym_never_yields_source_lines`, R8 `invalid_artifact` |
| Worker claim sonrası crash | Geçiyor | `p0a::worker_crash_after_claim_is_recovered_without_double_effects`, `poison_job_…` |
| Android Java/Kotlin crash, R8 açık | Sunucu tarafı geçiyor (elle yazılmış mapping; **Retrace karşılaştırması yok**) | `p0a::android_r8_mapping_resolves_inline_frames` |
| Android handler + exit-info aynı crash | Sunucu tarafı geçiyor; modül dedup'ı JVM testli, cihazda değil | `p0a::exit_info_for_an_already_captured_crash_…` |
| OS kill / force-stop / OOM crash sayılmaz | Sunucu sınıflandırması geçiyor | aynı test (`LOW_MEMORY` → observation) |
| Android native signal (API 31+ tombstone) | Parser birim testli (AOSP şemasından); **gerçek tombstone + ELF ile doğrulanmadı** | `symbolication::tombstone::tests` |
| Tenant A token → B verisi | Geçiyor | `product::tenant_isolation_holds_at_api_and_database_level` |
| Nested PII, URL path/query, exception message | Geçiyor (DB'de) | `product::hostile_and_malformed_input_…`, `domain::scrub::tests` |
| Parser bomb / büyük map / aşırı JSON | Kısmen: gzip bomb, derin JSON, batch/istek limitleri geçiyor. Upload doğrulaması ayrı, süre limitli child process'te (canlı sunucuda elle doğrulandı); **bellek rlimit'i ve otomatik bomb testi yok** | aynı test |
| Subject delete + geç offline upload | Geçiyor | `product::subject_deletion_removes_data_and_blocks_late_uploads` |
| tRPC/BullMQ/Next/Node fatal semantiği | **Gerçek kütüphanelerle geçiyor**: Next SSR/RSC/route/action, tRPC (HTTP batch dahil, beklenen 4xx = warning), BullMQ attempt'leri, Node uncaught (exit 1 korunuyor, sonraki açılışta drain) | `scripts/p1-real-e2e.sh`, `examples/next-trpc` |
| Browser uncaught / rejection / React boundary | **Gerçek Chrome'da geçiyor** (deploy edilen build'in kendi map'iyle doğru TS satırı). Reload/storage-denied/beacon yalnız SDK testlerinde (happy-dom) | `scripts/p1-real-e2e.sh`, `packages/sdk-browser/test` |
| Offline event → app kill → relaunch | Yazıldı, cihazda doğrulanmadı | — |
| P0-B cihaz crash → restart → upload → symbolication | **Doğrulanmadı** | — |
| Hermes unhandled rejection + late handled | Fake'lerle testli; gerçek Hermes'te değil | `packages/sdk-react-native/test` |
| Pre-JS iOS crash, context torn-write / logout | Saf mantık testli + macOS KSCrash denemesi; iOS cihazda değil | `packages/expo-observability/README.md` |
| Aynı release, farklı OTA / rollback | Sunucu modeli hazır (artifact set başına tam eşleşme, parent set); **iki gerçek OTA ile test edilmedi** | — |
| Backup restore | Script'ler yazıldı (`deploy/backup.sh`, `restore-drill.sh`); **çalıştırılmadı** | — |
| CH success + PG completion timeout | Uygulanamaz (ClickHouse yok) | — |
| Alert: fırtınada tek mesaj, imza, retry/dead, yapılandırılmadan gönderim yok | Geçiyor | `product::alerts_fire_once_per_incident_signed_and_only_when_configured`, `worker::alert::tests` (SSRF adres listesi) |
| LLM quota / prompt injection | Uygulanamaz (dahili triage yok); MCP araçları salt-okunur, çıktılar "untrusted" uyarılı | `mcp::tests` |

## P1 gerçek kütüphane koşusunun bulduğu ve düzeltilen hatalar
Fake'lerle yeşil olan ama gerçek build'de ortaya çıkanlar (hepsi düzeltildi, koşu tekrar yeşil):
- Webpack kaynak adında scope'lu paket adı (`webpack://@scope/app/./x.ts`) yanlış kırpılıyordu.
- Fonksiyon adları minified (`e`, `g`) kalıyor veya çağrı noktasından yanlış tahmin ediliyordu → ad artık orijinal kaynaktan (`sourcesContent`) okunuyor, bulunamazsa boş bırakılıyor.
- Tarayıcı same-origin isteklere `traceparent` koymuyordu → tarayıcı↔sunucu trace'i birleşmiyordu.
- Next route handler / tRPC fetch adaptörü için istek span'i yoktu → `wrapFetchHandler` eklendi; batch'teki her prosedür artık ortak istek span'inin çocuğu.
- SDK'nın kendi sarmalayıcı frame'leri uygulama kodu sayılıyordu (BullMQ stack'i `partial` çıkıyordu).

Bu koşunun kapsamadıkları: Turbopack build'i, Edge runtime, Pages Router, `next dev`, Safari/Firefox, BullMQ `stalled`/worker `error` sinyalleri, artifact'tan önce gelen event (o yol `p0a.rs`'de testli).

## Ölçümler
Tek bir duman düzeyi ölçüm var (`scripts/bench-ingest.py`, 2026-11-12): release build, 8 istemci × 40 batch × 50 event = 16.000 event, %1 hata.

| Ölçü | Sonuç | RFC başlangıç hedefi |
|---|---|---|
| Kabul (ACK) gecikmesi | p50 4,4 ms · p95 7,8 ms · max 32 ms | p95 < 200 ms |
| Son ACK'ten kuyruğun boşalmasına | 6,9 sn (≈2.200 event/sn, worker concurrency 4, event başına job) | normal işleme lag < 10 sn |
| Session timeline (200 event) | p95 4,6 ms | p95 < 500 ms |
| Issue listesi | p95 1,6 ms | — |

**Bu sayılar kapasite kanıtı değildir:** istemci ve sunucu aynı 8 çekirdekli geliştirme makinesinde, ağ yok, Postgres `fsync=off`
(`scripts/dev-pg.sh`), veri kümesi küçük ve boş tabloyla başlıyor. Gerçek donanımda, `fsync` açıkken ve 14 günlük veriyle tekrar ölçülmeli.
16.000 event'lik burst'te kuyruk boşalması 10 sn hedefine yakın; (B) batch-job alternatifi için ölçüm gerekçesi bu.

## Ölçülmeyenler
Kapasite, bytes/event, WAL/index büyümesi, SDK startup/JS frame etkisi, aylık maliyet: **ölçülmedi.**
Docker image'ı ve Compose profili yazıldı ama bu makinede build edilip çalıştırılmadı (Docker daemon kapalıydı).
Lisans kaydı metadata düzeyinde; hukuki inceleme değil.
