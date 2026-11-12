# Agent-native hata ve oturum izleme ürünü — Mimari RFC v0.3

**Tarih:** 12 Kasım 2026  
**Durum:** Araştırma ve mimari öneri; uygulama ve benchmark yapılmadı.  
**İlk tasarım ortağı:** Saati Ne Kadar (SNK).  
**Ürün kapsamı:** Ayrı repository, bağımsız SDK ve backend; başka React Native, web ve backend uygulamalarına kurulabilen ürün.  
**Bu belgenin amacı:** Diğer agent’ların somut kararları inceleyip itiraz edebileceği, ardından kontrollü bir build döngüsüne çevrilebilecek teknik tasarım.

> **Önerilen başlangıç:** Rust backend + Postgres + özel artifact deposu; Kendi TypeScript collector’larımız; tek Expo native module içinde iOS KSCrash ve Android UncaughtExceptionHandler/ApplicationExitInfo. Tek sunucuda Docker Compose. ClickHouse, Rust mobil core ve web WASM ilk sürümün zorunlu bağımlılığı değil. Bunların hangi ölçüm ve testten sonra ekleneceği aşağıda tanımlı.

**v0.3 değişiklik kaydı:** P0, Rust workspace + minimal Postgres ingest + artifact upload + symbolication worker ile başlar; native kabul kapısı gerçek server üzerinde uçtan uca çalışır. R8 için sıfırdan decoder yerine server `proguard` crate’i kabul edildi; exact sürüm/lisans pin’i P0-A giriş kontrolüdür. Mobil TestFlight/internal → staged rollout kullanır; web/backend fixture sonrası doğrudan deploy ve gerekirse rollback yapar. Android C/C++ kapsamı yalnız Android 12+ (API 31+) mevcut OS tombstone’larıdır; v1’de kendi NDK handler’ı ve tam native coverage iddiası yoktur. P0 15–25, P1 10–17 işgünü planlama tahmini; kod/cihaz doğrulaması henüz yapılmadı.

## 1. Ürün neyi çözmeli?

Bir geliştirici veya agent şu soruyu tek sorgu akışıyla cevaplayabilmeli:

> “Kullanıcı teklif göndermeye çalışırken ne oldu, hangi sürümde hangi satır çalıştı, backend’de hangi işlem başarısız oldu, başka kimler etkilendi ve bunu düzeltmek için hangi kod değişmeli?”

Ürün, bu soruya **kanıt bağlantılarıyla** cevap üretmeli. Bir hata mesajından tahminde bulunan sohbet ekranı yeterli değil. Birincil ürün değeri:

1. Mobil/web domain olayını, kullanıcı oturumunu, network isteğini ve backend işlemini ilişkilendirmek.
2. Minify edilmiş veya native stack’i doğru build artifact’ıyla çözmek.
3. Aynı hatayı tutarlı issue altında toplamak, yeni sürüm regresyonunu ayırmak.
4. Agent’a küçük, sınırlandırılmış ve kaynak gösteren bir inceleme paketi vermek.
5. İstenirse izole ortamda test edilebilir düzeltme ve taslak PR hazırlamak.

İlk sürümün kapsamı tam session replay, video kaydı, bütün logların sınırsız arşivi, genel amaçlı APM veya ürün analitiği değildir. Domain timeline ile ekran videosu farklı ürünlerdir. PostHog/Mixpanel gibi araçların tüm özelliklerini yeniden yapmak başlangıç maliyetini artırır.

**Başlangıç varsayımları:** Küçük ekip; öncelik RN/Hermes, web ve Node backend; düşük ve orta event hacmi; tek bölge; çok kısa kurulum; başlangıçta tek işletmeci. Gerçek trafik, retention ihtiyacı ve operasyon bütçesi henüz ölçülmedi. Bu nedenle aşağıdaki kapasite ve süreler teklif veya SLA değil, test edilecek planlama varsayımlarıdır.

## 2. Karar özeti

| Konu | Karar | Gerekçe / yeniden değerlendirme koşulu |
|---|---|---|
| Repository | Bağımsız monorepo | SNK koduna, DB’sine ve iş enum’larına bağımlılık yok |
| Backend | Rust, axum, Tokio, serde, SQLx, tracing | Ingest, işleme ve MCP için ortak tipler; sınırlı kaynakla çalışan dağıtım |
| Başlangıç DB | Postgres | Transaction, auth, issue, job, event ve retention tek sistemde |
| Yüksek hacim | Postgres kontrol verisi + ClickHouse event verisi | Aynı workload benchmark’ı faydayı gösterirse eklenir |
| Artifact | Özel S3 uyumlu depo; prod için R2 seçeneği | Map, dSYM, ELF ve manifest DB’ye büyük blob olarak konmaz |
| Queue | Postgres lease tabanlı işler | İlk sürümde Redis, Kafka ve ayrı broker yok |
| RN SDK | Kendi TS collector + tek Expo native module | iOS KSCrash; Android kendi UncaughtExceptionHandler + ApplicationExitInfo |
| Rust mobil core | PoC sonrası opsiyonel | Backend’deki değer açık; mobilde build ve bakım maliyeti ayrıca ölçülmeli |
| Web ve backend SDK | Kendi browser collector + sdk-node/Next entegrasyonu | P1: browser, Next server, Node process, tRPC, BullMQ ve TS maps |
| Wire format | Sürümlü kendi JSON batch protokolümüz; backend için OTel köprüsü | Domain timeline ve artifact kimliği korunur; standart trace context kullanılır |
| Symbolication | Rust kütüphaneleri + kendi kontrollü pipeline | Hazır servis lisansı ve format desteği ayrı değerlendirilir |
| Gruplama | Deterministik fingerprint, sürümlü kurallar | Embedding yardımcı sinyal; issue kimliğinin temeli değil |
| MCP | Rust `rmcp`, önce salt okunur araçlar | Mevcut kod agent’ları ürünün verisini hemen kullanabilir |
| Dahili triage | İsteğe bağlı, bütçeli, issue başına | Her event için model çağrısı yapılmaz |
| Dashboard | React/Vite statik uygulama, Rust üzerinden sunum | Ayrı SSR/Node servisi gerektirmez |
| Deployment | Tek sunucu, Compose, TLS reverse proxy | Başlangıçta Kubernetes ve mikroservis ağı yok |
| İlk müşteri modeli | Önce SNK ve gerekirse müşteri başına kurulum | Multi-tenant veri modeli hazır; hosted SaaS güvenliği ayrı kabul kapısı |

Bu tercihler “Rust her yerde daha hızlıdır” veya “Postgres her yükü kaldırır” varsayımına dayanmıyor. Dil ve veri tabanı seçimlerinin amacı toplam geliştirme ve işletim maliyetini azaltmak.

## 3. SNK reposundan doğrulanan ihtiyaçlar

İncelenen yerel checkout: `Desktop/Projeler/Web ve Uygulamalar/SaatineKadar/saatinekadar`; inceleme anındaki HEAD `784ad52a`. Bu, kaynak kod incelemesidir; canlı sistem, cihaz testi veya başarılı artifact upload doğrulaması değildir. Secret dosyaları okunmadı, repo değiştirilmedi.

| Kaynak bulgusu | Yeni ürüne etkisi |
|---|---|
| Mobil manifest: Expo `~57.0.32`, RN `0.86.3`, Sentry RN `~7.11.0`, MMKV `^4.3.2` | Bunlar manifest beyanları; PoC gerçek lockfile ve release build ile çalışmalı |
| Web: Next `^15.0.3`, Sentry Next `^10.68.0` | Next sunucu, tarayıcı ve tRPC hata yolları ayrı doğrulanmalı |
| Mobilde erken Sentry init, navigation, PII scrubber ve release/OTA tag’leri var | Geçişte bu davranışlar korunmalı; sıfırdan ikinci global hata hook’u kurulmaz |
| Mobil tRPC breadcrumbs modülünde enjekte edilebilir sink var | İlk domain/network adaptörü için uygun entegrasyon noktası |
| Mobil authenticated tRPC istemcisi HTTP batching kullanıyor | Bir HTTP isteği birden çok procedure taşıyabilir; request span ile procedure span ayrılmalı |
| Mobil release/dist ve embedded/OTA ayrımı mevcut | Yeni artifact manifest’i bu kimlikleri kaybetmemeli |
| Web sourcemap upload, build anındaki token varlığına bağlı | Build’in başarılı olması map’in yüklendiğini kanıtlamaz; artifact readiness kapısı gerekli |
| Web ve worker tarafında request ID var | Request ID ile W3C trace ID aynı şey değil; biri diğerine ad değiştirerek dönüştürülemez |
| Business outbox ve idempotent worker altyapısı var | Domain sonuçlarını commit sonrasında üretmek kolay; ürün SNK outbox şemasına bağlanmamalı |
| Mevcut log redaction var; derin/nested ve URL içindeki değerler ayrıca düşünülmeli | Yeni SDK için recursive allowlist ve kaçak veri fixture’ları gerekli |
| Kaynakta geniş operasyon stack’i tanımlı | Yeni ürün SNK’nin bütün Redis/Meili/Grafana vb. servislerini miras almamalı |

İncelenen ana yollar: `apps/mobile/src/core/observability/`, `apps/mobile/src/core/api/`, `apps/mobile/app/_layout.tsx`, `apps/mobile/metro.config.js`, `apps/mobile/eas.json`, `apps/web/src/instrumentation*`, `apps/web/next.config.ts`, `apps/web/src/app/api/trpc/[trpc]/route.ts`, `apps/workers/src/instrument.ts`, `apps/workers/src/lib/job-logger.ts`, `packages/db/src/schema/outbox_events.ts`, `packages/shared/src/logger-redact.ts`.

Hedefli aramada uygulamanın kendi uçtan uca `traceparent` / OTel provider kurulumu doğrulanamadı. Bu, mevcut Sentry’nin hiçbir tracing yapmadığı anlamına gelmez. Aynı şekilde incelenen CI yollarında OTA artifact upload başarısı doğrulanmadı; kesin olarak “yok” denmiyor.

**Bağımsızlık testi:** SNK adaptörü yanında küçük bir ikinci örnek uygulama bulunmalı. Bu örnek, hiçbir `@saatinekadar/*` paketi, SNK kullanıcı modeli veya ödeme servisi olmadan kurulabilmeli.

## 4. Sistem sınırları ve dağıtım

```mermaid
flowchart TD
  SDK["RN ve web SDK"] --> ING["Rust ingest"]
  BE["Backend OTel ve domain adaptörü"] --> ING
  ING --> PG["Postgres: inbox, event, kontrol verisi"]
  PG --> WORK["Rust worker"]
  WORK --> ART["Özel artifact deposu"]
  WORK --> PG
  WORK -. "Scale profili" .-> CH["ClickHouse: event verisi"]
  UI["Minimal dashboard"] --> QUERY["Rust sorgu API ve MCP"]
  AG["Kod agent'ı"] --> QUERY
  QUERY --> PG
  QUERY -. "Scale profili" .-> CH
```

**Lite prod kurulumu:** TLS reverse proxy, `server`, `worker`, Postgres; artifact için dış S3 uyumlu depo. `server` ve `worker` aynı Rust image’ının farklı komutlarıdır. Bu iki process’in ayrılması, ağır map/native işleme sırasında ingest’in durmasını önler. Local geliştirmede artifact adapter dosya sistemi kullanabilir; dış servis olmadan örnek akış çalışır.

**Scale profili:** Bunlara ClickHouse eklenir. Postgres auth, proje, issue, job, artifact metadata, kısa süreli ingest inbox ve işlem ledger’larını tutar. Uzun süreli ham event’in tamamı iki DB’de sürekli saklanmaz.

**Sınır:** Tek sunucu kurulumu yüksek erişilebilirlik sunmaz. VM veya disk kaybında servis kesilir. Yedek ve restore planı vardır; otomatik failover vaadi yoktur. HA ihtiyacı oluşursa ikinci sunucu, replikasyon ve operasyon bütçesi ayrı ADR ile açılır.

Mikroservislere bölmek için başlangıç gerekçesi yok. Symbolication subprocess’i, ağır parser’lar ve ileride fix runner güvenlik/izolasyon nedeniyle ayrı çalışabilir; her domain modülü için servis açılmaz.

## 5. Rust nerede gerçekten işe yarıyor?

| İş | İlk tercih | Açıklama |
|---|---|---|
| HTTP ingest, boyut kontrolü, doğrulama | Rust | Allocation ve concurrency bütçeleri kontrol edilebilir |
| Batch normalize, fingerprint, artifact çözümleme | Rust | Backend kütüphaneleri ve tek deployment ile uyumlu |
| Postgres/ClickHouse writer ve worker | Rust | Ortak model, retry ve hata sınıfları |
| MCP ve yönetim CLI | Rust | Aynı yetkilendirme ve sorgu katmanını paylaşır |
| Browser/RN hook’ları | TypeScript | React, fetch, navigation ve JS error ortamına yakın olmalı |
| iOS/Android crash yakalama | Tek Expo module: KSCrash + kendi Android collector | Erken native init, önceden persist edilmiş context ve restart recovery |
| Mobil disk queue | Kendi SQLite spool + ayrı native crash report store | Crash handler normal SQLite queue’suna girmez |
| Ortak mobil queue/redaction core | Sonraki Rust PoC | Ölçülen fayda ve bakım kazancı varsa |
| Web WASM | Ertele | İlk sürümde TS ile çözülemeyen ölçülmüş sorun yok |

Rust memory-safe olmasıyla avantaj sağlar; parser hataları, mantık hataları, aşırı allocation ve sınırsız concurrency yine mümkündür. Ingest body, açılmış sıkıştırılmış boyut, JSON derinliği, stack frame sayısı ve artifact işleme süresi limitli olmalı.

### Rust core’u RN’e bağlamak

`uniffi-bindgen-react-native`, Rust API’lerini RN/JSI tarafına taşıyan gerçek bir seçenek. Alternatif, TurboModule/native kurulumla özel JSI bağlayıcısı yazmak. UniFFI ile başlamak daha az özel glue code gerektirebilir; fakat sürüm, Expo config plugin, New Architecture, iOS simulator/device ve Android ABI matrisi PoC’de doğrulanmalı. [S01]

Önerilen FFI yüzeyi küçük: `enqueue_batch`, `flush_hint`, `set_context`, `get_health`, `close`. Her breadcrumb için pahalı senkron serialize/FFI çağrısı yapılmaz. Callback, cancellation, Rust object lifetime ve JS runtime kapanışı test edilir. `async` veya `forceAsync` imzası tek başına CPU işini JS thread’inden başka threade taşıdığı garantisini vermez.

Rust core eklenirse queue scheduling, batch encoding, compression, retry policy ve deterministik redaction paylaşılabilir. `ErrorUtils`, Promise rejection, React navigation, DOM, fetch/XHR hook’ları yine TS/platform adaptörlerinde kalır. Native fatal crash sırasında bu core’un normal queue API’si çağrılmaz.

**Kabul kapısı:** Aynı fixture’da TS/native çözümle kıyaslanan startup, JS frame time, batch enqueue latency, RAM, binary boyutu, CI süresi ve cihaz crash davranışı. Sadece mikrobenchmark kazancı yeterli değil. Core bu ölçümlerde anlamlı kazanım sağlamazsa eklenmez.

Web WASM yolu ayrı tasarım ister: tarayıcı persistence API’leri host üzerinden çalışır; native dosya/SQLite varsayımları taşınamaz. Hermes içinde standart browser WASM runtime varmış gibi tasarım yapılmaz. [S01]

## 6. Kendi SDK’mız ve native crash stratejisi

### Kesin kapsam

Ürün kendi TS collector’ını RN ve web için yazar. RN tarafında **tek dağıtılabilir Expo native module** (`packages/expo-observability`) Swift/Kotlin ve gerektiğinde C entegrasyonunu sarar: iOS’ta KSCrash; Android’de kendi `Thread.UncaughtExceptionHandler` ve `ApplicationExitInfo` toplayıcımız. `sdk-react-native` bu modülü kullanır. Expo Go yerine native module içeren development/release build gerekir. Bağımsız npm paketi, config plugin ve generic example app ile SNK’den bağımsız dağıtılır. [S02]

