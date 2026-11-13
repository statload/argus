# Durum: RFC v0.3 kabul matrisine karşı ne doğrulandı?

Son güncelleme: 2026-11-12. "Geçiyor" = bu repodaki otomatik test gerçek Postgres + gerçek HTTP sunucu + gerçek worker ile geçiyor.
"Yazıldı, doğrulanmadı" = kod var ama iddia edilen ortamda (cihaz, gerçek framework build'i, üretim) çalıştırılmadı.

## Aşamalar
| Aşama | Durum |
|---|---|
| **P0-A** server temeli: ingest, artifact upload, symbolication worker, sonuç API'si | **Geçiyor** (`crates/e2e/tests/p0a.rs`, 8 test) + gerçek binary ile duman testi |
| **P0-B** cihazdan gerçek crash zinciri | **Android: geçiyor** — fiziksel cihaz (General Mobile G510, Android 12 / API 31) + emülatör Android 14 (API 34) ve **Android 10 (API 29)**: `scripts/android-crash-matrix.sh` 7/7, Google Retrace ile birebir, API 31+ gerçek OS tombstone. **iOS: simülatörde geçiyor** (`scripts/ios-crash-matrix.sh` 7/7 + çevrimdışı), fiziksel iPhone **ertelendi** (cihaz yok; TestFlight/canlıda bakılacak). İki OTA + rollback iki platformda da geçiyor (`scripts/ota-test.sh`). Expo 57 / RN 0.86 / Hermes Release build'leri |
| **P1** browser/Next/node capture, gruplama, query API, MCP, dashboard, alerting | **Geçiyor.** Server tarafı `product.rs` (11 test). Capture yolları **gerçek** Next 15.5 + tRPC 11 + BullMQ 6 + headless Chrome ile: `scripts/p1-real-e2e.sh` → 11 hata yolu, 11 issue, doğru TS dosya/satır/fonksiyon, tarayıcı→sunucu trace'i, Node fatal çıkış kodu korunuyor |
| **P2** SNK geçişi | Sürüyor: staging sunucusu AWS'te ayakta; workers entegrasyonu taslak PR'da (env ile seçilir, varsayılan Sentry). Web, mobil, admin, ajans sırada |
| **P3** inceleme, etki, ajan | Sürüyor. **Geçiyor:** otomatik regresyon tespiti (D1), etki analizi (D2), düzeltme doğrulaması (D5) — `crates/e2e/tests/insight.rs` (8 test), ADR 0007; yalnız API + MCP. Ajan kök neden hipotezleri (D3): bütçeli triage ajanı sahte sağlayıcıyla geçiyor — `crates/e2e/tests/triage.rs` (8 test), ADR 0008; **gerçek sağlayıcı API'sine karşı denenmedi (anahtar yok)**. İnceleme öncelikli panel (D4) başlanmadı. Salt-okunur kanıt paketi (`get_investigation_bundle`) hazır |
| **P4** ClickHouse, mobil Rust core, fix runner, hosted auth | Kapsam dışı (ADR gerekir) |

## RFC §23 test matrisi
| Test | Durum | Kanıt |
|---|---|---|
| P0-A HTTP ingest + artifact upload + worker restart | Geçiyor | `p0a::js_event_before_artifact_then_reprocess`, `worker_crash_after_claim_…` |
| Server commit sonrası ACK kaybı | Geçiyor — sunucu testi + **cihazda** (Android emülatör, yanıtı düşüren proxy): aynı event kimlikleri tekrar gönderiliyor, sunucu `duplicate` diyor, tek occurrence, ACK ulaşınca tekrar gönderim yok | `p0a::ack_loss_retry_creates_one_occurrence`, `scripts/android-ack-loss-test.sh` |
| Missing/wrong map → açık durum, yanlış satır yok | Geçiyor | `p0a::js_event_…`, `wrong_or_missing_dsym_never_yields_source_lines`, R8 `invalid_artifact` |
| Worker claim sonrası crash | Geçiyor | `p0a::worker_crash_after_claim_is_recovered_without_double_effects`, `poison_job_…` |
| Android Java/Kotlin crash, R8 açık | **Emülatörde geçiyor** (API 34): handler termination'ı koruyor, gerçek R8 8.12 mapping (v2.2, 24 MB) ile class/method/line + cause; çıktı **Google `retrace` ile satır satır aynı** | `scripts/android-crash-matrix.sh` |
| Android handler + exit-info aynı crash | **Emülatörde geçiyor**: 3 Java crash + force-stop'lar + exit kayıtları → fazladan issue yok | aynı betik, `p0a::exit_info_…` |
| OS kill / force-stop / OOM crash sayılmaz | Sunucu sınıflandırması geçiyor | aynı test (`LOW_MEMORY` → observation) |
| Android native signal (API 31+ tombstone) | **Geçiyor** (emülatör API 34, fiziksel cihaz API 31): gerçek OS tombstone'u ayrıştırılıyor; **uygulamanın kendi `.so`'sundaki crash ELF sembolleriyle** `crashlab.cpp` satırlarına çözülüyor, sonuç NDK `llvm-symbolizer` ile aynı. API <31'de tombstone yok (tasarım) | `scripts/android-crash-matrix.sh` |
| Tenant A token → B verisi | Geçiyor | `product::tenant_isolation_holds_at_api_and_database_level` |
| Nested PII, URL path/query, exception message | Geçiyor (DB'de) | `product::hostile_and_malformed_input_…`, `domain::scrub::tests` |
| Parser bomb / büyük map / aşırı JSON | Kısmen: gzip bomb, derin JSON, batch/istek limitleri geçiyor. Upload doğrulaması ayrı, süre limitli child process'te (canlı sunucuda elle doğrulandı); **bellek rlimit'i ve otomatik bomb testi yok** | aynı test |
| Subject delete + geç offline upload | Geçiyor | `product::subject_deletion_removes_data_and_blocks_late_uploads` |
| tRPC/BullMQ/Next/Node fatal semantiği | **Gerçek kütüphanelerle geçiyor**: Next SSR/RSC/route/action, tRPC (HTTP batch dahil, beklenen 4xx = warning), BullMQ attempt'leri, Node uncaught (exit 1 korunuyor, sonraki açılışta drain) | `scripts/p1-real-e2e.sh`, `examples/next-trpc` |
| Browser uncaught / rejection / React boundary | **Gerçek Chrome'da geçiyor** (deploy edilen build'in kendi map'iyle doğru TS satırı). Reload/storage-denied/beacon yalnız SDK testlerinde (happy-dom) | `scripts/p1-real-e2e.sh`, `packages/sdk-browser/test` |
| Offline crash → relaunch ×2 → online | **Simülatörde elle geçti**: sunucu kapalıyken crash + iki açılış, sunucu gelince tek occurrence, sonraki açılışta tekrar gönderim yok. ACK kaybı cihazda denenmedi (sunucu tarafı `p0a.rs`'de) | elle koşu, 2026-11-12 |
| P0-B cihaz crash → restart → upload → symbolication | **iOS simülatörde geçiyor**: native crash → yeniden açılış → ACK → worker → `CrashLabModule.swift:14` (dSYM), inline frame'ler dahil. Fiziksel cihaz ve Android yok | `scripts/ios-crash-matrix.sh` |
| Hermes unhandled rejection | **Gerçek Hermes'te geçiyor** (tracker çalışıyor, `App.tsx` satırı Hermes bytecode offset'inden çözülüyor). Late-handled yalnız fake'lerle | aynı betik, `packages/sdk-react-native/test` |
| Pre-JS iOS crash + normal JS sonrası crash, logout | **Simülatörde geçiyor**: JS'ten önceki crash session'sız ama build kimliğiyle gelir; operation içindeki crash `user-1` + operation_id taşır, raporu gönderen açılış logout edip `user-2` olsa da. Torn-write yalnız saf mantık testinde | aynı betik |
| Aynı release, farklı OTA / rollback | **iOS simülatör ve Android emülatörde geçiyor** (gerçek expo-updates, yerel güncelleme sunucusu): gömülü → OTA 1 → OTA 2 → rollback; aynı satır her bundle'da farklı yerde ve her event kendi map'iyle çözülüyor, rollback eski map'e dönüyor; OTA sırasında native crash doğru çözülüyor (Android: R8 mapping parent set'ten, iOS: dSYM UUID ile); dört bundle'ın hatası tek issue. **Gerçek EAS Update servisiyle de geçiyor** (Android emülatör: `eas update` ile iki güncelleme + `eas update:republish` ile rollback; EAS'in verdiği update id event'te) | `scripts/ota-test.sh android\|ios`, `scripts/eas-ota-test.sh` |
| Backup restore | Script'ler yazıldı (`deploy/backup.sh`, `restore-drill.sh`); **çalıştırılmadı** | — |
| CH success + PG completion timeout | Uygulanamaz (ClickHouse yok) | — |
| Alert: fırtınada tek mesaj, imza, retry/dead, yapılandırılmadan gönderim yok | Geçiyor | `product::alerts_fire_once_per_incident_signed_and_only_when_configured`, `worker::alert::tests` (SSRF adres listesi) |
| LLM quota / prompt injection | Bütçe dolunca yeni ücretli çağrı yapılmaz; olay içindeki talimat araç yetkisini genişletmez ve referanssız iddia saklanmaz (sahte sağlayıcıyla). MCP araçları salt-okunur, çıktılar "untrusted" uyarılı | `e2e triage::an_exhausted_budget_stops_the_call_and_says_why`, `triage::an_event_that_gives_orders_gets_no_tools_and_no_claims`, `mcp::tests` |

## P1 gerçek kütüphane koşusunun bulduğu ve düzeltilen hatalar
Fake'lerle yeşil olan ama gerçek build'de ortaya çıkanlar (hepsi düzeltildi, koşu tekrar yeşil):
- Webpack kaynak adında scope'lu paket adı (`webpack://@scope/app/./x.ts`) yanlış kırpılıyordu.
- Fonksiyon adları minified (`e`, `g`) kalıyor veya çağrı noktasından yanlış tahmin ediliyordu → ad artık orijinal kaynaktan (`sourcesContent`) okunuyor, bulunamazsa boş bırakılıyor.
- Tarayıcı same-origin isteklere `traceparent` koymuyordu → tarayıcı↔sunucu trace'i birleşmiyordu.
- Next route handler / tRPC fetch adaptörü için istek span'i yoktu → `wrapFetchHandler` eklendi; batch'teki her prosedür artık ortak istek span'inin çocuğu.
- SDK'nın kendi sarmalayıcı frame'leri uygulama kodu sayılıyordu (BullMQ stack'i `partial` çıkıyordu).

Bu koşunun kapsamadıkları: Turbopack build'i, Edge runtime, Pages Router, `next dev`, Safari/Firefox, BullMQ `stalled`/worker `error` sinyalleri, artifact'tan önce gelen event (o yol `p0a.rs`'de testli).

## iOS simülatör koşusunun bulduğu ve düzeltilen hatalar
- Simülatörde uygulamanın kendi binary'si sistem kütüphanesi sanılıyor, dSYM hiç sorulmuyordu (yol `CoreSimulator` içeriyor).
- Fatal JS hatası iki issue üretiyordu (JS event'i + React Native'in native abort'u `RCTFatalException`). Aynı process run'ın fatal JS event'i varsa native rapor artık yalnız timeline gözlemi.
- Açılıştan hemen sonraki native crash session'sız geliyordu (ilk context yazımı debounce'luydu) → ilk yazım ve session değişimi artık kalıcı.
- Collector'ın mangled Swift sembolleri artık okunur gösteriliyor.
- Örnek uygulamanın `.gitignore`'u `modules/crash-lab/ios` ve `android` kaynaklarını da yok sayıyordu; ilk commit'lerde bu dosyalar eksikti.
- Hermes: bytecode sütunu (0 tabanlı offset) ve composed map artık gerçek build ile uçtan uca doğrulandı.

Android emülatör koşusunun bulduğu: R8'in sentetik lambda frame'leri (`$r8$lambda$…`, `…$$ExternalSyntheticLambda0.run`) gösteriliyordu; Google Retrace gibi artık gizleniyor. Kotlin modülü ve config plugin ilk Gradle build'inde hatasız derlendi.

OTA koşusunun bulduğu: expo-updates bundle'ı cihazda kendi cache yoluyla adlandırıyor, map'in `bundle_name`'i ile eşleşmiyordu → tek map içeren artifact set'te eşleşme set kimliğiyle yapılıyor (`artifacts-v1.md` §1).

Android 10 koşusunun bulduğu: expo-updates etkin build'de fatal JS hatası Java tarafında `JavascriptException` olarak da yakalanıp ikinci issue oluyordu (iOS'taki `RCTFatalException`'ın karşılığı) → aynı tek-sayım kuralına alındı; yeniden işleme bir raporu gözleme çevirirse occurrence geri alınıyor (`p0a::native_wrapper_of_a_fatal_js_error_…`). Android 10'da tombstone ve OS çıkış nedeni yok (tasarım gereği), geri kalan her şey aynı.

Kendi `.so` testi bir hata buldu: tombstone'daki çağıran frame adresleri (`rel_pc`) zaten çağrı komutuna göre düzeltilmiş geliyor; üstüne bir daha `-1` uygulayınca bir önceki satır çıkıyordu. Düzeltildi; KSCrash'in ham dönüş adreslerinde `-1` sürüyor.

Fiziksel Android koşusunda SDK hatası çıkmadı; yalnız test betiğine kurulum sonrası ilk (yavaş) açılış için ısınma adımı eklendi. Tek cihaz ve tek Android sürümü: üretici kısıtları (Xiaomi/Huawei), Android 11 ve altı, düşük bellek denenmedi.

Simülatörün kanıtlamadıkları: gerçek cihazda sinyal teslimi, dosya koruması (kilitli cihaz), arm64e PAC adresleri, App Store/TestFlight build'i, bellek baskısı altında davranış.

## P2: ilk gerçek kurulumun bulduğu ve düzeltilen hatalar

| Bulgu | Düzeltme |
|---|---|
| İmajda veri dizini yoktu; named volume root sahipli oluştu, server `cannot open data dir` ile döngüye girdi | Dizin imajda servis kullanıcısıyla oluşturuluyor; CI imaj testi artık gerçek compose profilini (migrate + server + worker + bootstrap) ayağa kaldırıyor |
| `deploy.sh` uzak komutu ~100 sn sonra beklemeyi bırakıp başarı gibi bitiyordu | Komut durumu bitene kadar izleniyor; server sağlıklı değilse ve `/health` dönmüyorsa betik hata ile çıkıyor |
| SNK alarmları `captureMessage` + sabit fingerprint kullanıyor; SDK'da karşılığı yoktu | `captureMessage` ve uygulama seçimli `fingerprint` (wire-v1, sunucu, dört SDK) |
| Source map yüklemek için build ortamında Rust `argus` binary'si gerekiyordu | `argus-build upload` JS setlerini Node'dan HTTP ile yüklüyor; binary yalnız native semboller için |
| Yayınlanmamış SDK'yı `file:` tarball ile bağlamak Docker `pnpm fetch` adımını düşürüyor | SNK Dockerfile'larında `vendor/` fetch'ten önce kopyalanıyor (kalıcı çözüm: paketleri bir registry'de yayınlamak) |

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

### Gerçek donanımda ölçüm (2026-11-12, staging)

Ortam: AWS `t4g.small` (2 vCPU, 2 GB), 30 GB gp3, Postgres `fsync` açık, TLS (Caddy) arkasında, istemci Türkiye'den internet üzerinden.
`scripts/bench-ingest.py` varsayılanlarıyla (8 istemci × 40 batch × 50 event, %1 hata), ayrı bir `bench` projesine.

| Ölçü | Sonuç | Not |
|---|---|---|
| Kabul edilen | 16.000 event'in 3.100'ü (62 batch 200, 258 batch 429) | Proje başına varsayılan hız sınırı devrede: 200 event/sn sürekli, 2.000 burst (`ARGUS_INGEST_RATE` / `ARGUS_INGEST_BURST`) |
| Kabul (ACK) gecikmesi | p50 182 ms · p95 206 ms | Neredeyse tamamı ağ gidiş-dönüşü (aynı hattan issue listesi p50 182 ms); sunucu içi süre ayrıca ölçülmedi |
| Kuyruğun boşalması | son ACK'ten 4–6 sn sonra | Yük ortalaması 0,8; worker concurrency 2 |
| Disk | event başına ≈ 1,5 KB (event satırı ≈ 0,9 KB + dedup, ledger, job kayıtları) | 6.200 event'te veritabanı 10 MB → 19,6 MB |
| Bellek | Postgres ≈ 105 MB, server + worker ≈ 12 MB | 2 GB'lik makinede |
| SNK dev workers gerçek hacmi | 2,5 saatte 20 event (≈ 8/saat) | Breadcrumb tamponundan ÖNCEKİ SDK ile; hatasız süreçte artık daha da az |

Çıkarımlar:

* Bu makinede bağlayıcı sınır CPU değil **disk**: 25 GB boş alan ≈ 16 milyon event. 14 günlük saklamayla sürekli ≈ 1,1 milyon event/gün (≈ 13 event/sn) taşır.
* Varsayılan hız sınırı (200 event/sn/proje) bu diskin taşıyabileceğinden çok yüksek; kota ayarları (B2) proje bazında düşürülebilmeli.
* SNK'nin bugünkü hacmi bu sınırların çok altında. Web ve mobil bağlandığında ölçüm tekrarlanmalı; ilk büyütme adımı disk (gp3 genişletme), sonra `t4g.medium`.
* Ölçülmeyenler: hız sınırı kaldırılmış tavan verim, 14 günlük dolu tabloyla sorgu süreleri, source map / dSYM işleme yükü altında davranış.

## Ölçülmeyenler
Kapasite, bytes/event, WAL/index büyümesi, SDK startup/JS frame etkisi, aylık maliyet: **ölçülmedi.**
Docker image'ı ve Compose profili yazıldı ama bu makinede build edilip çalıştırılmadı (Docker daemon kapalıydı).
Lisans kaydı metadata düzeyinde; hukuki inceleme değil.