Sentry SDK, adapter, transport, envelope endpoint/parser, CLI veya build plugin ürün bağımlılığı değildir. Başka ticari collector’a otomatik fallback de yoktur. SNK’de eski entegrasyon mobil kontrol sürümünde, web/backend için ise geçiş öncesi veya rollback deploy’unda bulunur. Yeni SDK’yla aynı runtime’da başlatılmaz. Server’da `sourcemap`, `symbolic` ve `proguard` kütüphanelerine izin verilir; sürüm/lisans durumu Bölüm 10’dadır.

Kendi API’miz: `init`, `identify`, `reset`, `track`, `captureException`, `startOperation`, `flush`. Native yüzey: `install`, `persistContext`, `drainReports`, `ackReports`, `getCaptureHealth`. Önceki crash’leri ingest ACK’inden önce silmez. Native init, yalnız JS modülünün import edilmesine bırakılmaz: iOS application lifecycle ve Android process startup entegrasyonu config plugin ile kurulur; JS öncesi crash fixture’ı P0 kapısıdır. Modülün adı tek olması bütün işin JS bridge thread’inde yapılması anlamına gelmez.

### JS hata yolları ve tek sahiplik

| Ortam / olay | Kendi collector’ımız | Kabul koşulu |
|---|---|---|
| RN uncaught JS | `ErrorUtils` ve kullanılan RN sürümünün gerçek exception yoluna uyum | Fatal/nonfatal release fixture’ı; framework davranışı korunur |
| Hermes Promise rejection | Capability kontrolü yapılan rejection tracker | Runtime başına tek telemetry sahibi, late-handled kaydı, non-Error normalizasyonu |
| React render | Kendi Error Boundary wrapper’ımız | Component stack scrub edilir; global capture ile duplicate olmaz |
| Browser uncaught | Erken `error` listener | Script exception ile resource error ayrılır |
| Browser Promise | `unhandledrejection` + `rejectionhandled` | Varsayılan tarayıcı davranışı gereksiz yere iptal edilmez |
| Explicit/domain | `captureException` veya typed `track` | Aynı hata explicit/global/network yolundan iki occurrence üretmez |

Hermes’in tracker API’si runtime içindeki tracking hook’unu kullanır; sürümler arası internal yüzey değişebilir. RN/Hermes exact sürüm matrisi ve init sırası P0’de test edilir. `ErrorUtils` adının bulunması her New Architecture hata yolunun oraya uğradığını kanıtlamaz. Kapsanmayan yol varsa eksik diye raporlanır; bütün JS hataları yakalanıyor denmez. Framework’ün normal fatal davranışı korunur; eski telemetry SDK’sına zincirleme veya mirror yapılmaz. [S05]

### Crash öncesi kalıcı context — P0

Crash anında JS’ye soru sorulmaz. Native `process_run_id`, `session_id`, `operation_id`, `artifact_set_id`, identity epoch, context revision ve güncelleme zamanı **normal çalışırken** bounded bir snapshot’a yazılır. JS başlamadan native run kimliği vardır; session/operation bilinmiyorsa boş kalır. JS runtime kimliği native run kimliğinden ayrıdır.

Snapshot için uygulama-private dizinde sürümlü, checksum’lı, küçük kayıt; atomic replace veya çift-slot yaklaşımı seçilir. P0’de process kill/torn-write testi son geçerli snapshot’ı geri getirmeli. Disk persistence ile dosyanın gerçek power-loss durability ayarı ayrı ölçülür. Route/operation değişiklikleri bounded debounce ile birleştirilebilir; critical operation için `persistContext` completion diske yazma sözleşmesini açıkça verir. Her breadcrumb’da senkron fsync yaparak UI bloke edilmez.

Snapshot değişimi ile crash arasında yarış olabilir. Raporda `context_revision`, son persist zamanı ve mümkünse belirsizlik/age gösterilir. Geçmişteki birden fazla operation’dan hangisinin crash anında aktif olduğu kanıtlanamıyorsa kesin ilişki kurulmaz. Logout önce identity epoch’u ilerletir ve native scope’u temizler; eski run raporuna yeni açılışın kullanıcısı yazılmaz. Crash’in kendi minimal ID/revision bilgisi ile **o run’a ait** sidecar normal açılışta birleştirilir; tek global “son context” dosyası farklı run’ları karıştırmamalı.

### iOS: KSCrash raporundan dSYM’ye — P0

1. Native başlangıçta KSCrash kurulumu ve run context’i hazırlanır; JS hazır olmadan yakalama başlar.
2. Crash’te KSCrash kendi crash-safe kayıt yolunu kullanır. Bizim callback’imiz JS, Swift/ObjC allocation, SQLite, mutex veya network çağırmaz; yalnız seçilen KSCrash sürümünün açıkça güvenli kıldığı veri aktarımı kullanılır.
3. Sonraki normal launch’ta önceki rapor ve run sidecar’ı okunur. Collector report kimliği + installation/run kimliği canonical `event_id` üretir; tekrar drain aynı ID’yi verir.
4. Kendi KSCrash JSON parser’ımız crashed thread, frames, instruction addresses, image UUID/load address/architecture, exception/signal ve güvenli metadata’yı canonical şemaya çevirir. Bilinmeyen schema sürümü açıkça reddedilir/karantinaya alınır. `recrash`, bozuk/truncated rapor ve eksik image fixture’ları vardır.
5. Server exact image UUID/architecture ile dSYM bulur; address normalization ve symbol/source line çözümünü `symbolic` ile yapar. ASLR/load address ve arm64/arm64e adres davranışı fixture ile sınanır. KSCrash JSON’ı dSYM değildir; `symbolic` KSCrash parser’ının yerine geçmez.
6. Ingest ACK sonrası yerel rapor temizlenir; missing dSYM server’da yeniden işlenebilir. Golden crash, ilgili build’in bilinen fonksiyonuna ve debug bilgisi varsa satırına çözülmelidir.

KSCrash rapor örnekleri parser fixture’ı için başlangıçtır; gerçek release build raporları da gerekir. KSCrash sürümü ve user-info API’si P0’de lock edilir; master dokümanındaki API eski release’de var sayılmaz. Raporlarda memory introspection, bellek/string dump ve gereksiz hang/profiling özellikleri kapalı tutulur. Bu, raw crash spool’a PII yazılmasını azaltır; server scrub tek başına yerel raporu korumaz. [S08]

### Android: uncaught exception + exit history — P0

`Thread.setDefaultUncaughtExceptionHandler` ile kendi handler’ımız kurulur. Java/Kotlin `Throwable` chain, bounded stack, thread ve önceden hazırlanmış run context’i için minimal crash kaydı tutulur. Reentrancy guard bulunur; handler hata verse de platformun önceki termination handler’ına devretme yolu korunur. Önceki handler kontrol kohortuna ait bir telemetry handler’ı olamaz. Thread-specific handler’ların default handler’ı bypass edebilmesi ayrıca test edilir. Fatal path uygulamayı çalışmaya devam ettirmez; OOM altında kaydın başarısı garanti değildir. [S03]

Bu Java exception yolu POSIX signal handler değildir; aynı async-signal-safe kuralları mekanik olarak uygulanmaz. Yine de disk/serialization işi çok küçük ve bounded tutulur; coroutine, JS bridge, network veya ağır kilit yoktur. Context crash’ten önce hazırlanır.

Sonraki launch’ta API 30+ `ApplicationExitInfo` okunur; API 31+ uygun native tombstone trace’i mevcutsa ayrı parser ile alınır. Exit reason, timestamp, process adı/PID ve run yaşam aralığı ilişkilendirilir. PID tek başına yeterli değildir. Önceden kendi handler’ımızın yakaladığı crash ile aynı exit kaydı iki occurrence üretmez; ilişki belirsizse iki kesin crash saymak yerine observation olarak saklanır. [S06]

**Kapsam sınırı:** `UncaughtExceptionHandler` C/C++ SIGSEGV yakalamaz. Android native signal görünürlüğü OS exit-info/tombstone erişimine bağlıdır; API 30 altı exit history yok, API 31 altı native tombstone yolu yok, uygun sürümde de kayıt eksik olabilir. İlk sürüm kendi NDK signal handler’ını yazmaz; bu açık coverage limitation’dır. ANR exit sinyali ile canlı ANR detector ayrı şeylerdir.

R8-enabled release build’in **exact** `mapping.txt` dosyası P0 artifact’ıdır. Server’da `proguard` crate’i etrafında ince bir adapter kullanılır; R8 decoder veya inline expansion algoritması sıfırdan yazılmaz. Crate’in class/method/line, cause chain, inline ve mapping format davranışı fixture’larla doğrulanır. Referans çıktı, aynı build toolchain’in Google R8 Retrace sonucudur. Native ELF/dSYM ve Java R8 mapping birbirine karıştırılmaz. Desteklenmeyen mapping extension’ı sessiz yanlış satır üretmez; `unsupported_mapping` olur ve hedef build’de varsa P0 kapanmaz. [S04]

### Tamamlayıcı sinyaller ve sınırlar

MetricKit daha sonraki opsiyonel iOS diagnostic desteğidir; ana KSCrash yolunun yerine geçmez. Force-stop, OS kill, OOM, ANR ve crash ayrıdır; son session temiz kapanmadı diye kesin crash üretilmez. Rust `catch_unwind` abort/native signal kurtarma mekanizması değildir. [S07, S09]

Android 16 KB page-size uyumu, iOS device/simulator build farkları, app startup ve native modülün kaldırılması/upgrade’i matrise dahildir. P0’de native context persist, iOS KSCrash parse+dSYM, Android handler/exit-info dedup ve R8 çözümleme birlikte geçmeden native destek hazır sayılmaz. [S10]

### v1 destek ve satış beyanı

| Platform / hata | v1 kapsamı | Beyan edilecek sınır |
|---|---|---|
| RN JavaScript / Hermes | Kendi TS collector; test edilen runtime matrisi | Desteklenen RN/Hermes sürümleri listelenir |
| iOS native | KSCrash + exact dSYM; test edilen crash türleri | OS kill/OOM için eksiksiz stack garantisi yok |
| Android Java/Kotlin | Kendi UncaughtExceptionHandler + R8 çözümleme | Handler kapsamı, startup ve OOM sınırları belgelenir |
| Android C/C++ | **Yalnız Android 12+ / API 31+ üzerinde OS’nin sağladığı tombstone** | Kendi NDK signal handler’ı yok; tombstone bulunabilirliği ve sonraki açılışa bağlı |
| Android 11 / API 30 | ApplicationExitInfo’dan çıkış nedeni gibi ek bilgi | C/C++ native stack coverage olarak sayılmaz |
| Daha eski Android | Java/Kotlin ve JS capture’ın test edilen kısmı | OS exit-history/native tombstone desteği varmış gibi sunulmaz |

Ürün sayfası, onboarding, destek matrisi ve demo aynı sınırı kullanmalı: **“Android native C/C++ crash raporları Android 12+ cihazlarda, OS tombstone’u mevcut olduğunda sonraki açılışta işlenir.”** “Tam native coverage”, bütün Android sürümlerinde NDK crash yakalama veya her native crash için rapor garantisi verilmez. Bu v1 için bilinçli kabul edilen kapsamdır; eksik sinyal metriğiyle izlenir. [S06]

## 7. Otomatik toplama, domain olayları ve kimlik

SDK yalnız hata olduğunda değil, hataya giden sınırlı bağlamı da toplar:

- Navigation: route adı, önceki route, süre; route parametreleri varsayılan kapalı.
- Lifecycle: foreground/background, cold start, session start/end belirsizliği.
- Network: method, allowlist host, normalize route, status, duration, request/trace ID; body ve auth header yok.
- Domain: uygulama ekibinin tanımladığı tipli operasyon başlangıcı/sonucu.
- Hata: exception chain, stack, handled/fatal işareti, mekanizma ve artifact kimliği.
- SDK sağlık: queue doluluğu, drop nedeni, son başarılı gönderim, schema/collector sürümü.

`fetch` ve XHR ikisini patch ederken RN’de fetch’in altta XHR kullanma ihtimali çift kayıt yaratabilir. Tek instrumentation sahibi, wrapper işareti ve testli correlation kuralı gerekir. SDK’nın kendi ingest isteği, artifact upload’ı ve health ping’i izlenmez; recursion döngüsü engellenir. Native networking kütüphaneleri ve WebSocket otomatik olarak bu kapsamda sayılmaz; açık adapter gerekir.

SNK’ye özgü örnekler: `offer.submit.started`, `offer.submit.failed`, `listing.publish.completed`. Ürün bunların adını bilmez. Şema müşteri uygulamasına aittir; ürün `operation_id`, `outcome`, `error_code`, `duration_ms` gibi genel alanları bilir. Ücret tahsilatı gibi işin gerçek sonucu server commit sonrasında üretilmelidir; client telemetry finansal kayıt sistemi değildir.

Kimlikler:

| Alan | Anlam |
|---|---|
| `tenant_id` | Server’ın credential’dan çözdüğü müşteri sınırı |
| `project_id` | Uygulama/proje; credential ile yetkisi kontrol edilir |
| `event_id` | SDK’da bir kez üretilir; retry boyunca değişmez |
| `session_id` | Ürüne ait oturum; bir session çok trace içerir |
| `runtime_id` + `sequence` | Tek JS/native runtime içindeki deterministik sıra |
| `subject_id` | Opaque kullanıcı kimliği; doğrulanmamış client beyanı olarak işaretli |
| `operation_id` | Bir iş operasyonunu client/server arasında ilişkilendirme |
| `trace_id` / `span_id` | W3C/OTel trace ilişkisi; formatı doğrulanır |
| `request_id` | Mevcut uygulama/debug correlation değeri; trace ID yerine geçirilmez |

Logout ve kullanıcı değişiminde user scope temizlenir; önceki kullanıcı context’i yeni event’e sızmaz. Session timeout başlangıç önerisi 30 dakika hareketsizliktir; Native process run kimliği bundan farklıdır; bir process birden fazla ürün session’ı içerebilir. İkisini ayrı alanlarda koruyun. Cross-device “aynı kullanıcı” görünümü yalnız yetkili ve açık identity mapping ile oluşur.

Wall-clock zaman tek başına güvenilir sıra değildir. `occurred_at`, server `received_at`, runtime monotonic süre ve `sequence` saklanır. Farklı cihaz/server saatleri arasında nedensellik trace/operation ilişkisiyle kurulur; UI kesin olmayan sıralamayı gizlemez.

## 8. Offline queue ve teslim sözleşmesi

**Hedef:** En az bir kez teslim denemesi, server dedup ve sınırlandırılmış kayıp. “Telefon kapansa bile hiçbir event kaybolmaz” garantisi verilmez.

Önerilen başlangıç varsayılanları — ölçümle ayarlanacak:

| Ayar | Öneri |
|---|---|
| RN domain/network spool | SQLite; MMKV yalnız küçük config/cursor için |
| Web spool | IndexedDB; storage eviction ve private mode hataları tolere edilir |
| RN disk üst sınırı | 10 MiB, configurable |
| Normal event TTL | 72 saat |
| Critical error TTL | 7 gün |
| Normal flush | 5 saniye veya 50 event; 256 KiB batch hedefi |
| Event üst sınırı | 32 KiB; stack/breadcrumb sınırları ayrıca |
| Ingest request üst sınırı | 1 MiB compressed, 5 MiB decompressed başlangıç limiti |
| Retry | Exponential backoff + full jitter; `Retry-After` desteği |
| Drop önceliği | Önce düşük değerli debug/network, sonra normal domain; crash için ayrılmış pay |

KSCrash report store, Android crash kayıtları/context sidecar’ları ve kendi SQLite spool’umuz ayrı kotalarla toplam disk bütçesine dahil edilir; Expo modülü efektif toplamı raporlar. Native crash binary payload’ları normal event limiti yerine ayrı, sıkı limit ve upload yolu kullanır.

SQLite queue kayıtları transaction ile yazılır; WAL ve `synchronous` ayarının durability/latency etkisi cihazda ölçülür. `enqueue` API’si RAM’e kabul ile diske commit arasındaki farkı belgeler. JS thread’i ölmeden önce diske ulaşmamış event kaybolabilir. Background flush yalnız best effort; OS zaman vermeyebilir. Kullanıcı uygulamayı tekrar açmazsa crash raporu gelmeyebilir. [S11]

SDK yalnız server ACK’inden sonra kayıt siler. Batch ACK event başına `accepted`, `duplicate`, `rejected`, `retryable` sonuçlarını ayırır. Bozuk bir event bütün batch’i sonsuz retry’a sokmaz. 429/503 retry; 413 batch küçültme veya terminal boyut reddi; credential hatası kontrollü circuit breaker. Belirsiz timeout aynı event ID ile tekrar denenir.

Web `sendBeacon` dönüşünün başarılı olması server’dan kabul ACK’i alındığı anlamına gelmez. Beacon ile gönderilen kayıt, sonraki açılışta tekrar gönderilebilir; idempotency gerekir. Sayfa kapatılırken guaranteed flush veya service worker’ın sürekli yaşaması varsayılmaz. [S11]

Queue kayıtları diske yazılmadan scrub edilir. Encryption gerekiyorsa keychain/keystore ve seçilen SQLite dağıtımının gerçek encryption desteği doğrulanır; “SQLite kullanıyoruz, şifreli” denmez. SDK queue/capture hatası uygulama akışını bozmaz, fakat kendi sağlık metriğinde görünür.

## 9. Wire format ve dağıtık iz

Mobil/web için sürümlü kendi JSON batch protokolümüz, backend için standart OTel entegrasyonu öneriliyor. OTLP yalnız bir wire format değildir; domain session modeli, release manifest’i, native artifact yönetimi ve issue lifecycle’ını tek başına çözmez. Browser OTel instrumentation’ın resmi dokümanlarda deneysel olarak işaretlenmesi de bütün client SDK’yı buna bağlamamayı destekliyor. [S13]

İlk wire encoding UTF-8 JSON; istemci destekliyorsa gzip. Küçük batch’te sıkıştırmanın CPU/boyut kazancı ölçülür. MessagePack/Protobuf veya client tarafında özel zstd başlangıç şartı değil; schema ve sürüm uyumluluğu wire optimization’dan önce gelir. Server yalnız ilan ettiği content encoding’leri kabul eder. OTLP receiver ilk aşamada gerekiyorsa yalnız belgelenmiş traces kapsamıyla açılır; full OTLP logs/metrics desteği varmış gibi duyurulmaz.

Örnek, üretim şemasının taslağıdır:

```json
{
  "schema_version": 1,
  "batch_id": "019...",
  "sdk": { "name": "product-rn", "version": "0.1.0" },
  "events": [{
    "event_id": "019...",
    "kind": "domain",
    "name": "offer.submit.failed",
    "occurred_at": "2026-11-12T10:00:00.000Z",
    "session_id": "019...",
    "runtime_id": "019...",
    "sequence": 42,
    "operation_id": "019...",
    "subject_id": "opaque-subject",
    "trace_id": "4bf92f3577b34da6a3ce929d0e0e4736",
    "span_id": "00f067aa0ba902b7",
    "release": "app@1.2.0+34",
    "artifact_set_id": "build-or-ota-manifest-id",
    "attributes": { "error_code": "OFFER_LIMIT", "duration_ms": 420 }
  }]
}
```

`tenant_id` bu örneğe özellikle konmadı: yetkiyi client’ın gönderdiği tenant alanı belirlemez. Server received time, ingest region, verified identity ve normalized fields ayrı eklenir. Optional alanların yokluğu geçerli; schema versiyonları için upcaster ve unknown-field politikasına ihtiyaç var.

**Trace propagation:** W3C `traceparent` ve gerektiğinde sınırlı `tracestate`. Yalnız allowlist first-party API origin’lerine inject edilir. Browser CORS izinleri test edilir. Auth token, e-posta veya user ID `baggage` içine konmaz. Dışarıdan gelen sampling flag güvenlik veya harcama kararı olarak körlemesine kabul edilmez. [S14]

SNK’de HTTP tRPC batch bir request span taşır; her procedure ayrı child span olur. İki bağımsız kullanıcı operasyonu aynı batch’e girmişse bir isteğe birden çok `traceparent` yazılmaz: request trace ile procedure/operation ilişkisinde span link veya açık operation ID kullanılır. Backend ve BullMQ worker arasında context, job metadata’sına taşınır; job attempt yeni span olur. Telemetry düşmesi business job’u başarısız yapmamalı.

Backend’de yalnız `@opentelemetry/api` paketinin bulunması exporter/provider kurulu olduğunu göstermez. Instrumentation import sırası ve Next/Node runtime farkı test edilir. İlk backend adapter kapsamı HTTP, tRPC procedure ve job span’leri olabilir; bütün SQL/Redis çağrılarını toplamak zorunlu değil. [S13]

### P1: sdk-node, browser ve Next capture kapsamı

OTel span instrumentation, exception collector’ının yerine geçmez. `packages/sdk-node` P1’de gerçek hata toplar; `sdk-browser` tarayıcı olaylarını toplar. Next entegrasyonu bu iki paketi bağlayan ince, kendi yazdığımız entrypoint/config katmanıdır. Ürün paketlerinde `@sentry/nextjs`, Sentry Node SDK veya Sentry build wrapper bulunmaz.

| Hata yolu | Entegrasyon | Kaydedilen veri / davranış |
|---|---|---|
| Browser JS ve Promise | React başlamadan error/rejection hook’ları | Raw JS stack, release/chunk kimliği; IndexedDB retry |
| React/Next client render | Kendi boundary, `error.tsx` ve `global-error.tsx` | Digest/component stack; server hatasının client yansımasıyla çift occurrence olmaz |
| Next server request/render/action | `instrumentation.ts` register + `onRequestError` | Route template, runtime, digest ve request/trace bağlamı; body/header allowlist |
| Node uncaught exception | `uncaughtExceptionMonitor` | Fatal snapshot, küçük synchronous local record; varsayılan exit korunur |
| Node unhandled rejection | Varsayılan fatal policy altında monitor origin; opsiyonel explicit rejection adapter | Throw/strict ve late-handled semantiği test edilir; fatal davranış sessizce yumuşatılmaz |
| tRPC procedure error | Server adapter `onError` ve gerekiyorsa procedure boundary | Procedure path/type, güvenli code/cause ve request/operation ID; input payload yok |
| BullMQ job failure | Processor boundary + worker failed/error/stalled entegrasyonu | Queue/job/attempt/run kimliği, cause, retry/final state; job data yok |
| Backend TS stack | Build manifest + private `.js`/`.map` artifact’ları | Next server/worker exact bundle hash’ine bağlı TS dosya/satırı |

**Next ayrıntısı:** `onRequestError` Next 15.0’da, `instrumentation-client` 15.3’te geliyor. SNK manifest aralığının alt sınırı 15.0.3; lockfile’ın gerçekten hangi sürümü resolve ettiği implementation’da doğrulanmalı. 15.3+ ise erken client init için resmi hook; daha eski desteklenen sürümde sürüme uygun erken client bootstrap entrypoint’i ve hydration öncesi fixture gerekir. Bu karar için gereksiz framework upgrade zorunlu tutulmaz. Server Components’tan tarayıcıya geçen digest, original server stack’in yerine konmaz. Node ve Edge runtime ayrı entrypoint ister; P1’in process capture garantisi Node içindir, Edge’de process/FS var sayılmaz. [S35]

**Node fatal policy:** Global `uncaughtException` listener’ı ekleyip uygulamayı hayatta tutmayın. Monitor exit davranışını değiştirmeden kayıt içindir; fatal path’te async flush beklenmez. Varsayılan `--unhandled-rejections=throw` davranışında sırf telemetry için `unhandledRejection` listener’ı eklemek termination semantiğini değiştirebilir. Default profil monitor üzerinden fatal rejection yakalar; standalone nonfatal rejection izleme isteyen uygulama explicit policy seçer. `strict/throw/warn`, mevcut listener’lar ve `rejectionHandled` fixture’ları pinlenmiş Node sürümlerinde test edilir. Supervisor restart ayrı sorumluluktur. Mevcut uygulama listener’ları nedeniyle nonfatal kalan rejection’lar için explicit capture adapter kurulmamışsa capability health bunu eksik gösterir; tüm rejection’ların yakalandığı iddia edilmez. [S36]

Büyük hata payload’ı fatal path’te serialize edilmez. Normal çalışırken hazır edilen request/job context ile bounded emergency record yazılır; disk yazılamazsa scrub edilmiş stderr fallback olur. Bu, process exit’inden önce kesin upload garantisi değildir. Next/serverless ephemeral disk kalıcı queue sayılmaz; bu dağıtımlarda request-error hook’unda bounded awaited transport ve platform desteği kullanılır, fatal delivery best effort olarak etiketlenir. Self-hosted Node worker’da persistent spool mount’u seçilebilir.

**tRPC:** Handler hatayı HTTP yanıtına dönüştürdüğü için process veya Next hook’una ulaşmayabilir; `onError` P1’de zorunlu capture noktasıdır. Beklenen 4xx/domain hataları severity/policy ile ayrılır. HTTP batch içinde her procedure’ın context’i ayrı; adapter, middleware ve Next hook aynı Error instance’ını görürse bir canonical capture ID paylaşır. Client network error aynı server occurrence’a bağlanır; ayrı etkilenen client gözlemi olarak gösterilebilir. [S37]

**BullMQ:** Attempt failure ile retries exhausted ayrıdır. Processor boundary, throw davranışını koruyarak asıl stack’i alır; worker `failed` aynı attempt’i ikinci kez saymaz. Kimlik `(queue_namespace, job_id, execution_id, attempt)` üzerinden tutulur; manuel yeniden çalıştırılan/reused job ID yeni execution’dır. Worker `error` event’i job failure değildir; stalled sinyali de stack’li exception olarak uydurulmaz. Terminal failure state’i gerekiyorsa queue state ile reconcile edilir; `attemptsMade` tek başına bütün retry politikalarını açıklamaz. [S38]

Request/job correlation için `AsyncLocalStorage` veya mevcut OTel context’i kullanılır; global mutable user/session değişkeni yok. Request A’nın context’i parallel request B’ye sızmamalı. Bu SDK, müşteri uygulamasındaki BullMQ’yu izler; ürünün kendi ingest queue’suna Redis/BullMQ eklemez.

P1 bitiş koşulu: browser, Next server render/route/action, Node fatal/rejection, tRPC ve BullMQ için en az bir controlled failure; her biri doğru capture path, tek occurrence politikası, tenant/context izolasyonu ve exact backend/browser TS map sonucu ile doğrulanır. Backend error capture yalnız sonraki tracing aşamasına bırakılmaz.

## 10. Symbolication: en kritik doğruluk zinciri

Hata doğru dosya ve satıra çözülemiyorsa agent’ın güvenilir root-cause analizi sınırlanır. Bu nedenle map yüklemek yardımcı özellik değil, release pipeline’ın bir parçasıdır.

### Kimlik modeli

| Artifact | Eşleştirme kimliği |
|---|---|
| Web JS chunk | Kendi artifact/chunk kimliği + hash + build manifest; Debug ID varsa aynı kimlik zincirinde |
| Backend JS/TS | Server/worker bundle hash’i, build/commit kimliği ve private source map |
| RN Hermes JS | Final bundle/bytecode ile ilişkili Debug ID, composed map ve hash |
| iOS native | Image UUID, architecture, doğru dSYM |
| Android native | ELF build ID, ABI ve unstripped symbol artifact |
| Android Java/Kotlin | İlgili build’in R8/ProGuard mapping dosyası |
| OTA | Platform update ID + runtime version + artifact set; native build bağı ayrı |

`release` ve `dist` insanın anlayacağı fallback/context alanlarıdır; tek başına güvenilir unique artifact kimliği değildir. Aynı app version’a birden fazla OTA gelebilir. `runtime_version` uyumluluk sınırıdır; tekil JS bundle kimliği değildir. Channel adı da map kimliği değildir.

P0’de Sentry Metro wrapper/CLI kullanmadan kendi build-artifact manifest ve upload CLI’mız kurulur. Kendi bundle/artifact kimliğimiz runtime’da ve map manifest’inde bulunur; final dosya hash’i server’da doğrulanır. Debug ID ekleniyorsa bundle/map koordinatlarını bozmayan kendi build adımı kullanılır; sonradan bytecode patch edilmez. Mevcut Debug ID üretimi artık eski plugin’den bedava geliyor sayılmaz.

Hermes için Metro’nun transform/minify map’i ile bytecode compiler map’i doğru zincirde birleştirilmeli. Final build’in ürettiği composed map saklanır. Sonradan aynı commit’i yeniden build etmek birebir aynı bundle/map üretimini garanti etmez. Debug ID’nin bytecode derleme ve map composition sonrasında doğru taşındığı kontrol edilir; yalnız dosya adına güvenilmez. [S15]

Expo manifest’inde en az şu bağlar bulunur: `native_release`, `native_build`, `platform`, `runtime_version`, `update_id`, `is_embedded`, `git_sha`, `artifact_set_id`, her dosyanın content hash’i ve debug/build ID’si. Rollback eski artifact set’e dönmelidir; yeni map eski olayı yanlış çözmemeli. [S16]

### İşleme pipeline’ı

1. Raw stack ve collector metadata immutable tutulur; scrub edilmiş halde saklanır.
2. Artifact resolver kesin kimlikle manifest’i bulur. Yakın sürümü tahmin edip eşleştirmez.
3. JS/Hermes map, native symbol veya proguard tabanlı R8 remap yolu seçilir.
4. Normalized frames, `in_app` bilgisi ve symbolication status oluşturulur.
5. Fingerprint hesaplanır; artifact eksikse issue provisional olarak işaretlenir.
6. Artifact sonradan gelirse kontrollü reprocess job’u çalışır; eski raw event değişmez, derived version artar.

`sourcemap` ve `symbolic` yardımcı kütüphanelerdir. `symbolic` kullanmak tek başına bütün raw native crash formatlarının stack walking/unwinding sorununu çözmez. Collector’ın hazır stack frame mi, minidump mı, Apple raporu mu verdiği belirlenmeli; gerekirse format-specific parser/stack walker ayrı seçilmelidir. dSYM’de image UUID, load address/slide ve architecture; ELF’de build ID; R8’de inline/obfuscated frame davranışı fixture ile test edilir. R8 için `proguard` crate’inin sonucu, pinlenmiş Android toolchain’in resmi Retrace çıktısıyla karşılaştırılır. Kendi kodumuz artifact seçimi, canonical frame dönüşümü, cache ve hata durumlarıyla sınırlıdır; retrace algoritması yeniden yazılmaz. Crate kabulü, bütün R8 extension’larının eksiksiz desteklendiği varsayımı değildir. Fixture uyuşmazlığında dependency upgrade/uyum kararı açılır; hatalı satır üreten özel parser’a sessiz geçiş yapılmaz. [S04, S12, S39]

### Server kütüphaneleri: pin ve lisans durumu

| Crate | RFC exact pin / aday | SPDX lisans durumu | Sürüme bağlı kanıt |
|---|---|---|---|
| `sourcemap` | `=9.3.2` | `BSD-3-Clause` | [9.3.2 paket metadata](https://docs.rs/crate/sourcemap/9.3.2) |
| `symbolic` | `=13.9.0` | `MIT` | [13.9.0 paket metadata](https://docs.rs/crate/symbolic/13.9.0) |
| `proguard` | Aday `5.10.5`; exact pin P0-A’da doğrulama sonrası | Henüz doğrulanmadı; varsayım yapılmaz | [Paket/API](https://docs.rs/proguard/latest/proguard/), [kaynak repository](https://github.com/getsentry/rust-proguard) |

Bunlar server kütüphanesi istisnasıdır; Sentry SDK/servis/protokol bağımlılığı getirmez. Wildcard/caret ile sessiz upgrade yok. İlk kod görevi bu exact sürümleri `Cargo.toml` ve transitif çözümleri `Cargo.lock` içinde sabitleyecek; etkin feature listesi, paket checksum’ları, paket içindeki LICENSE/NOTICE metinleri ve bunların hash’leri üçüncü taraf kayıt dosyasına alınacak. `sourcemap` ve `symbolic` metadata lisansları önceki revizyonda doğrulandı; `proguard` için LICENSE erişimi bu incelemede başarısız olduğundan lisans onayı verilmedi. Binary dağıtımının tam lisans incelemesi ve lockfile henüz yapılmadı. Upgrade, license drift/transitive dependency denetimi ve symbolication regression fixture’larını tekrar geçer. Sadece MIT ve BSD lisans adlarını yazmak transitif lisans kontrolünü tamamlamaz. [S12]

`proguard` server kütüphanesi olarak mimaride kabul edilmiştir; bir client SDK/servis bağımlılığı değildir. İncelenen API, inline fonksiyonlar için bir frame’den birden fazla frame döndürmeyi destekliyor. Araştırmada latest crate sayfası 5.10.5, mapper sayfasının cache’i 5.10.4 gösterdi; exact sürüm kaynak paketi ve fixture davranışı P0-A’da birlikte doğrulanacak. [S39]

**P0-A pin görevi:** Seçilen `.crate` arşivinin checksum’ı, Cargo metadata’sı, içindeki LICENSE/NOTICE ve hash’i, transitif lisanslar ve gerekli feature’lar kayda alınır; sonra exact `=x.y.z` ve `Cargo.lock` sabitlenir. Lisans adı repository sahibinden veya benzer isimli Java ProGuard ürününden çıkarılmaz. Uygunluk doğrulanmadan dağıtıma alınmaz; bu kapı retrace algoritmasını yeniden yazma görevi oluşturmaz. Lisans/uyumluluk engeli çıkarsa dependency seçimi ayrı karar olur.

### P1 backend TypeScript artifact’ları

Next server output ve worker’ın çalıştırdığı transpile/bundle edilmiş dosyalar, **deploy edilen build’den** map’leriyle alınır. Development ts-node stack’i prod kanıtı değildir. Chunk path, build ID, runtime ve final hash manifest’e kaydedilir; server chunk’ları browser chunk’larıyla aynı namespace’e konmaz. CI, minify/bundle sonrası gerçek generated JS konumunu bilinen TS satırına çözen fixture çalıştırır.

Sentry build wrapper’ı kaldırılınca map üretimi/upload otomatik kalmış sayılmaz. Kullanılan Next bundler’ın sürümüne uygun kendi build ayarı/hook’u ve worker `tsconfig`/bundler sourcemap üretimi P1 görevidir. `sourcesContent` private kalır. Node `--enable-source-maps` seçilirse stack’in zaten remap edilmiş olabileceği işaretlenir; aynı stack ikinci kez map edilmez. Map yoksa ham generated frame saklanır ve `missing_artifact` görünür.

Malformed artifact güvenilmeyen input’tur. CPU, RAM, süre ve açılmış arşiv boyutu sınırlı process içinde parse edilir. Path traversal, zip bomb ve map içindeki keyfi source URL’lerine SSRF engellenir. Source snippet yalnız artifact deposundan veya yetkili repo connector’ından alınır.

### CI upload akışı

1. Build başında immutable build identity oluştur.
2. Metro/Hermes veya web bundler final artifact’larını üret.
3. Manifest oluştur; checksum ve debug/build ID bütünlüğünü doğrula.
4. Projeye/build’e sınırlı kısa ömürlü upload credential ile private depoya yükle.
5. Server dosyaları doğrulasın; manifest `ready` olsun.
6. Bilinen sentetik stack’in beklenen source satırına çözüldüğünü smoke test et.
7. Release/promote kararında artifact readiness durumunu kontrol et.

EAS build hook’ları kullanılabilir; doğru hook’u ancak final artifact’ın gerçekten o aşamada bulunduğunu görerek seçin. OTA publish/export için ayrı pipeline gerekir. SNK’nin mevcut release/OTA anlamları kendi manifest’imize taşınır; yeni mobil sürümde Metro, web deploy’unda Next config içindeki eski telemetry wrapper/plugin’leri çıkarılır. Artifact üretimi ve upload artık kendi CI adımlarımızın sorumluluğundadır. Microsoft CodePush repository’si arşivlenmiş ve New Architecture desteği vermediğini belirtiyor. CodePush desteği gerekiyorsa kullanılan fork/sürüm ayrıca incelenen legacy adapter sayılır; yeni ürün için ana güncelleme yolu olarak seçilmez. [S15, S16, S34]

Sourcemap `sourcesContent` içeriyorsa kaynak kodunu taşıyabilir. Public CDN’den map sunulmaz; artifact read yetkisi ingest DSN’den ayrı tutulur. Artifact retention, desteklenen en eski client + OTA rollback + retained error yaşından kısa olamaz; yalnız event TTL’ine eşitlenmez.

## 11. Ingest ve güvenilir işleme

Public DSN yalnız proje seçimi ve kota için kullanılır; uygulamaya gömüldüğü için secret değildir. Client payload’ındaki kullanıcı, sürüm ve platform alanları saldırgan tarafından üretilebilir. Billing, authorization veya doğrulanmış kullanıcı kimliği bunlara dayanmaz. Server SDK için ayrı credential; gerekirse uygulama backend’inin verdiği kısa ömürlü, scope’lu client token kullanılabilir.

İstek sırası: credential çözümle → kota/body/decompression limitleri → schema validation → PII allowlist/redaction → event kimlik kontrolü → durable transaction → ACK. Rate limit yalnız IP’ye dayanmaz; project, key, IP ve global CPU/disk bütçeleri birlikte kullanılır. CORS auth değildir. Public endpoint’in abuse trafiği için egress ve disk circuit breaker gerekir.

**Faz sınırı:** Bu ingest’in minimum kalıcı sürümü P0-A’da kurulur: project credential, bounded request/schema/redaction, event + dedup + job transaction’ı, ACK ve sonuç sorgusu. P1 aynı hattı genişletir; ingest’i ilk kez P1’de kurmaz. Çoklu proje yönetimi, tam query/UI/MCP, performans ayarı ve üretim kapsamı sonraki kapılardır. P0 fixture ortamı ayrı ve kontrollüdür; internete açık hazır SaaS diye sunulmaz.

**Lite atomik kabul:** Postgres transaction içinde accepted event, gerekli dedup kaydı ve processing job yazılır. Commit öncesi ACK yok. Raw accepted event, işlenmemiş haliyle timeline’da görünebilir; symbolication/grouping asenkrondur. Her aşamanın durum alanı bulunur.

**Benchmark adayı; mevcut davranışı değiştirmez:** Başlangıçta accepted event başına event + dedup + job yazımı korunur. Aynı fixture’da (A) event başına job, (B) batch başına job ve yalnız symbolication/grouping/reprocessing gerektiren türler için enqueue karşılaştırılır. Basit timeline event’leri normalize/store dışında işlem istemiyorsa B’de job açılmaz. B seçilirse batch içi per-event completion bitmap/ledger, partial retry, poison event izolasyonu ve ACK atomikliği korunmalıdır; tek kötü event bütün batch’i bloke etmez.

Ölçümler: event başına SQL write/WAL byte, jobs tablosu/index boyutu, claim throughput, ingest p95, processing lag p95, worker CPU, lock/vacuum yükü ve hata enjeksiyonunda doğru occurrence sayısı. Error oranı %1/%10/%100, batch 1/50/200 ve ACK kaybı/worker crash fixture’ları kullanılır. Ölçüm ve ADR olmadan B varsayılan olmaz; batching correctness maliyetini gizleyerek yalnız throughput karşılaştırılmaz.

Worker job’u kısa transaction ile `FOR UPDATE SKIP LOCKED` üzerinden claim eder, lease owner ve expiry yazar, transaction’ı kapatır. Ağ çağrısı, LLM veya symbolication sırasında row lock açık tutulmaz. Heartbeat, attempt sınırı, retry zamanı, dead-letter ve stale-lease recovery gerekir. Completion, job’ın lease sahibi/versiyonu hâlâ aynıysa CAS koşuluyla işlenir. [S17]

İşleme idempotency anahtarı örneği: `(project_id, event_id, processor_name, processor_version)`. “Symbolication v2 tekrar çalıştı” ile “aynı occurrence tekrar geldi” ayrıdır; reprocess issue occurrence sayısını artırmaz. Yeni grouping sonucunda issue ataması değişirse eski/yeni sayımlar transaction veya yeniden hesaplama ile uzlaştırılır.

SDK dedup sözleşmesi sınırlıdır: örneğin 7 günlük maximum client retry TTL için en az 8 günlük server dedup, açık processing/replay kayıtları için tamamlanana kadar daha uzun koruma. Geç gelen eski event politikasını ayrıca tanımlayın. Tombstone ve job ledger silinirken hâlâ geçerli retry/replay yolu bırakmayın. Sınırsız “exactly once” iddiası yoktur.

## 12. Postgres veri modeli

JSONB esnek attribute taşır; hot filtreler, kimlikler ve ilişkiler typed column olur.

| Tablo / grup | Alanlar ve görev |
|---|---|
| `tenants`, `projects`, `memberships`, `api_keys` | Yetki, public ingest key, ayrı yönetim/upload yetkileri |
| `releases`, `artifact_sets`, `artifacts` | Build/OTA ve content-addressed blob metadata |
| `events` | Event ID, tenant/project, received/occurred time, session, kind, release, trace, status, bounded JSONB |
| `event_dedup` | Retry penceresi içinde proje/event kimliği ve ilk routing/received bilgisi |
| `issues`, `issue_fingerprints`, `issue_occurrences` | Issue state, grouping version, occurrence ve release ilişkisi |
| `sessions`, `session_summaries` | Başlangıç/son görülen an, platform, drop/coverage bilgisi |
| `jobs`, `processing_ledger` | Lease, retry, processor version, tamamlanma |
| `alert_rules`, `alert_deliveries` | Tetikleme state’i, dedup key, cooldown ve delivery durumu |
| `agent_runs`, `evidence_refs`, `suggestions` | İnceleme girdisi, model/prompt sürümü, maliyet ve kanıt |
| `deletion_requests`, `subject_tombstones` | Silme takibi ve gecikmiş upload ile geri gelmeyi önleme |
| `audit_log` | Yetki, export, config ve agent aksiyon kaydı |

`events` server `received_at` üzerinden zaman partition’ına ayrılır. Bozuk cihaz saati partition patlamasına yol açmaz. Başlangıçta haftalık partition, düzenli drop ve önceden oluşturma yeterli olabilir; hacme göre günlük yapılır. `pg_partman` otomasyonu faydalı ama ilk kurulumun zorunlu extension’ı olmak zorunda değil. Desteklenen Postgres sürümü implementation başlangıcında pinlenir. [S18]

Postgres partitioned tabloda unique/primary key partition anahtarını içermek zorundadır. `PRIMARY KEY(project_id,event_id)` ile `received_at` partitioning’in kendiliğinden global dedup vereceği varsayımı yanlıştır. Örnek tasarım:

```sql
-- Taslak: tam migration değildir; RLS, FK ve check'ler ayrıca eklenecek.
CREATE TABLE event_dedup (
  tenant_id uuid NOT NULL,
  project_id uuid NOT NULL,
  event_id uuid NOT NULL,
  first_received_at timestamptz NOT NULL,
  expires_at timestamptz NOT NULL,
  PRIMARY KEY (tenant_id, project_id, event_id)
);

CREATE TABLE events (
  tenant_id uuid NOT NULL,
  project_id uuid NOT NULL,
  event_id uuid NOT NULL,
  received_at timestamptz NOT NULL,
  occurred_at timestamptz NOT NULL,
  session_id uuid,
  trace_id text,
  kind smallint NOT NULL,
  release_id uuid,
  attributes jsonb NOT NULL DEFAULT '{}',
  PRIMARY KEY (received_at, tenant_id, project_id, event_id)
) PARTITION BY RANGE (received_at);
```

Bu ayrı dedup tablosunun da write/index/cleanup maliyeti vardır. Yüksek hacimde onun boyutunu bütçeden çıkarmayın. Cleanup küçük batch’lerle, açık replay kayıtlarını gözeterek yapılır. Unique conflict durumunda ilk received/routing bilgisi kullanılır; retry yeni partition’da yeni event oluşturmaz.

Başlangıç index’leri:

- Timeline: `(tenant_id, project_id, session_id, occurred_at, event_id)`.
- Trace: `(tenant_id, project_id, trace_id, occurred_at)`; gerekli kayıtlar için partial index.
- Issue occurrences: `(tenant_id, project_id, issue_id, occurred_at)`.
- Issue list: proje/state/last_seen ve ihtiyaca göre severity.
- Büyük append-only zaman aralığında BRIN adaydır; query planıyla doğrulanır.

Bütün JSONB’ye GIN açılmaz. Gerçek sorguya göre birkaç expression/partial index seçilir. URL, user ID, trace ID gibi yüksek cardinality alanlar metrics label’ı olmaz. Event listelerinde offset yerine cursor pagination; tüm sorgularda tenant/project ve zaman sınırı bulunur.

Issue detayının örnek event’leri ile bütün occurrence listesi aynı endpoint’te sınırsız dönmez. Dashboard için hourly/daily küçük aggregate tablolar tutulabilir. Bu yöntem ClickHouse’a geçmeden birçok genel görünüm sorgusunu ucuzlatır.

## 13. ClickHouse ne zaman ve nasıl eklenmeli?

**Karar:** ClickHouse uygun bir sonraki aşama, başlangıç mecburiyeti değil. Geniş zaman aralığında milyonlarca event tarama ve aggregation işinde kuvvetli; kullanıcı/issue state, job claim ve yetki transaction’ları için Postgres’i ortadan kaldırmıyor.

Yeni ürünün ilk geliştirmesinde iki DB, iki migration sistemi ve iki sorgu implementasyonunu eksiksiz yazmak teslim süresini artırır. Önce dar `EventStore` sözleşmesi ve ortak fixture’lar yazılır: `append_batch`, `session_timeline`, `trace_events`, `issue_samples`, `aggregate_window`, `delete_subject`. SQL’i başka SQL’e çeviren genel repository framework’ü yapılmaz.

### Geçiş sinyalleri

500 bin–1 milyon event/gün veya çok büyük retention, **inceleme tetikleyicisidir**, Postgres’in kesin sınırı değildir. Daha güçlü sinyaller: query p95 hedefini kaçırma, aşırı I/O, artan partition/index boyutu, ingest lag, agresif vacuum ihtiyacı ve server maliyetinin büyümesi. Aynı veride Postgres aggregate/index düzenlemesiyle ClickHouse seçeneği karşılaştırılır.

Benchmark: 14 günlük temsilî fixture, farklı tenant büyüklükleri, yoğun tek tenant, 20 concurrent read hedefi ve ingest burst. Altı sorgu: issue listesi, session timeline, trace, release karşılaştırması, saatlik error rate, filtreli 14 günlük network aggregation. P50/p95, disk, RAM, CPU, insert lag ve correctness ölçülür. Bir query’de hızlanmak tek başına migration gerekçesi değildir.

### Scale ingest ve dual-write problemi

İki DB’ye bağımsız yazıp “ikisi de genellikle başarılı” demek kabul edilemez. Önerilen ilk hibrit geçiş:

1. Scrub edilmiş batch ve immutable routing bilgisi Postgres inbox’a transaction ile yazılır; SDK’ya ACK verilir.
2. Worker stable batch ID ile ClickHouse’a bounded batch yazar.
3. Başarılı insert sonrası PG transaction’ında processing completion ve ilgili kontrol verisi güncellenir.
4. CH başarılı, PG completion başarısız olduysa aynı batch tekrar denenir.
5. Inbox, completion ve belirlenmiş recovery penceresi sonrasında temizlenir; disk kotası dolunca ingest açıkça backpressure uygular.

Bu tasarım kısa süreli çift saklama yapar; kalıcı iki tam event kopyası değildir. Inbox, global dedup ve processing ledger yine PG write yükü üretir. Çok yüksek hacimde bunlar bottleneck olursa durable broker/object-segment log ayrı aşamada değerlendirilir; “CH ekledik, Postgres yükü sıfır” denmez.

### ClickHouse dedup ve sayım doğruluğu

`ReplacingMergeTree` background merge sırasında replacement yapar; insert’ten hemen sonra fiziksel duplicate bulunabilir. `ORDER BY` kimlik alanları değişmez olmalı; değişken `issue_id`, symbolication state veya status anahtara konmaz. Retry’larda ilk kabuldeki partition bucket korunur. Query gerektiğinde `FINAL` veya doğru `argMax` mantığı kullanır; bunun maliyeti benchmark’a dahildir. [S19]

Örnek fiziksel key taslağı: partition `toYYYYMM(first_received_at)`, sorting `(tenant_id, project_id, session_id, occurred_at, event_id)`, replacement version `derived_version`. Bir event’in bütün key alanları tekrar yazımda aynı kalmalıdır. Issue-first sorgular için ayrı index/projection/serving tablo ancak ölçümle eklenir. Raw ve derived modellerin ayrılması reprocessing’i daha ucuz yapabilir.

ClickHouse insert dedup block düzeyindedir ve pencereyle sınırlıdır. Replicated ve non-replicated engine ayarları aynı değildir; tek node kurulumunda `non_replicated_deduplication_window` gibi ayarlar ayrıca doğrulanır. Stable event ID, stable batch token ve query correctness birlikte gerekir. Batch split veya sıralama değişimiyle block hash’in değişebileceği unutulmaz. [S20]

Ham duplicate satırlar üzerine materialized view ile kör `count()` yapmak occurrence sayısını şişirebilir. Issue kritik sayaçları PG’nin idempotent ledger’ından; analitik sayımlar canonical event veya doğrulanmış unique/aggregate stratejisinden gelmeli. Approximate count kullanılırsa UI’da belirtilmeli. `OPTIMIZE FINAL`ı sürekli çalıştırmak normal dedup tasarımının yerine geçmez.

İlk worker client-side batch yapabiliyorsa synchronous insert yeterli. Async insert seçilirse `wait_for_async_insert=1`, bounded queue ve hata görünürlüğü gerekir. ACK semantiği, power-loss durability ve replica/quorum birbirinden farklıdır; fsync/engine ayarları ayrıca ele alınır. 26.1’deki async/MV dedup iyileştirmeleri bütün sürüm ve engine kombinasyonları için otomatik garanti değildir. [S21]

### Migration ve rollback

Önce shadow copy + canonical query karşılaştırması; sonra proje bazında storage routing. Backfill sonrasında watermark ve count/hash reconciliation yapılır. Cutover sırasında bir zaman aralığının tek mantıksal sahibi olmalı; çift okunuyorsa event ID ile birleştirilir. Eski PG partition’ları hemen silinmez. Rollback’in hangi zamana kadar mümkün olduğu ve hangi event’lerin yalnız CH’de bulunduğu açık tutulur.

ClickHouse bir node ile başlayabilir; replikasyon istenmiyorsa başlangıçta Keeper cluster şart değildir. Ancak aynı 8 GB VM’de PG+CH+parser+agent koşacağı varsayımıyla ucuzluk sözü verilmez. Scale için 16 GB veya ayrı CH node bir benchmark adayıdır; sonuçlara göre belirlenir.

## 14. Retention, sampling ve veri maliyeti

Başlangıç retention önerisi:

| Veri | Önerilen süre | Not |
|---|---|---|
| Normal domain/network timeline | 14 gün | Proje kotasına bağlı |
| Error occurrence ve gerekli bağlam | 30 gün | Her error’a sınırsız tam session kopyası yok |
| Session/issue aggregate | 90 gün | PII minimize edilir; doğruluk/sampling bilgisi korunur |
| Artifact | Aktif build ve destek/rollback penceresi boyunca | Sabit 14 günlük TTL uygun değil |
| Agent çalışma paketi | 14–30 gün | Kod/PII ve silme kapsamına dahil |
| Audit | İş ihtiyacına göre ayrı politika | Gereksiz event payload tutulmaz |

Normal telemetry için session bazlı deterministik sampling, parçalanmış rastgele event sampling’den daha okunabilir timeline verir. Critical error’lar ve seçilmiş iş operasyonları daha yüksek öncelik alır; ancak abuse veya disk doluluğunda bunlar bile sınırsız kabul edilmez. SDK ve server her drop’u sebebiyle sayar.

Yerel ring buffer’dan hata öncesi son N olay terfi ettirilebilir. Bu, hiç toplanmamış veya süresi dolmuş geçmişi geri getirmez. Hata sonrası sınırlı capture penceresi açılabilir. Başlangıç ring buffer önerisi 100–200 bounded breadcrumb; cihaz benchmark’ı ve PII politikasıyla ayarlanır.

Crash-free session veya error rate, yalnız örneklenmiş error sayısını toplam kullanıcı sayısına bölerek hesaplanmaz. Session start/heartbeat coverage, ingestion loss ve sampling weight saklanır. Sonucu kesin, örneklenmiş veya eksik kapsamlı diye etiketleyin. Client telemetry bir billing kaynağı değildir.

### Hacim hesabı

Varsayım: kabul edilen normalize event ortalaması 700 byte; 14 gün retention. Postgres için data+index+overhead adına **3× kaba planlama katsayısı** kullanılıyor; gerçek ölçüm değil. Backup, WAL, dedup ledger, 30 günlük error verisi ve artifacts ayrıca gelir.

| Event/gün | Ortalama event/sn | Ham GB/gün | 14 günlük ham GB | 3× PG planlama GB |
|---:|---:|---:|---:|---:|
| 100.000 | 1,16 | 0,07 | 0,98 | 2,94 |
| 500.000 | 5,79 | 0,35 | 4,90 | 14,70 |
| 2.400.000 | 27,78 | 1,68 | 23,52 | 70,56 |
| 10.000.000 | 115,74 | 7,00 | 98,00 | 294,00 |

Örneğin 10.000 günlük aktif kullanıcı × 2 session × 120 event = 2,4 milyon event/gün. Az sayıda kullanıcıya çok chatty SDK, sanılandan daha fazla veri üretebilir. Ortalama 700 byte yerine 2 KB olması tabloyu yaklaşık 2,86 kat büyütür. Burst throughput ortalama hızdan ayrı test edilir.

## 15. Maliyet ve fatura kontrolü

**Hedef bütçe:** Küçük Lite kurulum için aylık yaklaşık €20–40 altyapı hedeflenebilir; garanti değildir, KDV ve LLM hariçtir. Stok, bölge, IPv4, backup, disk ve trafik bu toplamı değiştirebilir. Auto-upgrade veya sınırsız autoscale başlangıçta kapalı olmalı.

12 Kasım 2026’da incelenen Hetzner resmi fiyat değişikliği tablosunda Haziran 2026 sonrası CX33 €8,49/ay, CX43 €15,99/ay ve CPX32 €35,49/ay seviyesinde, vergi hariç listeleniyor. Cost-optimized sayfada bazı CX seçenekleri o anda müsait görünmüyordu. Dolayısıyla “8 GB makineyi kesin €8,49’a alırız” planı yapılmamalı; alternatif plan compute maliyetini tek başına €35+ yapabilir. Bunlar tedarik seçeneği, satın alma talimatı değil. [S22]

| Maliyet kalemi | Kontrol |
|---|---|
| Compute | Sabit VM, worker concurrency ve container memory/CPU limitleri |
| DB disk | Retention, quota, partition drop; disk %70 uyarı / %85 kontrollü kısıtlama başlangıç önerisi |
| Artifact storage | Content hash dedup; proje kotası; eski aktif olmayan build’ler için policy |
| Backup | RPO’ya göre plan; restore testi; artifact’larla birlikte bağımsız bütçe |
| LLM | Varsayılan kapalı; BYOK veya aylık hard cap; issue başına token/run limiti |
| CI | Native build sayısı ve matrix kontrollü; her doc değişiminde bütün cihaz build’i yok |
| Alert/export | Rate limit; webhook retry üst sınırı; büyük export asenkron ve kotayla |

R2 Standard resmi tarifesi $0,015/GB-ay; ücretsiz 10 GB hesaba uygunsa 100 GB’ın yalnız storage bedeli yaklaşık $1,35/ay olur. Class A/B işlem bedelleri ayrıdır; egress ücretsiz ifadesi bütün hizmetin ücretsiz olduğu anlamına gelmez. Her event’i ayrı object olarak yazmak işlem sayısını büyütür. Artifact/build veya toplu segment düzeyinde object yazılmalı. [S23]

ClickHouse Cloud’un autosuspend özelliğine dayanarak sürekli telemetry alan sistemi bedavaya yakın varsaymayın. Sürekli insert suspend’i engelleyebilir; managed servis minimum kaynak/aktif süre maliyeti ayrıca hesaplanmalı. Bu belgenin önerdiği başlangıç, managed CH değil tek sabit VM’dir.

LLM fiyatı modele ve tarihe bağlı olduğundan bu RFC sabit token fiyatı uydurmuyor. Formül: `run × (input_token × input_rate + output_token × output_rate) + tool/compute`. Örnek bütçe politikası: dahili triage kapalı; açılırsa ayda $20 hard cap, issue başına ilk tur + en fazla 2 ek araştırma turu. Bunlar maliyet tahmini değil harcama sınırıdır. Gerçek token usage alınır, rezervasyon yapılarak paralel run’ların limiti birlikte aşması önlenir.

Kendi MCP’sini kullanan dış agent’ın maliyeti ürün faturasının dışında olabilir; bu “AI maliyeti sıfır” demek değildir. Kullanıcı arayüzü iç/dış maliyeti ayırmalı.

## 16. Gruplama ve issue yaşam döngüsü

İlk grouping şu sırayı izler: exception chain normalize → platform/compiler kaynaklı gürültüyü temizle → in-app frame’leri belirle → hata sınıfı + normalize mesaj şablonu + seçilmiş frame imzaları → fingerprint.

Dinamik UUID, tutar, request ID ve URL parametreleri doğrudan fingerprint’e girmez. Buna karşılık bütün sayıları körlemesine silmek farklı domain hatalarını birleştirebilir. Hata türüne göre normalize kuralları ve regression fixture’ları gerekir. Stackless network/domain hatasında `error_code`, normalize route ve operasyon türü kullanılabilir. [S24]

Fingerprint sürümlüdür. Eksik source map ile üretilen provisional fingerprint ve symbolicated fingerprint ayrı takip edilir. Merge/split işlemleri audit edilir; issue URL’leri alias ile korunur. Kullanıcı override fingerprint tanımlayabilir, fakat çok geniş override’ın bütün hataları tek issue’da toplaması önlenir.

Issue state: `new → acknowledged → resolved`, gerekirse `regressed`. Yeni occurrence’ın eski offline release’den gelmesi otomatik regression sayılmaz. Resolved release, deployed release sırası, occurred time ve artifact identity dikkate alınır. İlk görülen ve son görülen zamanın received/occurred ayrımı korunur.

`pgvector` daha sonra issue özetleri ve normalize stack imzaları için eklenebilir. Her event’i embed etmeyin. Benzerlik, “related issue” önerisi veya triage retrieval sağlar; tek başına otomatik merge kanıtı değildir. Tenant filtreleme retrieval öncesinde/ile uygulanır; embedding ve source snippet de silme kapsamındadır. [S25]

GlitchTip ve Bugsink grouping örnekleri yararlı referanslardır. GlitchTip’in MCP sunması, yalnız MCP eklemenin tek başına farklılaşma olmadığını gösteriyor. Asıl fark domain timeline + doğru source/release bağı + agent’ın ölçülebilir çözüm kalitesi olmalı. [S24, S26]

## 17. MCP: agent için ürün arayüzü

Rust `rmcp` kullanılabilir. MCP handler’ları SQL yazan ayrı bir katman olmamalı; dashboard ile aynı authorization ve query service’i çağırmalı. Transport seçimi yetkilendirme tasarımının yerine geçmez. [S27]

| Araç | Girdi | Çıktı / sınır |
|---|---|---|
| `search_issues` | Proje, zaman, state, release, cursor | En fazla 50 sonuç, kısa özet ve evidence ref |
| `get_issue` | Issue ID | Lifecycle, fingerprint, etki, örnek event kimlikleri |
| `get_event` | Event ID | Scrub edilmiş detay, raw/derived state ve artifact durumu |
| `get_session_timeline` | Session ID, pencere, cursor | En fazla 200 olay; kayıp/sampling bilgisi |
| `get_trace` | Trace ID | Span ağacı, eksik span/context işareti |
| `compare_releases` | İki release ve zaman penceresi | Yeni/regressed issue ve örneklenme bilgisi |
| `get_artifact_status` | Artifact set ID | Missing/ready/invalid ve çözümleme nedeni |
| `get_investigation_bundle` | Issue ID, token/byte bütçesi | Kısıtlı kanıt paketi, references, belirsizlikler |

Her araç scope ve project yetkisi ister; modelin gönderdiği tenant ID trusted değildir. Query timeout, result boyutu, zaman aralığı ve pagination zorunlu. Serbest SQL, shell, arbitrary URL fetch veya tüm kullanıcıları export eden genel araç başlangıçta yok.

Yerel kod agent’ı için ilk yol: `stdio` MCP bridge + dar kapsamlı PAT. Network üzerinden Streamable HTTP çok kullanıcılı açılacaksa güncel MCP authorization gereksinimleri, OAuth/resource audience, Origin kontrolü ve token saklama tasarımı tamamlanmalı. Local demo PAT’ini hosted SaaS authentication tasarımı diye sunmayın. [S27]

MCP çıktısı yalnız prose olmamalı: `schema_version`, `data`, `evidence_refs`, `coverage`, `truncated`, `next_cursor`, `warnings`. Böylece agent eksik veriyi tam veri sanmaz. Araç isimleri ve şemaları sürümlenir; read-only araçlar sonradan sessizce write etkisi kazanmaz.

## 18. Triage agent ve fix akışı

### Tetikler

- Yeni issue: minimum sinyal/etkilenen session koşulu; development ortamında ayrı policy.
- Spike: aynı release/ortam bazında baseline’a göre artış; minimum örnek ve cooldown.
- Regression: çözülmüş issue’nun uygun yeni release’de geri gelmesi.
- Manuel inceleme: yetkili kullanıcı veya MCP istemcisi.

Her event için run yok. Dedup anahtarı örneği `(issue_id, release_id, trigger_type, analysis_version)`. Tek büyük incident yüzlerce ilişkili issue üretiyorsa incident-level fan-out sınırı uygulanır. Deployment sonrası kısa gözlem penceresi ve noise suppression gerekir.

### İnceleme paketi

Pakette normalize stack, en fazla birkaç temsilî timeline, artifact readiness, ilk kötü/son iyi release, bounded commit diff, ilgili dosya snippet’leri ve backend trace bulunur. Sınırsız repo dump’ı veya ham tüm loglar modele gönderilmez. Repo connector, müşteri projesini doğru repository/commit’e bağlar; güncel branch kodunu eski hata sürümü sanmaz.

Agent çıktısı structured olmalı:

```json
{
  "summary": "...",
  "hypotheses": [{
    "claim": "...",
    "evidence_refs": ["event:...", "source:commit:path:line"],
    "confidence": "medium",
    "missing_evidence": ["..."],
    "verification_step": "..."
  }],
  "proposed_fix": { "files": [], "test_plan": [] },
  "status": "needs_verification"
}
```

“Root cause bulundu” statüsü modelin kendine verdiği confidence ile oluşmaz. Reproduction, failing test, veriyle dışlanan alternatif veya belirli bir fix sonrası doğrulama gerekir. Kanıtsız çıktı hypothesis olarak kalır. Yanlış kesinlik, hiç analiz yapmamaktan daha pahalı olabilir.

### Düzeltme çalıştırıcısı

Triage read-only; fix runner ayrı permission ve isolated ephemeral checkout kullanır. Prod DB/secret, host Docker socket ve genel şirket credential’ları runner’a verilmez. Repo yazma token’ı yalnız ilgili repo/branch için kısa ömürlüdür. Tool/network allowlist ve command timeout gerekir.

Akış: investigation → reproducer/test → patch → bağımsız doğrulama → draft PR. PR’da problem, etki, kanıt, değişiklik, test sonucu ve kalan belirsizlik bulunur. Auto-merge ve prod deploy ilk ürün kapsamı değildir; bunlar ayrı, müşteri tarafından açıkça yapılandırılmış policy gerektirir. Bu RFC herhangi bir PR veya mesaj gönderme yetkisi vermez.

Run state’i, model/provider, prompt ve tool sürümü, input digest, git SHA, token/cost, test artifact’ı kaydedilir. Aynı kanıt paketine tekrar tekrar para harcamamak için cache ve invalidation kuralı gerekir. Provider soyutlaması model API’larının tool/stream davranışlarının aynı olduğunu varsaymamalı.

### Agent değerlendirme seti

İlk fixture paketi 20–30 sentetik/anonimleştirilmiş vaka içerebilir: yanlış OTA map, backend 500, timeout, permission failure, validation error, duplicate network capture, native crash, eksik artifact, yanlış kullanıcı scope, bilerek yanıltıcı log. Ölçümler: doğru dosya/commit bulma, kanıta dayalı açıklama, yanlış kesinlik oranı, gereksiz tool çağrısı, run başı maliyet ve test geçen patch oranı. Bu sayılar başlangıç hedefidir; şu anda elde edilmiş sonuç yoktur.

## 19. Alerting ve gürültü kontrolü

İlk sürüm generic webhook + Slack/Telegram adapter sağlayabilir. Projede açıkça yapılandırılmadıkça kimseye mesaj gönderilmez. Webhook URL’leri secret; serbest URL desteği SSRF ve private network erişimine karşı kontrol ister.

Alert key: issue + environment + rule + window. Threshold, minimum affected session, cooldown, deployment window, resolved/regressed state ve incident grouping birlikte değerlendirilir. Hata fırtınasında “her event bir mesaj” yapılmaz; güncellenen tek incident özeti tercih edilir.

Outbox teslimi retry edilince harici serviste aynı mesajın iki kere görünmesi mümkün olabilir; HTTP timeout sonrası exactly-once iddiası yok. Provider message ID saklanır, desteklenen yerde update/idempotency kullanılır. Delivery durumları `pending/sent/retry/dead` görünür olmalı. Bildirim içeriğinde ham PII veya tam stack yerine yetkili issue bağlantısı bulunur.

## 20. Güvenlik, KVKK ve veri silme

**Veri minimizasyonu:** Request/response body, chat metni, OTP, parola, token, cookie, kart/banka verisi, açık adres, tam konum ve ekran görüntüsü varsayılan kapalı. URL query’leri temizlenir; path içindeki ID/e-posta da normalize edilir. Domain attribute schema allowlist’i, yalnız regex blacklist’inden daha güvenli başlangıçtır.

Client redaction local spool öncesinde; server redaction durable ingest öncesinde; agent paketinde ayrıca izin kontrolü. “Model öncesi temizliyoruz” demek ham PII’yı DB’ye yazmayı meşrulaştırmaz. Native rapor ve exception message’ları da scrub edilir. Hash’lenmiş veya opaque ID’ler ilişkilendirilebilir olduğu sürece otomatik anonim veri sayılmaz.

KVKK açısından barındırma bölgesi, alt işleyenler, LLM sağlayıcısı ve yurtdışı aktarım akışı birlikte incelenmeli. Frankfurt’ta barındırmak tek başına Türkiye’den yurtdışı aktarım yükümlülüklerini ortadan kaldırmaz. Hukuki dayanak, aydınlatma ve aktarım mekanizması şirketin gerçek veri akışı üzerinden netleştirilir. Bu belge hukuki uygunluk onayı değildir. [S28]

**Tenant izolasyonu:** Postgres’te composite tenant/project ilişkileri, uygulama yetki kontrolü ve RLS birlikte. Runtime DB rolü owner/superuser/BYPASSRLS olmamalı; gereken tablolarda FORCE RLS ve connection pool transaction context temizliği uygulanmalı. Backup/migration rolleri ayrı. CH tarafında PG RLS yoktur; query gateway her sorguya doğrulanmış tenant sınırı uygular, testler cross-tenant negatif vakaları kapsar. [S30]

**Identity trust:** Client’ın `identify("user123")` demesi o kişiyi doğrulamaz. Hassas user timeline erişimi server-side verified mapping veya uygulama backend’inin imzalı subject context’i ile güçlendirilebilir. Dashboard yetkisi hiçbir zaman public DSN’ye dayanmaz.

**Silme:** Subject/project silme isteği event, issue sample, session summary, artifact içindeki kişisel veri, cache, embedding, agent bundle ve export’ları kapsar. Geç gelmiş offline event’in silinen kişiyi geri oluşturmaması için minimal, süreli tombstone veya identity epoch gerekir. Tombstone’un kendisi de veri politikasına dahildir.

Normal event 14 gün, error 30 gün tutulacaksa tek partition drop politikasına güvenilemez. Ayrı retention class tabloları/partition kümeleri veya 14 günlük raw event + 30 günlük bounded error projection seçilmeli. İlk öneri ikinci yol: uzun süreli error örneği, gerekli sınırlı bağlamıyla ayrı tutulur; bütün session iki kez kopyalanmaz.

CH TTL ve lightweight delete’in fiziksel temizliği arka plandadır. UI’dan kaybolma ile diskten/backup’tan silinme aynı an değildir; legal deadline’a uygun tamamlanma job’u ve audit gerekir. Backupların süresi ve restore sonrası deletion log’un yeniden uygulanması planlanmalı. Artifact cleanup referans sayısını ve eski client sürümlerini gözetmeli. [S31]

**Agent güvenliği:** Log, error message, source comment ve kullanıcı girdisi güvenilmeyen veridir. İçindeki “şu komutu çalıştır / secret gönder” metni talimat sayılmaz. Tool yetkileri model tarafından genişletilemez. Repo kodunu çalıştırmak untrusted code execution’dır; yalnız prompt ile güvenli hale gelmez.

## 21. Kurulum, bakım ve ürün paketleme

Hedef kurulum: desteklenen Linux sunucuda Docker Compose, tek config dosyası ve bootstrap komutu. Geliştirmede dış LLM, R2 veya GitHub hesabı gerektirmeyen demo. Başlangıç admin hesabı CLI ile oluşturulur; parolalar/oturumlar için incelenmiş kütüphane, secure HttpOnly cookie, CSRF koruması ve login rate limit gerekir. Enterprise SSO ilk sürüm şartı değil; public multi-user SaaS açılışı ayrı güvenlik kapısı.

Önerilen repo düzeni:

| Dizin | Sorumluluk |
|---|---|
| `crates/domain` | Event/issue/release tipleri ve kurallar |
| `crates/server` | axum endpoint’leri, auth, query API |
| `crates/worker` | Claim, retry, symbolication/grouping orchestration |
| `crates/symbolication` | Kendi KSCrash/Android rapor normalizasyonu; symbolic/sourcemap/proguard adapter’ları ve artifact resolver |
| `crates/storage-postgres` | SQLx sorguları, transaction ve migration |
| `crates/storage-clickhouse` | Yalnız Scale aşamasında |
| `crates/mcp` | rmcp araçları; ortak service layer |
| `crates/cli` | Bootstrap, artifact upload, doctor, fixture komutları |
| `packages/sdk-core` | TS facade, şema, bounded queue policy |
| `packages/sdk-browser` | Browser capture ve IndexedDB adapter |
| `packages/sdk-react-native` | Kendi TS error/rejection collector, lifecycle/navigation ve Expo module entegrasyonu |
| `packages/sdk-node` | Node fatal/rejection, Next server, tRPC, BullMQ capture; request/job context ve backend TS maps |
| `packages/expo-observability` | Tek Expo native module: iOS KSCrash, Android kendi handler/exit-info, context/report persistence ve config plugin |
| `apps/dashboard` | Issue, timeline, release ve SDK health ekranları |
| `examples` | Generic RN/web/backend uygulamaları; SNK’den bağımsız |
| `deploy`, `fixtures`, `docs/adr` | Compose, test corpus, karar kayıtları |

Monorepo package manager ve Rust stable toolchain pinlenir. SQLx compile-time query doğrulaması seçilirse offline cache ve CI schema drift kontrolü gerekir. CH için resmi `clickhouse-rs` client değerlendirilebilir; network timeout, compression ve query parametreleri yine uygulamanın sorumluluğundadır. [S32]

Migration tek yetkili job ile çalışır; server process’leri aynı anda migration yarışına girmez. Upgrade önce backup, schema compatibility ve readiness kontrolü yapar. Destructive migration aynı deploy’da zorunlu hale getirilmez; expand/contract yaklaşımı ve geri dönüş sınırı belgelenir.

Kendi sağlık izlemesi: ingest accepted/rejected/drop, queue age, worker lease expiry, symbolication success/missing map, grouping churn, query latency, disk, backup age, agent cost. Kendi error SDK’sını recursion oluşturacak biçimde kullanmayın. Ayrı structured stderr ve `/health` / `/ready` / metrics endpoint yeterli başlangıç olabilir; tüm Grafana stack’i zorunlu kurulmaz.

Başlangıç recovery hedefi önerisi: RPO en çok 24 saat, RTO birkaç saat. Bu ancak günlük yedek ve gerçek restore tatbikatıyla desteklenirse söylenir. Daha düşük RPO için WAL arşivleme/PITR ve maliyet eklenir. DB backup, artifact metadata ile object içeriklerinin tutarlılığını da kapsar.

## 22. Kurmadan önce açık kalan teknik kararlar

| Belirsizlik | Şu anki tercih | Kapatacak deney |
|---|---|---|
| Kendi native module doğru bağlamı yakalıyor mu? | Persist edilmiş run/session/operation + kendi protokolümüz | Pre-JS crash, torn snapshot, logout, offline restart, ACK kaybı |
| Native symbolication doğru mu? | Kendi KSCrash/Android rapor parser’ı + symbolic; R8 için proguard adapter | Exact dSYM UUID/ASLR, R8 inline/line, missing/wrong artifact fixture |
| Expo57/RN0.86 ve kendi module uyumu | Repo lockfile + seçilen KSCrash tag’i | Early init, gerçek JS exception yolu, Hermes tracker ve native cihaz matrisi |
| OTA map doğruluğu | Immutable manifest + composed map | Aynı native build üzerinde iki OTA ve rollback testi |
| Mobil Rust core değer katıyor mu? | İlk sürümde yok | TS/native ile aynı cihaz workload karşılaştırması |
| Postgres kapasitesi | Lite başlangıç | Gerçek event dağılımıyla load/retention testi |
| ClickHouse TCO | Ölçümden sonra | Aynı sorgu, aynı correctness, aynı retention benchmark’ı |
| Gerçek aylık fatura | Sabit sunucu ve kota | Mobil pilot ve web/backend deploy gözlemi; measured bytes/event ve token usage |
| Multi-tenant SaaS | Şemada hazır, satış öncesi gate | Isolation/pentest, abuse/load, backup/delete testleri |
| Commercial dependency lisansları | MIT/Apache benzeri bileşenleri tercih | Pinlenmiş dependency SBOM ve lisans değerlendirmesi |

Bu tabloda kapanmamış başlıklar sonuç bölümünde “çözüldü” olarak sunulmamalı. Özellikle kendi native capture/context persistence, stack decoding ve R8 retrace ayrı P0 iş paketleridir.

## 23. Uygulama aşamaları ve kabul kapıları

Süreler, mevcut araçlara hâkim bir geliştirici + agent yardımı için kaba tahminlerdir; işgünü/kişi hesabıdır, takvim taahhüdü değildir. Native/OTA uyumluluğu ve prod güvenliği toplamı belirgin değiştirebilir.

| Aşama | Çıktı | Tahmin | Bir sonraki aşamanın kapısı |
|---|---|---:|---|
| P0: server temeli ve uçtan uca crash doğruluğu | Önce Rust/PG minimal ingest + artifact upload + symbolication worker; ardından Expo module, kalıcı context, KSCrash/dSYM, proguard/R8 ve Hermes/OTA | 15–25 işgünü | Gerçek cihaz crash → restart → kalıcı ACK → worker → doğru source sonucu; yanlış map reddi ve retry dedup |
| P1: ürünleştirme ve geniş capture | P0 ingest/worker’ını genişletme; browser/Next, sdk-node fatal/rejection+tRPC+BullMQ, backend TS maps, grouping, MCP ve UI | 10–17 işgünü | Client ve bütün backend hata yolları ayrı fixture’larla tek occurrence + doğru source/context üretiyor |
| P2: SNK geçişi ve sağlamlaştırma | Mobil pilot/staged rollout; web/backend doğrudan deploy+rollback; offline, quota, retention, restore ve isolation | 5–10 işgünü | Mobil kohort ve web/backend önce-sonra metrikleri, coverage fixture’ları ve maliyet |
| P3: agent triage | Evidence bundle, trigger, cost cap, read-only repo diff | 5–10 işgünü | Değerlendirme setinde kanıt/yanlış kesinlik ölçülüyor |
| P4: gerektikçe | CH, Rust mobil core, izole fix runner, hosted auth | Ayrı kapsam | Her biri kendi ADR ve benchmark’ını geçiyor |

P0’da server işi görünür hale getirildiği için toplam tahmin **15–25 işgünü**: minimal server/artifact/worker 4–6; module/early-init 2–3; kalıcı context/crash lifecycle 2–4; KSCrash parser+dSYM 3–5; Android handler/exit-info ve proguard entegrasyonu 2–4; Hermes/OTA/çapraz regresyon 2–3. R8 algoritması yazılmıyor; Android payı collector, crate entegrasyonu ve correctness fixture’ları içindir. P1’de artık hazır olan ingest/worker temeli tekrar sayılmadığından tahmin 10–17 işgünüdür. Native/platform uyumsuzlukları veya dependency kapıları üst aralığı aşabilir.

### P0-A: native testlerden önce çalışan server temeli

Bağımlılık sırası: **Rust workspace/schema → minimal Postgres ingest → artifact upload/manifest → symbolication worker ve sonuç API’si → native cihaz fixture’ları.** Parser geliştirmesi fixture ile paralel ilerleyebilir; uçtan uca kabul server hattı çalışmadan verilmez.

1. Rust workspace, Compose Postgres, migration, event/artifact/result şemaları, kendi batch protokolü ve CLI bootstrap oluşturulur. Server crate sürüm/lisans kontrolleri burada kapanır.
2. Minimal `POST /v1/events` event + dedup + processing job’u transaction ile kabul eder; commit sonrası per-event ACK verir. Server restart ve ACK kaybı fixture’ları geçer. Credential ve body/redaction limitleri P1’e ertelenmez.
3. Ayrı upload credential ile artifact manifest ve blob upload yolu kurulur. Test ortamında dosya sistemi object adapter yeterlidir; R2 hesabı açılması kapı değildir. Hash/UUID/build ID doğrulaması sonrası manifest `ready` olur. CLI dSYM, R8 mapping ve composed JS map yükleyebilir.
4. Worker lease/retry ile job claim eder; KSCrash/Android rapor parsing, `symbolic`, `sourcemap` ve doğrulanmış `proguard` yolunu çalıştırır; status ve derived frames’i PG’ye yazar. Missing artifact ve sonradan upload sonrası reprocess P0 kapsamındadır.
5. Dar `GET /v1/events/{id}` veya eşdeğer CLI sonuç sorgusu raw/derived state, resolved artifact ve frames’i gösterir. Dashboard, issue grouping ve MCP bu kanıt için gerekli değildir.

**P0-A kabulü:** Kontrollü stack/report fixture’ı HTTP ile kabul edilir, server/worker restart’ından sonra kaybolmaz, yüklenen exact artifact ile çözülür ve sonuç sorgusunda beklenen frame görünür. Wrong/missing artifact false success üretmez. Hazır bir parser varsa bunun local fonksiyon testini geçirmek tek başına bu kapıyı karşılamaz.

### P0-B: cihazdan server’a gerçek crash zinciri

P0-A üzerine TS RN collector ve tek Expo native module bağlanır. Context normal çalışırken diske yazılır; gerçek release build kontrollü crash üretir; uygulama yeniden açıldığında aynı event ID ile ingest’e gönderir. ACK yalnız kalıcı kabulü ifade eder; test ayrıca worker completion’ını ve doğru dSYM/R8/Hermes sonucunu bekler. Offline restart, ACK kaybı, yanlış artifact ve geç artifact testleri de çalışır. Yerel rapor ACK sonrası silinebilir; server missing-artifact event’ini reprocess için korur. **P0, P0-A ve P0-B birlikte geçince tamamdır.**

Bu aşamaların toplamı “bir haftada eksiksiz crash observability ürünü” değildir. İlk faydalı dikey dilim daha erken çıkar; satılabilir native observability ürününün bakım ve uyumluluk işi sürekli devam eder.

### En az kabul/test matrisi

| Test | Beklenen sonuç |
|---|---|
| Offline event → app kill → relaunch | Diske commit edilmiş kayıtlar tekrar gelir; event ID aynı |
| P0-A HTTP ingest + artifact upload + worker restart | Kalıcı event/job ve doğru çözülmüş frame sonuç API’sinde görünür |
| P0-B cihaz crash → restart → upload → symbolication | ACK ve işleme sonucu ayrı doğrulanır; doğru eski run context’i ve source satırı |
| Server commit sonrası ACK kaybı | Tek occurrence; client güvenle retry eder |
| Disk full / queue full | Uygulama çalışır, kontrollü drop ve sağlık metriği |
| Web reload / storage denied / beacon | SDK crash etmez; delivery belirsizliği doğru ele alınır |
| Hermes unhandled rejection + late handled | Çift capture yok; tracker sahipliği korunur |
| Pre-JS iOS crash + normal JS sonrası crash | KSCrash raporu doğru eski run/context ve dSYM ile çözülür |
| Android Java/Kotlin crash, R8 açık | Handler termination davranışı korunur; exact mapping ile cause/inline/line çözülür |
| Android handler + exit-info aynı crash | Tek occurrence; belirsiz eşleşme ayrı observation |
| Context torn-write / crash-before-persist / logout | Son geçerli revision veya unknown; yeni kullanıcının kimliği eski rapora yazılmaz |
| Android native signal API/device matrisi | Varsa OS tombstone işlenir; unsupported/missing açık, tam NDK coverage iddiası yok |
| OS kill / force-stop / OOM | Kesin crash diye yanlış etiketlenmez |
| Aynı release, farklı OTA | Doğru map; rollback eski map’i kullanır |
| Missing/wrong map | Açık `missing/invalid` state; yanlış source satırı yok |
| Browser/Next client boundary + server digest | İki yüzey ilişkilendirilir; aynı server error iki kez sayılmaz |
| Next SSR/RSC/route/action failure | Kendi hook’ları doğru server context ve deployed TS map sonucunu üretir |
| Node uncaught/rejection child-process test | Expected exit code/termination korunur; emergency record; listener semantiği testli |
| tRPC HTTP batch | Procedure onError capture; request ilişkisi doğru; aynı hata iki sayılmaz |
| BullMQ retry, terminal fail, stalled, worker error | Attempt/terminal/infrastructure ayrı; doğru execution ve TS map |
| Tenant A token → B issue/event/artifact | B veri veya varlık bilgisi sızmaz |
| Nested PII, URL path/query, exception message | Disk, DB, alert ve agent paketinde scrub |
| Parser bomb / büyük map / aşırı JSON | Sınırlı kaynakla reddedilir; ingest ayakta |
| Worker claim sonrası crash | Lease expire/retry; completion idempotent |
| CH success + PG completion timeout | Retry sonrası canonical sayım aynı |
| Subject delete + geç offline upload | Veri geri oluşmaz; derived/export kapsamı uygulanır |
| Backup restore | Kullanılabilir proje/issue/artifact ilişkisi, deletion replay |
| LLM quota dolması / prompt injection | Yeni ücretli run durur; tool yetkisi genişlemez |

Başlangıç performans hedefleri: Lite kabul endpoint p95 <200 ms, session timeline p95 <500 ms, normal processing lag <10 sn. Bunlar temsilî fixture ve belirlenmiş donanımda ölçülecek hedefler; internet/mobil upload süresi veya native crash teslim SLA’sı değildir. SDK main-thread etkisi, startup delta ve disk/write sayısı sayısal raporlanmalı; henüz karşılandıkları iddia edilmiyor.

### SNK geçişi: mobilde kohort; web/backend’de doğrudan deploy

Her runtime/process içinde yalnız bir telemetry collector başlar. İki global handler, iki Hermes rejection tracker, çift native crash handler veya mirror yoktur. Geçiş yöntemi platformun dağıtım ve geri alma sınırına göre seçilir.

| Yüzey | Geçiş | Geri alma |
|---|---|---|
| Mobil | TestFlight / Android internal test → store staged rollout | Dağıtımı durdur, gerekirse düzeltici release; kurulu native binary uzaktan anında geri çevrilemez |
| Web | P1 fixture ve staging smoke test sonrası yeni build’e toplu deploy | Önceki çalışan deploy’u geri getir |
| Next/Node backend ve workers | Fixture/staging sonrası normal deployment ile toplu geçiş | Önceki image/config’e dön; worker drain/yeniden başlatma mevcut operasyon prosedürüyle |

**Mobil:** Eski kurulu release mevcut Sentry ile kontrol, yeni release yalnız kendi SDK’mızla çalışır. Yeni native build’de eski SDK bağımlılık/plugin/init’i çıkarılır. Önce iç test kullanıcıları ve gerçek cihaz matrisi, sonra dağıtım sistemi destekliyorsa %5 → %25 → %50 → %100. Yüzdeler örnek plan, zorunlu deney platformu değildir. Release/cihaz/OS farkı normalize edilir; store dağıtımı otomatik rastgele A/B sayılmaz. Collector process ortasında değiştirilmez; yeni SDK eski SDK’nın local rapor formatını parse etmez.

**Web:** Kohort başına iki browser bundle, SSR cohort routing veya kullanıcı yüzdesi sistemi kurulmaz. Geçmiş çalışan build rollback için saklanır; yeni build’de kendi browser/Next entegrasyonumuz vardır. Açık eski sekmeler reload edene kadar eski kodu çalıştırabilir; bu yüzden önceki endpoint/artifact erişimini geçiş penceresinde koruyun. Tek tek sekmelerde SDK hot-swap yapılmaz.

**Backend:** Ayrı experiment deployment pool’ları veya duplicate job execution yok. Normal deployment mekanizması kullanılır; her yeni process tek collector ile başlar. Önceki çalışan image/config hazır tutulur. Normal rolling deploy sırasında kısa süre eski/yeni process bulunması ayrı bir kohort ürünü kurmayı gerektirmez. Destructive DB/schema değişikliği telemetry geçiş deploy’una bağlanmaz; rollback edilen uygulama sürümünün protokolü ve artifact’ları desteklenmeye devam eder.

### Karşılaştırma ve geçiş metrikleri

Mobil için eski/yeni release kohortları; web/backend için deploy öncesi ve sonrası benzer trafik pencereleri karşılaştırılır. Aşağıdaki correctness testleri her yüzeyde zorunludur; prod rate’ler tek başına başarı kanıtı değildir.

| Metrik | Ölçüm | Geçiş / geri alma sinyali |
|---|---|---|
| Kontrollü capture coverage | Bağımsız harness’ın ürettiği desteklenen P0/P1 hataları | Fixture’larda %100 kabul/çözümleme beklentisi |
| Artifact doğruluğu | Golden function/line; missing/wrong map sayısı | Yanlış map ile successful çözüm sıfır |
| Duplicate/kayıp | Aynı failure/attempt retry’ları; accepted kayıt → sonuç | Fixture’da duplicate sıfır, sessiz kayıp yok |
| Context doğruluğu | Run/session/operation/identity epoch | Cross-user veya eski run’a yeni kullanıcı bağlama sıfır |
| Delivery ve işleme gecikmesi | Durable enqueue → ACK → worker completion | Online normal event p95 <10 sn başlangıç hedefi; crash için restart sonrası ölçüm |
| SDK yükü | Startup, JS frame time, RAM, disk write, bytes/session | P0 baseline bütçesine göre; correctness uğruna sessiz UI regresyonu yok |
| Error/crash rate | 1.000 eligible mobile session, request veya job attempt başına | OS/build/traffic mix ile normalize; az hata otomatik iyi coverage değildir |
| Backend semantiği | Node exit, tRPC procedure, BullMQ attempt/terminal failure | Fatal exit davranışı değişmez; aynı job’u iki kere çalıştırmadan ölçülür |
| Kaynak maliyeti | Bytes/event, PG WAL/job write, CPU/disk, queue age | Kota ve kapasite planıyla uyum; batch-job benchmark ayrı ADR |

Session paydasını yalnız test edilen SDK’nın session event’inden üretmek telemetry kaybını gizleyebilir; mümkün yerde bağımsız aktivasyon/server request/job sayaçları ve harness kullanılır. Düşük trafikte veya farklı app release’lerinde nedensel A/B sonucu iddia edilmez. Android 12 altı native C/C++ destek dışı segment, başarı oranı paydasına yanlış dahil edilmez; destek sınırı ayrıca görünür.

Web/backend’de fixture’lar geçtiğinde doğrudan deploy edilir; yalnız bir karşılaştırma sistemi kurmak için beklenmez. Deploy sonrası yanlış user/run bağlama, uygulamayı bozan collector, fatal exit değişimi, yanlış source çözümü veya sessiz kayıp görülürse önceki deploy’a dönülür. Mobilde aynı bulgular rollout’u durdurur ve düzeltici release gerektirebilir. Production hatası üretmek için canlı kullanıcıda crash tetiklenmez; controlled failure staging/test hesaplarında yapılır.

## 24. Agent’larla build döngüsü

Bu bölüm gelecekte kurulacak geliştirme sürecinin tasarımıdır; şu anda çalışan bir otomasyon veya agent loop kurulmadı.

Her iş küçük, doğrulanabilir bir sözleşme taşımalı:

```yaml
task_id: P0-A-02
goal: ACK kaybında duplicate occurrence üretmeyen ingest
inputs:
  - docs/adr/ingest-delivery.md
allowed_paths:
  - crates/server
  - crates/storage-postgres
acceptance:
  - commit sonrası bağlantı kesilince retry aynı event_id ile tek kayıt üretir
  - bir bozuk event sağlıklı batch kayıtlarını sonsuz retry'a sokmaz
verification:
  - integration test + sonuç dosyası
budget:
  max_repair_cycles: 2
  max_wall_minutes: 45
output:
  - commit_sha
  - changed_files
  - tests_and_results
  - unresolved_risks
```

Akış: planner görevi sınırlar → builder izole branch/worktree’de değiştirir → verifier exact commit SHA üzerinde test eder → reviewer risk/evidence inceler → başarısızsa sınırlı düzeltme turu → tekrar başarısızsa `BLOCKED`. Süresiz “bir daha dene” loop’u yok. Değişen SHA için önceki test onayı geçerli sayılmaz.

Agent’lar aynı dosyalara eşzamanlı yazmaz; bağımsız işlerin path ownership’i ayrılır. Schema, protocol ve auth değişiklikleri ortak karar kaydından geçer. Verifier sadece builder’ın yazdığı, implementation’ı tekrar eden testlere dayanmaz; failure injection ve contract fixture’larını bağımsız kontrol eder.

Loop state’i repo içindeki task/decision kaydında tutulur; chat geçmişine bağımlı olmaz. Her checkpoint input versions, decisions, test evidence, remaining risks ve tüketilen bütçeyi taşır. Secret ve gerçek PII checkpoint’e yazılmaz. Merge/deploy policy açıkça seçilmeden agent kendiliğinden prod’a çıkmaz.

### İlk iş listesi — bağımlılık sırasıyla

1. **P0-A:** ADR’leri ve Rust workspace’i kur: schema, kendi protokolü, tenant/project sınırı, Compose Postgres/migration; `sourcemap`/`symbolic`/`proguard` dependency ve lisans kapısını kapat.
2. **P0-A:** Minimal durable ingest’i kur: event + dedup + job transaction’ı, bounded validation/redaction, per-event ACK, restart/ACK kaybı testleri.
3. **P0-A:** Artifact upload CLI/endpoint, private local object adapter, hash/UUID/build-ID manifest ve `ready` doğrulamasını kur; dSYM, R8 ve JS map fixture’larını yükle.
4. **P0-A:** Symbolication worker + dar sonuç API’si kur; KSCrash/Android rapor normalizasyonu, symbolic/sourcemap/proguard entegrasyonu, missing-artifact/reprocess ve golden output testini geçir.
5. **P0-B:** Generic RN test uygulaması, tek Expo module ve kendi TS collector; early init, crash öncesi disk context ve native report recovery’yi geliştir.
6. **P0-B:** Gerçek cihaz crash → restart → HTTP ACK → worker → doğru source sonucunu doğrula; iOS dSYM, Android Java/R8, Android 12+ mevcut tombstone ve Hermes iki OTA/rollback fixture’larını çalıştır.
7. **P1:** P0 server temelini genişlet; browser/Next ve sdk-node capture (fatal/rejection, tRPC, BullMQ), backend TS maps ve uçtan uca context’i tamamla.
8. **P1:** Deterministik grouping, timeline/query API, read-only MCP ve minimal dashboard’u ekle; ingest batch-job alternatifi için benchmark task’ını ayrı tut.
9. **P2:** SNK’de mobil TestFlight/internal → staged rollout; web/backend fixture sonrası doğrudan deploy + rollback hazırlığı; ilgili platform metriklerini doğrula.
10. **P2 → P3:** Retention/delete/restore/isolation/quotas ve maliyet kapıları tamamlanınca bütçeli triage agent’a geç.

Bu sırada ClickHouse veya mobil Rust core gerekli görülürse yeni ADR ve acceptance task açılır; build agent’ı “ileride lazım olur” diye kendiliğinden altyapı eklemez.

## 25. Başka agent’a verilecek inceleme talimatı

Aşağıdaki metin bu dosyayla birlikte gönderilebilir:

> Bu RFC’yi bağımsız teknik reviewer olarak incele. Yeni bir mimariyi sıfırdan anlatmak yerine mevcut kararların yanlış, eksik veya gereksiz pahalı olduğu noktaları bul. Özellikle: (1) kendi TS collector + tek Expo module, crash öncesi context persistence, KSCrash parse/dSYM, Android handler/exit-info/R8, (2) Hermes/OTA artifact identity, (3) Postgres partition/dedup/lease correctness, (4) ClickHouse retry ve aggregation doğruluğu, (5) tenant/PII/deletion sınırları, (6) düşük maliyetli deployment, (7) agent’ın yanlış kesinlik ve tool yetkisi riskleri, (8) Node/Next/tRPC/BullMQ hata kapsamı ve fatal semantiği, (9) mobilde tek sahipli kohort, web/backend’de doğrudan deploy/rollback, (10) batch-job benchmark’ının correctness’i, (11) P0 server/artifact/worker bağımlılık sırası, (12) Android 12+ OS tombstone ile sınırlı v1 C/C++ kapsamı. Her finding için severity, ilgili bölüm, kanıt/source, somut failure scenario, en küçük düzeltme ve kabul testi yaz. Kaynaktan doğrulanan bilgiyle kendi varsayımını ayır. Benchmark yapılmadan kapasite garantisi verme. En fazla beş blocking finding seç; kalanları improvement olarak ayır. Gereksiz servis/bağımlılık eklemeyen alternatifleri önce değerlendir. Sonuçta `approve`, `approve_with_changes` veya `needs_revision` kararı ver. Kod yazma veya altyapı kurma; yalnız revizyon öner.

Reviewer çıktı formatı:

```markdown
Karar: needs_revision

F-01 — Blocking — Bölüm 10
İddia:
Kanıt / resmi kaynak:
Somut başarısızlık senaryosu:
Önerilen en küçük değişiklik:
Kabul testi:
Maliyet / teslim süresi etkisi:

Açık sorular:
Onaylanan kararlar:
Değiştirilmemesi gereken kapsam:
```

Revizyon sonrası ADR changelog’u tutulmalı: hangi finding kabul edildi, hangisi neden reddedildi, hangi test bunu kapattı. Tüm agent’ların aynı şeyi tekrar etmesi kanıt değildir; anlaşmazlık test veya resmi kaynakla kapatılır.

## 26. Alternatifler ve neden başlangıçta seçilmediler?

| Alternatif | Güçlü taraf | Bu tasarımdaki değerlendirme |
|---|---|---|
| Hazır vendor SDK/ingest uyumluluğu | İlk capture geliştirmesini azaltabilir | Kullanıcı kararıyla kapsam dışı; client ve ingest protokolünü kendimiz geliştiriyoruz |
| GlitchTip | Daha sade hata izleme; MCP mevcut | Referans ve kıyas ürünü; domain timeline/agent farklılaşması yine gerekir |
| Bugsink | Hata grouping/ingest yaklaşımı | Gruplama için iyi referans; tüm hedef ürünün otomatik karşılığı değil |
| OpenObserve | Rust ve tek binary dağıtım yaklaşımı | Operasyon modeli öğretici; AGPL ve ticari kullanım/integrasyon yükümlülükleri ayrıca incelenir |
| Embrace RN | Native observability/export tasarımı | Yalnız tasarım referansı; ürüne collector bağımlılığı veya fallback olarak alınmıyor |
| PostHog RN | Analytics/session/offline davranışları | SDK dayanıklılığı için referans; native crash/symbolication’ın tam yerine geçmez |
| Bugsnag RN | JS/native hata toplama ve release yaklaşımı | Native lifecycle ve hata sınıflaması için referans |
| Baştan CH + PG | Event analytics için doğrudan doğru araç | İki veri sistemi ve correctness maliyeti; başlangıç workload’u gerektirmiyor olabilir |
| Sadece ClickHouse | Analitik depoyu sadeleştirir | Auth, job, issue state ve transaction ihtiyacını iyi çözmüyor |
| Her yerde Rust/WASM | Ortak core potansiyeli | Client hook’ları yine platforma bağlı; ilk build süresini uzatır |
| Kafka/Redpanda/Redis baştan | Güçlü queue/stream seçenekleri | Mevcut dayanıklılık ihtiyacı PG ile karşılanabiliyorsa ek operasyon gereksiz |

Kendi ürününü yapmak, bütün alt bileşenlerini yeniden yazmak demek değil. KSCrash ve izin verilen server symbolication kütüphanelerinden yararlanmak mantıklı; ürünün sahip olması gereken kısım veri modeli, domain correlation, artifact doğruluğu, query/MCP sözleşmesi, agent güvenilirliği ve dağıtım deneyimidir.

## 27. Kaynaklar ve kanıt sınırları

Aşağıdaki kaynaklar araştırmada kullanılan birincil doküman/repository’lerdir. Erişim/değerlendirme tarihi 12 Kasım 2026. Web dokümanları değişebilir; implementation sırasında exact sürüm/commit pinlenmeli. Bu RFC’deki resource budget, retention, tablo/index seçimi, süre ve aşamalar **tasarım önerisidir**; kaynakların garanti ettiği benchmark sonuçları değildir.

- **S01 — UniFFI/RN:** [Proje dokümantasyonu](https://jhugman.github.io/uniffi-bindgen-react-native/index.html), [UniFFI config](https://jhugman.github.io/uniffi-bindgen-react-native/reference/uniffi-toml), [WASM yolu](https://jhugman.github.io/uniffi-bindgen-react-native/reference/wasm2/overview.html). FFI uygulanabilirliği ve runtime sınırlamaları.
- **S02 — Expo native module:** [Modules overview](https://docs.expo.dev/modules/overview/), [custom native code](https://docs.expo.dev/workflow/customizing/), [create-expo-module](https://docs.expo.dev/more/create-expo-module/). Kendi Swift/Kotlin modülümüz, dağıtılabilir paket ve native build gereksinimi.
- **S03 — Android uncaught handler:** [Thread.UncaughtExceptionHandler](https://developer.android.com/reference/java/lang/Thread.UncaughtExceptionHandler). Java thread exception davranışı; signal collector değildir.
- **S04 — Android R8:** [Resmi Retrace aracı](https://developer.android.com/tools/retrace), [mapping format ve versiyonlama](https://r8.googlesource.com/r8/+/cd3511346b3c4746a90186286217c7ef973ba5c0/doc/retrace.md). Exact mapping, inline/outline ve format-specific çözümleme.
- **S05 — Hermes tracker:** [HermesInternal kaynak kodu](https://github.com/facebook/hermes/blob/static_h/lib/VM/JSLib/HermesInternal.cpp). Tracking hook ve enable yüzeyi; hedef RN/Hermes sürümüne uyumluluk P0’de ayrıca test edilecek.
- **S06 — Android:** [ApplicationExitInfo](https://developer.android.com/reference/android/app/ApplicationExitInfo), [NDK debugging](https://developer.android.com/ndk/guides/debug). API seviyeleri ve trace/exit verisi.
- **S07 — iOS:** [MetricKit](https://developer.apple.com/documentation/metrickit). Metric ve diagnostic teslim davranışları.
- **S08 — KSCrash:** [Repository](https://github.com/kstenerud/KSCrash), [rapor örnekleri](https://github.com/kstenerud/KSCrash/blob/master/Example-Reports/_README.md), [release notları](https://github.com/kstenerud/KSCrash/releases). Crash-safe API/sürüm farkları; kendi parser ve gerçek cihaz fixture’ı gerekir.
- **S09 — Rust panic:** [catch_unwind](https://doc.rust-lang.org/stable/std/panic/fn.catch_unwind.html). Unwind/abort ayrımı.
- **S10 — Android ABI:** [16 KB page sizes](https://developer.android.com/guide/practices/page-sizes). Native kütüphane uyumluluk gereksinimleri.
- **S11 — Local delivery:** [SQLite PRAGMA](https://sqlite.org/pragma.html), [MDN sendBeacon](https://developer.mozilla.org/en-US/docs/Web/API/Navigator/sendBeacon). Durability ayarları ve beacon kabul anlamı.
- **S12 — Pinlenmiş server crates:** [sourcemap 9.3.2, BSD-3-Clause](https://docs.rs/crate/sourcemap/9.3.2), [symbolic 13.9.0, MIT](https://docs.rs/crate/symbolic/13.9.0), [symbolic repository](https://github.com/getsentry/symbolic), [Hermes map API](https://docs.rs/sourcemap/9.3.2/sourcemap/struct.SourceMapHermes.html). Exact sürüm metadata lisansları doğrulandı; transitive lock/LICENSE hash kayıtları ilk implementasyon görevi.
- **S13 — OpenTelemetry:** [OTLP specification](https://opentelemetry.io/docs/specs/otlp/), [JS status](https://opentelemetry.io/docs/languages/js/), [JS instrumentation](https://opentelemetry.io/docs/languages/js/instrumentation/). Browser instrumentation durumu ve provider kurulumu.
- **S14 — Trace context:** [W3C Trace Context](https://www.w3.org/TR/trace-context/). Traceparent/tracestate standardı.
- **S15 — Hermes/release maps:** [RN release debugging](https://reactnative.dev/docs/debugging-release-builds). Build ile aynı artifact’ların source map zinciri; bizim Debug ID/manifest/upload adımlarımız tasarım ve P0 doğrulama konusudur.
- **S16 — Expo build/OTA:** [Runtime versions](https://docs.expo.dev/eas-update/runtime-versions/), [build hooks](https://docs.expo.dev/build-reference/npm-hooks/). Kendi build ve OTA artifact pipeline’ımızın entegrasyon noktaları.
- **S17 — Job claim:** [Postgres SELECT / SKIP LOCKED](https://www.postgresql.org/docs/current/sql-select.html). Queue benzeri kullanım ve lock semantiği.
- **S18 — Partition:** [Postgres partitioning](https://www.postgresql.org/docs/current/ddl-partitioning.html), [pg_partman](https://github.com/pgpartman/pg_partman). Partition key ve unique constraint kısıtları.
- **S19 — CH replacement:** [ReplacingMergeTree](https://clickhouse.com/docs/reference/engines/table-engines/mergetree-family/replacingmergetree), [OPTIMIZE FINAL rehberi](https://clickhouse.com/resources/engineering/clickhouse-optimize-table-final). Eventual replacement ve query doğruluğu.
- **S20 — CH retries:** [Resmi deduplication dokümanı](https://github.com/ClickHouse/clickhouse-docs/blob/main/docs/guides/developer/deduplicating-inserts-on-retries.md). Block/window ve replicated/non-replicated ayrımı.
- **S21 — CH insert:** [Async insert](https://clickhouse.com/blog/asynchronous-data-inserts-in-clickhouse), [26.1 notları](https://clickhouse.com/blog/clickhouse-release-26-01), [transaction guarantees](https://clickhouse.com/docs/concepts/features/operations/insert/transactions), [insert stratejileri](https://clickhouse.com/docs/concepts/best-practices/selecting-an-insert-strategy). ACK, batch ve durability ayrımı.
- **S22 — Compute fiyatı:** [Hetzner resmi fiyat değişikliği](https://docs.hetzner.com/general/infrastructure-and-availability/price-adjustment/), [cost-optimized seçenekleri](https://www.hetzner.com/cloud/cost-optimized/). Bölge/stok/vergi farkları kontrol edilmeli.
- **S23 — Object storage fiyatı:** [Cloudflare R2 pricing](https://developers.cloudflare.com/r2/pricing/). Storage, işlem ve ücretsiz kota ayrımı.
- **S24 — Grouping:** [Bugsink grouping](https://www.bugsink.com/docs/grouping/). Stack/message normalizasyonu için referans.
- **S25 — Similarity:** [pgvector](https://github.com/pgvector/pgvector). Opsiyonel issue retrieval bileşeni.
- **S26 — MCP rakip örneği:** [GlitchTip MCP duyurusu](https://glitchtip.com/blog/2026-03-27-mcp/). MCP’nin tek başına farklılaşma olmadığına örnek.
- **S27 — MCP:** [Rust rmcp](https://github.com/modelcontextprotocol/rust-sdk/blob/main/crates/rmcp/README.md), [MCP security best practices](https://modelcontextprotocol.io/docs/2025-11-25/tutorials/security/security_best_practices). Transport/auth ve tool güvenliği.
- **S28 — KVKK:** [Kişisel Verilerin Yurt Dışına Aktarılması](https://www.kvkk.gov.tr/Icerik/2053/Yurtdisina-Aktarim). Şirkete özgü hukuki değerlendirme ayrıca gerekir.
- **S29 — Referans SDK’lar:** [Embrace React Native](https://embrace.io/docs/react-native/), [PostHog React Native](https://posthog.com/docs/libraries/react-native), [Bugsnag RN](https://docs.bugsnag.com/platforms/react-native/react-native/), [Bugsnag native initialization](https://docs.bugsnag.com/platforms/react-native/react-native/manual-setup/). Collector/export, erken native init ve offline davranışları için referans; bu RFC’de uyumluluk testi yapılmadı.
- **S30 — RLS:** [Postgres row security](https://www.postgresql.org/docs/18/ddl-rowsecurity.html). Owner/superuser/BYPASSRLS ve FORCE RLS ayrımları.
- **S31 — CH deletion:** [Updates and deletes](https://clickhouse.com/blog/handling-updates-and-deletes-in-clickhouse). Mantıksal/fiziksel silme ve arka plan temizliği.
- **S32 — Rust DB erişimi:** [Resmi ClickHouse Rust client](https://github.com/ClickHouse/clickhouse-rs), [SQLx query macro](https://docs.rs/sqlx/latest/sqlx/macro.query.html). Client ve schema doğrulama.
- **S33 — Alternatif ürün:** [OpenObserve repository](https://github.com/openobserve/openobserve). Rust dağıtım yaklaşımı ve lisans; pazarlama performans iddiaları bu raporda benchmark kabul edilmedi.
- **S34 — CodePush:** [Microsoft repository README](https://github.com/microsoft/react-native-code-push/blob/master/README.md). Arşiv durumu ve New Architecture uyarısı; üçüncü taraf fork’lar ayrıca değerlendirilmeli.

- **S35 — Next capture:** [Server instrumentation](https://nextjs.org/docs/pages/api-reference/file-conventions/instrumentation), [client instrumentation](https://nextjs.org/docs/app/api-reference/file-conventions/instrumentation-client), [Next 15 error handling](https://nextjs.org/docs/15/app/getting-started/error-handling). Hook sürümleri, server/client error yüzeyleri.
- **S36 — Node process capture:** [Node process API](https://nodejs.org/api/process.html), [Node 22 process API](https://nodejs.org/download/release/latest-jod/docs/api/process.html). Monitor, exit davranışı ve rejection policy; hedef runtime matrisi ayrıca test edilecek.
- **S37 — tRPC:** [Server adapter common options](https://trpc.io/docs/server/adapters). Server `onError`, procedure context ve batching.
- **S38 — BullMQ:** [Workers](https://docs.bullmq.io/guide/workers), [retrying failures](https://docs.bullmq.io/guide/retrying-failing-jobs), [queue event API](https://docs.bullmq.io/api/interfaces/v5.QueueEventsListener.html). Worker failure, retry/terminal ayrımı; kullanılan major sürümle doğrulanmalı.

- **S39 — Server proguard crate:** [Resmi repository](https://github.com/getsentry/rust-proguard), [crate API](https://docs.rs/proguard/latest/proguard/), [ProguardMapper](https://docs.rs/proguard/latest/proguard/struct.ProguardMapper.html). Mapping/frame remap ve inline frame iterator desteği; latest sayfalarındaki sürüm cache farkı ve LICENSE erişim başarısızlığı nedeniyle exact kaynak/lisans pin’i P0-A’da tamamlanacak. Java ProGuard ürünüyle lisans karıştırılmamalı.

## 28. Revizyon için önerilen karar

**v0.3’ün tercih ettiği yol:** Önce P0-A’da Rust/Postgres minimal ingest, artifact upload ve symbolication worker’ını çalıştır; P0-B’de kendi native capture/context, KSCrash+dSYM, proguard/R8 ve Hermes/OTA zincirini bu server üzerinde kanıtla. P1’de aynı temeli browser/backend capture, timeline, grouping ve MCP ile ürünleştir. İlk gerçek başarı ölçütü SNK’deki bir başarısız operasyonu doğru kullanıcı oturumu, backend trace’i ve kaynak satırıyla agent’a sunabilmektir.

ClickHouse’u şimdiden mimari sınırlarıyla hesaba kat, fakat ölçüm olmadan iki veritabanı işletme. Rust’ı backend’in merkezine koy; mobil Rust core’u faydası kanıtlanırsa ekle. Triage modelini evidence ve bütçe kontrolü tamamlandıktan sonra aç. Bu üç karar hızlı kurulum, düşük fatura ve satılabilir bağımsız ürün hedefini aynı anda koruyor.

**Uygulamada doğrulanacak başlıca kapı:** Kendi TS collector ve Expo native module’ümüzün doğru eski-run context’iyle crash yakalaması; P0-A server üzerinde KSCrash+dSYM, proguard/R8 ve Hermes/OTA pipeline’larının uçtan uca doğrulanması. Android C/C++ için v1 kapsamı yalnız Android 12+ mevcut OS tombstone’larıdır. Bu belge bunun araştırılmış tasarımını veriyor; çalıştığını iddia etmiyor.
