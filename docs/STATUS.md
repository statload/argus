# Durum: RFC v0.3 kabul matrisine karşı ne doğrulandı?

Son güncelleme: 2026-11-13. "Geçiyor" = bu repodaki otomatik test gerçek Postgres + gerçek HTTP sunucu + gerçek worker ile geçiyor.
"Yazıldı, doğrulanmadı" = kod var ama iddia edilen ortamda (cihaz, gerçek framework build'i, üretim) çalıştırılmadı.

**Desteklenen sürümler ve özellik başına beş kademeli durum (uygulandı / CI testli / gerçek framework build'i / cihaz /
üretim): [`docs/VERIFICATION.md`](VERIFICATION.md).** Bu belge o tablonun dayandığı koşu kayıtlarını ve ölçümleri tutar;
tarihli kayıtlar o günkü commit için doğrudur. 2026-11-13'te düzeltilen eski ifadeler: VERIFICATION.md "Corrections".

## Aşamalar
| Aşama | Durum |
|---|---|
| **P0-A** server temeli: ingest, artifact upload, symbolication worker, sonuç API'si | **Geçiyor** (`crates/e2e/tests/p0a.rs`, CI'da) + gerçek binary ile duman testi |
| **P0-B** cihazdan gerçek crash zinciri | **Android: geçiyor** — fiziksel cihaz (General Mobile G510, Android 12 / API 31) + emülatör Android 14 (API 34) ve **Android 10 (API 29)**: `scripts/android-crash-matrix.sh` 7/7, Google Retrace ile birebir, API 31+ gerçek OS tombstone. **iOS: simülatörde geçiyor** (`scripts/ios-crash-matrix.sh` 7/7 + çevrimdışı), fiziksel iPhone **ertelendi** (cihaz yok; TestFlight/canlıda bakılacak). İki OTA + rollback iki platformda da geçiyor (`scripts/ota-test.sh`). Expo 57 / RN 0.86 / Hermes Release build'leri. Fiziksel cihaz koşusu `b8cad8e` (2026-11-12) kodundadır; sonraki SDK değişiklikleri (kaydedici, flag, Rust çekirdeği) o cihazda koşulmadı |
| **P1** browser/Next/node capture, gruplama, query API, MCP, dashboard, alerting | **Geçiyor.** Server tarafı `product.rs` (CI'da). Capture yolları **gerçek** Next 15.5 + tRPC 11 + BullMQ 6 + headless Chrome ile: `scripts/p1-real-e2e.sh` → 11 hata yolu, 11 issue, doğru TS dosya/satır/fonksiyon, tarayıcı→sunucu trace'i, Node fatal çıkış kodu korunuyor |
| **P2** SNK geçişi | Sürüyor: staging sunucusu AWS'te ayakta (`main` `8f118c8`, 2026-11-13). Workers: SNK #923 merge edildi, yalnız **dev** ortamından Argus'a gönderiyor. Mobil: SNK #932 merge edildi; uygulama yalnız yerel Debug build'lerinde koştu, Argus'a teslimat **iOS simülatöründen kanıtlı, Android'den doğrulanmadı**. Web, 0.3.0'dan sonraki ilk kararlı npm yayınını bekliyordu: 0.8.0 2026-11-15'te yayınlandı (altı paket `latest`; 0.6.0 ve 0.7.0 yalnız aday sürüm `0.6.0-rc.2` / `0.7.0-rc.1` olarak `next` etiketinde yayınlanmıştı ve 0.8.0 ikisinin de yerini aldı; 0.5.0 kesildi, yayınlanmadı), web henüz 0.8.0'a geçmedi; main'de 0.8.1 kesildi (`c6eb522`, mobil düzeltmeler), yayınlanmadı; admin, ajans sırada; hiçbir SNK üretim sürecinde Argus DSN'i yok (entegrasyon oturumunun bildirdiği, bu repodan doğrulanmadı; VERIFICATION.md "SNK integration") |
| **P3** inceleme, etki, ajan | Sürüyor. **Geçiyor:** otomatik regresyon tespiti (D1), etki analizi (D2), düzeltme doğrulaması (D5) — `crates/e2e/tests/insight.rs`, ADR 0007; yalnız API + MCP. Ajan kök neden hipotezleri (D3): bütçeli triage ajanı sahte sağlayıcıyla geçiyor — `crates/e2e/tests/triage.rs`, ADR 0008; **gerçek sağlayıcı API'sine karşı denenmedi (anahtar yok)**. İnceleme öncelikli panel (D4) başlanmadı. Salt-okunur kanıt paketi (`get_investigation_bundle`) hazır |
| **P4** ClickHouse, mobil Rust core, fix runner, hosted auth | Mobil Rust core (ADR 0009, varsayılan kapalı) ve fix runner (ADR 0010) **uygulandı** (backlog B2, B3). ClickHouse ve hosted auth kapsam dışı. Sağlamlaştırma listesi G1–G19: `docs/scope/p4-saglamlastirma-kapsam.md` |

## RFC §23 test matrisi
| Test | Durum | Kanıt |
|---|---|---|
| P0-A HTTP ingest + artifact upload + worker restart | Geçiyor | `p0a::js_event_before_artifact_then_reprocess`, `worker_crash_after_claim_…` |
| Server commit sonrası ACK kaybı | Geçiyor — sunucu testi + **cihazda** (Android emülatör, yanıtı düşüren proxy): aynı event kimlikleri tekrar gönderiliyor, sunucu `duplicate` diyor, tek occurrence, ACK ulaşınca tekrar gönderim yok | `p0a::ack_loss_retry_creates_one_occurrence`, `scripts/android-ack-loss-test.sh` |
| Missing/wrong map → açık durum, yanlış satır yok | Geçiyor | `p0a::js_event_…`, `wrong_or_missing_dsym_never_yields_source_lines`, R8 `invalid_artifact` |
| Worker claim sonrası crash | Geçiyor | `p0a::worker_crash_after_claim_is_recovered_without_double_effects`, `poison_job_…` |
| Android Java/Kotlin crash, R8 açık | **Geçiyor**: emülatör API 34 ve API 29, fiziksel cihaz API 31 (General Mobile G510, `b8cad8e`): handler termination'ı koruyor, gerçek R8 8.12 mapping (v2.2, 24 MB) ile class/method/line + cause; çıktı **Google `retrace` ile satır satır aynı** | `scripts/android-crash-matrix.sh` |
| Android handler + exit-info aynı crash | **Emülatörde geçiyor**: 3 Java crash + force-stop'lar + exit kayıtları → fazladan issue yok | aynı betik, `p0a::exit_info_…` |
| OS kill / force-stop / OOM crash sayılmaz | Sunucu sınıflandırması geçiyor | aynı test (`LOW_MEMORY` → observation) |
| Android native signal (API 31+ tombstone) | **Geçiyor** (emülatör API 34, fiziksel cihaz API 31): gerçek OS tombstone'u ayrıştırılıyor; **uygulamanın kendi `.so`'sundaki crash ELF sembolleriyle** `crashlab.cpp` satırlarına çözülüyor, sonuç NDK `llvm-symbolizer` ile aynı. API <31'de tombstone yok (tasarım) | `scripts/android-crash-matrix.sh` |
| Tenant A token → B verisi | Geçiyor | `product::tenant_isolation_holds_at_api_and_database_level` |
| Nested PII, URL path/query, exception message | Geçiyor (DB'de) | `product::hostile_and_malformed_input_…`, `domain::scrub::tests` |
| Parser bomb / büyük map / aşırı JSON | Kısmen: gzip bomb, derin JSON, batch/istek limitleri geçiyor. Upload doğrulaması ayrı, süre limitli child process'te (canlı sunucuda elle doğrulandı); **bellek rlimit'i ve otomatik bomb testi yok** | aynı test |
| Subject delete + geç offline upload | Geçiyor | `product::subject_deletion_removes_data_and_blocks_late_uploads` |
| tRPC/BullMQ/Next/Node fatal semantiği | **Gerçek kütüphanelerle geçiyor**: Next SSR/RSC/route/action, tRPC (HTTP batch dahil; G9: 256 eşzamanlı batch'te her hata kendi çağrısına ve kullanıcısına, backend nedenine bağlı — aynı prosedür aynı batch'te birden çok kez başarısızsa o çağrıların kümesine, çıkarım olarak; `classify` ile sınıflandırma), BullMQ attempt'leri, Node uncaught (exit 1 korunuyor, sonraki açılışta drain) | `scripts/p1-real-e2e.sh`, `examples/next-trpc`, `scripts/trpc-load-e2e.sh` |
| Browser uncaught / rejection / React boundary | **Gerçek Chrome'da geçiyor** (deploy edilen build'in kendi map'iyle doğru TS satırı). Reload/storage-denied/beacon yalnız SDK testlerinde (happy-dom) | `scripts/p1-real-e2e.sh`, `packages/sdk-browser/test` |
| Offline crash → relaunch ×2 → online | **Simülatörde elle geçti**: sunucu kapalıyken crash + iki açılış, sunucu gelince tek occurrence, sonraki açılışta tekrar gönderim yok. ACK kaybı iOS'ta denenmedi; Android emülatörde geçiyor (yukarıdaki satır) | elle koşu, 2026-11-12 |
| P0-B cihaz crash → restart → upload → symbolication | **iOS simülatörde geçiyor**: native crash → yeniden açılış → ACK → worker → `CrashLabModule.swift:14` (dSYM), inline frame'ler dahil. **Android**: emülatör (API 34, 29) ve fiziksel G510'da aynı zincir (`scripts/android-crash-matrix.sh`). Fiziksel iPhone yok | `scripts/ios-crash-matrix.sh`, `scripts/android-crash-matrix.sh` |
| Hermes unhandled rejection | **Gerçek Hermes'te geçiyor** (tracker çalışıyor, `App.tsx` satırı Hermes bytecode offset'inden çözülüyor). Late-handled yalnız fake'lerle | aynı betik, `packages/sdk-react-native/test` |
| Pre-JS iOS crash + normal JS sonrası crash, logout | **Simülatörde geçiyor**: JS'ten önceki crash session'sız ama build kimliğiyle gelir; operation içindeki crash `user-1` + operation_id taşır, raporu gönderen açılış logout edip `user-2` olsa da. Torn-write yalnız saf mantık testinde | aynı betik |
| Aynı release, farklı OTA / rollback | **iOS simülatör ve Android emülatörde geçiyor** (gerçek expo-updates, yerel güncelleme sunucusu): gömülü → OTA 1 → OTA 2 → rollback; aynı satır her bundle'da farklı yerde ve her event kendi map'iyle çözülüyor, rollback eski map'e dönüyor; OTA sırasında native crash doğru çözülüyor (Android: R8 mapping parent set'ten, iOS: dSYM UUID ile); dört bundle'ın hatası tek issue. **Gerçek EAS Update servisiyle de geçiyor** (Android emülatör: `eas update` ile iki güncelleme + `eas update:republish` ile rollback; EAS'in verdiği update id event'te) | `scripts/ota-test.sh android\|ios`, `scripts/eas-ota-test.sh` |
| Backup restore | **Geçiyor, iki mimaride** (taze GitHub VM'leri, amd64 + arm64): A makinesinin yedeği (aynı snapshot'tan dump + satır sayıları, blob'lar, yapılandırma) **ayrı bir makineye** geri yüklendi; satır sayıları yedeğinkine eşit, her artifact'ın blob'u var, A'daki olay çözülmüş hâliyle duruyor, geri gelen artifact set'i yeni olayı çözüyor, silinmiş kişinin olayları hâlâ reddediliyor, panele A'nın şifresiyle girildi. Boş EC2 makinesinde koşulmadı (aşağıda "G4") | `deploy/test/install-scenario.sh` 19–20, `docs/evidence/g4-install-2026-11-13/` |
| CH success + PG completion timeout | Uygulanamaz (ClickHouse yok) | — |
| İş akışı: istisnasız bozulan akış → tek issue + tek alarm; terk (zaman aşımı, geç sonuç); issue için öncesi / sonrası; %10 benimsenmede kademeli yayın (karar yok → eşzamanlı karşılaştırmayla karar); etki tabanlı gecikme regresyonu; düzelme / yeniden açılma / `superseded`; örnekleme ve kota etiketleri; kiracı yalıtımı (`perf_buckets` dahil); bellekte katlanan kova değişiklikleri iki worker, kapanış ve sert kapanışta tam (onarım dahil); günlük sıkıştırma kararları değiştirmez; SDK'nın operation işareti adımı sonuçtan ayırır; 0014, 0015–0017 uygulanmış veritabanına sonradan uygulanır | Geçiyor (ADR 0013). Sayılar tek makine ölçümü; triage aracı gerçek modelle denenmedi | `e2e flows::*` (16 test), `e2e migrate::*`, `domain::flow`, `domain::signal` (sabit tohumlu yanlış pozitif simülasyonu), `storage flows::evaluate::tests` |
| Alert: fırtınada tek mesaj, imza, retry/dead, yapılandırılmadan gönderim yok | Geçiyor | `product::alerts_fire_once_per_incident_signed_and_only_when_configured`, `worker::alert::tests` (SSRF adres listesi) |
| LLM quota / prompt injection | Bütçe dolunca yeni ücretli çağrı yapılmaz; olay içindeki talimat araç yetkisini genişletmez ve referanssız iddia saklanmaz (sahte sağlayıcıyla). MCP araçları salt-okunur, çıktılar "untrusted" uyarılı | `e2e triage::an_exhausted_budget_stops_the_call_and_says_why`, `triage::an_event_that_gives_orders_gets_no_tools_and_no_claims`, `mcp::tests` |
| Uzak MCP (`/mcp`, Streamable HTTP, ADR 0018): OAuth 2.1 akışı (keşif, DCR, giriş + onay, PKCE, refresh rotasyonu, eski refresh'in tekrar kullanımı bağlantıyı iptal eder), iki yaşam döngüsünde (initialize, 2026-07-28 discover) gerçek MCP istemcisiyle alınmış veride araç çağrıları, başlıkta read anahtarı, iptal (API, RFC 7009), audit satırları, id alan araçlarda kiracı ve proje yalıtımı, token hedefi (`/api/v1`'de reddedilir), retler (yanlış anahtar türleri, Origin, Host, gövde boyutu, URL'de kimlik bilgisi, hız sınırı, GET 405, yönlendirme / PKCE / kodun tekrar kullanımı / CSRF / çapraz kökenli form). 2026-11-13 güvenlik incelemesinin düzeltmeleri: tarayıcının gönderdiği biçimde (`Origin: null` + `Sec-Fetch-Site: same-origin`) formlar çalışır; anonim trafik (vekil arkasında ortak adres) giriş, kayıt ve refresh'i kimse için kilitleyemez; oturum açılmadan hata yönlendirmesi yok (açık yönlendirme); başka projenin URL'siyle iptal hiçbir şeye dokunmaz; şema sahibi süper kullanıcı değilken de token çözülür | Yerel sunucuya karşı geçiyor. **Gerçek claude.ai ve Claude Code istemcileriyle henüz denenmedi**, gerçek tarayıcı onay sayfasını hiç açmadı (dağıtım yok); CIMD desteklenmiyor | `e2e remote_mcp::*` (10 test), `mcp::tests` (22 araç, hepsi salt-okunur), `server mcp::oauth::tests`, `mcp::page::tests`, `ratelimit::tests` |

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

## Sürüm izleme kanıtı: her release Argus'un hatalarını gerçekten aldığını kanıtlıyor (2026-11-15)

ADR 0038, migration 0031, `docs/protocol/release-monitoring-v1.md`, VERIFICATION RELEASE-MONITORING, RELEASE-PROOF, PIPELINE-SPLIT,
DASH-MONITORING-NOISE, kanıt `docs/evidence/release-monitoring-2026-11-14/`. Sahibin isteği: "kurduk ama hataları alamıyormuşuz"
bir daha olmasın.

**Yapıldı.** Worker her canlı release × uygulama için sürekli bir kontrol yürütüyor ve durumu, geçiş zamanlarıyla saklıyor:
`proven` / `partly` / `not_proven` / `no_traffic` — varsayılan hiçbir zaman "tamam" değil, bilinmeyen parça kanıt sayılmıyor. Yedi
parça: o release'in olayları geliyor; SDK kendini sağlıklı bildiriyor; tam o build'in sembolleri yüklü ve gerçek bir frame'i çözdü;
tarayıcı / mobil → backend trace bağı görüldü (yalnız iki taraf da varsa); beklenen olay türleri (aynı uygulamanın önceki
release'inin gönderdiklerinden, sabit liste yok; ADR 0030'un iki aşamalı kapısıyla); izin / ayar her şeyi susturmuyor (SDK kapalı,
izin yok, örnekleme 0); son kanarya sonucu. Kanıtlanmayan her parça için ne eksik, ne zamandan beri, ne yapılmalı — düz cümleyle.
Kanarya: CI `POST …/canaries` ile kısa ömürlü bir token kaydediyor; uygulamanın gerçek build'i token'ı taşıyan bir hata atıyor;
sunucu hatayı yalnız o projenin, o release'in kayıtlı ve süresi dolmamış token'ıyla kanarya sayıyor (rastgele / kopyalanmış token
gerçek hatayı asla gizlemiyor; kanarya başına en çok 10 olay) ve platformun kanarya issue'suna koyuyor; uyarı, triage, öncelik,
release sağlığı / trafik, akışlar, taşkın sınırları, kota, örnekleme ve bütçe dışında (her biri testli). Alarm: release N dakikadır
trafik alıyor ama kanıtlanmadıysa yeni tetik `monitoring_unproven` (release × uygulama başına bir kez, taşkın sınırıyla),
`GET …/alarms` ve `argus alarms`. Etkin yoklama: `argus-build verify --release <r>` kanaryayı kaydedip uygulamanın gerçek build'inden
(sunucu bundle'ındaki kontrol rotası, web bundle'ı headless Chrome'da) attırıyor, varışı, kanarya issue'sunu, release'i ve
sembolize edilmiş üst frame'i (işaret satırı) kontrol ediyor, sonunda sunucunun izleme durumunu okuyor; iOS / Android'de kayıtlı
build'in release'i, build'e gömülü DSN ve sunucunun bu build'in sembolleriyle çözdüğü bilinen bir frame (`resolve-check`; native
dSYM / ELF / R8 "kapsamda değil" diyor); eksik parça adıyla exit 1. Next.js'siz Node servisi için `@getargus/node` `handleVerifyRequest(req, res)` (tek satır; `ARGUS_VERIFY=1` ve SDK açık değilse hiçbir şey yapmıyor) ve `--check-path`. Eski kanarya / kontrol satırları saklama işinde siliniyor (kanarya süresi bittikten 30 gün sonra, kontrol 14 gün değerlendirilmeyince; her uygulamanın en yeni release'i taban olarak kalıyor). GitHub Actions ve EAS örnekleri `docs/setup.md`'de. Bölünmüş
kurulumda (özel dashboard) CI Access girişini geçemediği için bu yollar `ARGUS_INGEST_PIPELINE=on` ile (eski adı
`ARGUS_INGEST_UPLOADS`) ingest adında açılıyor; tek sır upload anahtarı (sembol yüklemesi, kanarya, izleme okuması, resolve-check,
fix-attempt raporu, yeniden üretme koşucusunun üç çağrısı — `argus repro run`; başka hiçbir şeye erişmiyor; CLI upload anahtarıyla DSN'in host'unu kullanıyor). MCP `get_release_monitoring`. Panel: release sayfası, Veri girişi, yöneticiler
için Today satırı, Alerts'te yeni tetik.

Ölçüm: `e2e release_monitoring.rs` 13/13 (2026-11-15 §3a ile 17/17; her "kanıtlanmadı" nedeni: olay yok, SDK kapalı / izin yok, sembol yok, yanlış build id,
trace bağı yok, kanarya hiç gelmiyor; kanıtlanmış durum; beklenen tür kapıdan sonra eksik; trace bağı kanıtlandı; saklama; kanaryanın dışarıda kaldığı her yer); `alert_triggers.rs` (rebase'den
sonra 0032 `monitoring_unproven`'ı tetik listesinden düşürüyordu — 0034 düzeltti); gerçek koşu `scripts/release-proof-real-e2e.sh`
PASS (gerçek Next build, Chrome, sunucu + worker; bölünmüş kurulum gerçek Caddy ile); `split_caddy_test.sh` 544/544; panel 29 test,
gerçek tarayıcı 258/258. Gerçek koşu dört hata buldu, hepsi düzeltildi (yanlış release'le gelen kanarya "hiç gelmedi" deniyordu, web
kanaryasının sunucu tarafı sıradan issue oluyordu, web varışı gruplanmadan okunuyordu, betik hataları).

**İlk gerçek kurulumda bulunan hata, düzeltildi (2026-11-15, ADR 0038 §3a).** SNK'de (release `10b8537a…`, node ve web, tüm
olaylar `dev-server`) izleme cevabı platform başına iki satır veriyordu: kanıtlanmış `dev-server` satırı ve ortamı boş bir satır
("build yükleneli 21 dakika oldu, hiç olay gelmedi", `not_proven`). Neden: build yüklemesi ve ortamsız kayıtlı kanarya ilk
değerlendirmede ortamsız bir satır yaratıyordu; olaylar gelince build ve kanarya `dev-server`'a katılıyordu ama saklanan ortamsız
satır her koşuda kendi başına geri geliyordu (`monitoring::live_apps`). 20 dakika sonra yeniden koşan `argus-build verify --release`
0.8.0 o satırı okuyup exit 1 veriyordu. Alarm çalmıyordu (alarm trafik istiyor, o satırın trafiği yoktu). Model: ortamı bilmeyen
olgular (build, ortamsız kanarya, hiç olay saymamış ortamsız kontrol) release × platformun ortamlı ya da olaylı uygulamalarına
katılıyor; yalnız hiçbiri yokken ortamsız bir yer tutucu olarak duruyor (dürüst durum aynı: hiçbir yerden bir şey gelmezse
`not_proven` ve aynı mesaj; trafik olmadığı için alarm yok). Ortamlı uygulama varken yer tutucu değerlendirilmiyor, listelenmiyor,
alarm vermiyor, satırı siliniyor (değerlendirmede ve saatlik saklama işinde; migration gerekmedi, üretimdeki satırlar okumada hemen
gizleniyor ve ilk değerlendirmede siliniyor). Kanarya varışı ortamı söylüyor; aynı release'in iki ortamı ayrı ayrı yargılanıyor
(dev'den gelen kanarya prod'u kanıtlamıyor: prod'da kanarya parçası `unknown`). Değişmemiş 0.8.0 yoklaması artık ortamlı satırı
okuyor ve `pass` diyor. SDK değişmedi (yeni `argus-build` gerekmiyor). Ölçüm: `e2e release_monitoring.rs` 17/17 (dört yeni test:
üretim sırası saatler 21 ve 41 dakika ileri alınarak, hiçbir yerden gelmeyen dürüst durum, iki ortam, eski sunucunun yazdığı yer
tutucu satırlar). Sunucuya kurulmadı.

**Üretimde bulunan ikinci hata, düzeltildi (2026-11-15, ADR 0038 §10, migration 0036).** SNK'nin dağıtım hattı web imajını
içerik başına bir kez build ediyor ve web uygulamasına dokunmayan sonraki commit için aynı imajı dağıtıyor; release adı dağıtım
commit'i (çalışma anında veriliyor), artifact set id'si (`next-<id>` / `next-<id>-node`) build anında sabit. Release B
(`bc2425dc…`), sembolleri release A (`52cd7489…`) build edilirken yüklenmiş build'i çalıştırıyordu. Sembolizasyon çalışıyordu
(kanaryanın frame'leri kaynak satırına çözüldü) ama `symbols` parçası `missing` diyordu ("bu id altında yüklenen semboller
`52cd7489…` release'ine ait, `bc2425dc…`'ye değil") ve `argus-build verify --release B` node ve web için FAIL veriyordu: web
uygulamasını değiştirmeyen her dağıtım kanıtı kırmızıya çeviriyordu. Neden: `crates/server/src/monitoring/check.rs` `symbols`,
olayların adını verdiği set'in `artifact_sets.release`'i kontrol edilen release'ten farklıysa, çözüp çözmediğine bakmadan
eksik sayıyordu. Kural: build'in kimliği olayların adını verdiği artifact set id'si, release etiketi değil; bir build birden çok
release'e hizmet edebilir (imajın yeniden kullanımı, aynı build'e sahip eski commit'e geri dönüş, staging'den production'a başka
adla terfi). Kanıtlanan: olayların adını verdiği set bu projede var, hazır, tahliye edilmemiş ve bu release'in bir hatasını
gerçekten çözdü. Set'in yüklendiği release kanıt olarak gösteriliyor ("bu release `X` build'ini çalıştırıyor, sembolleri ilk
kez `A` release'i için yüklendi"; `evidence.same_build_as`), uyuşmazlık sayılmıyor. Hâlâ eksik (her biri testli): release bu
platform için kendi build'ini yükledi ama hataları başka release'in set'ini adlandırıyor (yanlış build id); set başka platformun;
set bu projede yok (başka proje ya da kiracının aynı id'li set'i asla sayılmıyor); yükleme bitmemiş, geçersiz ya da kota
tarafından tahliye edilmiş (daha önce çözmüş olsa bile). Mevcut "yanlış build id" testinin ilk durumu tam da imaj yeniden
kullanımıydı (release 2, release 1'in set'ini adlandırıyor, hiçbir şey yüklemiyor): artık release 2'nin kendi build'ini de
yüklüyor — gerçekten yanlış olan durum. Saklama: artifact kotası "olayı olmayan release'lerin build'lerini" önce siliyordu, set'in
yüklendiği release'e göre — B'nin hâlâ çalıştırdığı build, eski A'nın build'i diye silinebilirdi. Artık son
`protect_active_days` içinde herhangi bir release'in hatası adını verdiyse set kullanımda (`artifact_sets.last_named_at`, worker
hatayı gruplarken, set başına en çok saatte bir) ve aktif release'lerin build'leri gibi en son gidiyor. Release'e göre anahtarlanan
başka yerler incelendi: resolve-check ve çözücü yalnız set id'siyle; teşhis `symbolication` kontrolleri olayın release'i ve set'le;
panel sunucunun parçalarını gösteriyor (kanıtlanmış listede artık parçanın cümlesi de görünüyor); MCP saklanan kontrolü döndürüyor.
Commit verisi (şüpheli commit) bilerek release'e göre ("bir release adı bir commit") — B'nin commit verisi ancak hattı B için
`argus-build commits` koşarsa var; değiştirilmedi. SDK değişmedi: yayımlanmış 0.8.1 `argus-build verify --release B` düzeltilmiş
sunucuya karşı PASS, gerçek hatalarda FAIL `symbols of this exact build exist and resolve: missing since …` diyor. Ölçüm:
`check.rs` birim testi, `e2e release_monitoring.rs` 20/20 (üç yeni / değişen test: üretim sırası, yanlış build id ×3, tahliye /
bitmemiş / başka proje ve kiracı), `e2e artifact_quota.rs` 2/2 (yeni: hâlâ kullanılan build en son gidiyor, başka kiracının set'i
işaretlenmiyor), panel testi. Sunucuya kurulmadı.

**Kapanmadı, kalan:** gerçek GitHub Actions / EAS koşusu ve gerçek mobil build yok; native semboller resolve-check'te yok; hiçbir
şey göndermeyen ve hiçbir şey yüklemeyen release sunucuya görünmez (yalnız CI yoklaması yakalar); `/` içeren release adı ingest
adındaki tek parçalı eşleşmeden geçmiyor. Sahibin kararları: bölünmüş kurulumda `ARGUS_INGEST_PIPELINE` varsayılan kapalı (bir kez
açılmalı); read anahtarı da kanarya kaydedebiliyor (sınırlı: ≤ 1 saat, ≤ 50 canlı, ≤ 10 olay); kanarya issue'su varsayılan
listede işaretli görünüyor; `ARGUS_VERIFY=1` açıkken herkes test hatası attırabilir (belge: staging ya da tek örnek);
build-tools boyut bütçesi 500 / 1800 → 560 / 2000 KiB (index CLI'yi yeniden dışa aktarıyor; kaldırılırsa küçülür); 30 günden uzun canlı kalan release kanaryasını kanıt olarak kaybediyor (`partly`, alarm yok) — saklama süresi sahibin kararı. `@getargus/node` 112 405 / 112 640 bayt: bir sonraki ekleme bütçe kararı isteyecek.

## İlk gerçek yerel mobil mağaza build'inin bulguları (2026-11-15)

SaatineKadar mobil: Expo SDK 57 / React Native 0.86, Hermes, Android, Gradle ile yerel build (EAS yok), SDK 0.8.0. Bulgular SDK
0.8.1'de düzeltildi (2026-11-15'te kesildi, `c6eb522`; yayınlanmadı); uygulamada ve cihazda yeniden koşulmadı. VERIFICATION
MOBILE-STORE-BUILD (tablo "First local mobile store build"), ADR 0038 §9, ADR 0042, ADR 0020, değişiklik kayıtları
`build-tools-hermes-dsn-string-table`, `react-native-updates-disabled-embedded`, `react-native-trace-propagation-capability`,
`build-tools-proof-trace-link-not-applicable`, `react-native-input-kind-wrapper`, `react-native-fatal-in-memory-queue`,
`core-diagnostics-fatal-error-not-kept`.

1. **Build'deki DSN yanlış okunuyordu.** `argus-build verify --release … --platform android` doğru DSN için "the build sends to
   `…@argus-in.saatinekadar.com.android.voicemail.permission.WRITE`" dedi. Neden (`release-proof.ts` `dsnsInBundle`): Hermes
   bytecode'unda dizgiler ayırıcısız arka arkaya duruyor ve Hermes bir dizgiyi, başı başka birinin sonuyla aynıysa o baytlara
   bindiriyor (`…com` ile `com.android.voicemail.permission.WRITE`); ham baytları açgözlü regex'le taramak sınırı göremez. Düzeltme:
   `packages/build-tools/src/hermes.ts` HBC string tablosunu okuyor (bytecode 96 ve 98; fonksiyon başlığı boyutu sürüme göre
   değişiyor, tahmin edilmiyor: string türü bölümünün sayıları başlıkla tutmalı, her girdi depolama içinde olmalı); tablo
   okunamazsa eski tarama, beklenen DSN uzun bir dizinin başındaysa notla geçiyor; düz metin bundle'da DSN host'ta bitiyor; bir
   host'un öneki olan host başka host. iOS `main.jsbundle` aynı yoldan. Test: gerçek `hermesc` ile derlenmiş fixture'lar
   (`fixtures/hermes/dsn-packed.v98.hbc`, `.v96.hbc`; gerçek şekil: ham baytlarda DSN izin dizgisine taşıyor).
2. **expo-updates kapalıyken semboller kullanılmıyordu.** Yalnız mağaza build'i çıkaran, expo-updates kurulu ama updates URL'i
   olmayan uygulamada `Updates.isEnabled` false ve DisabledUpdatesController `isEmbeddedLaunch: false` diyor; gömülü bundle
   çalışıyor. `identity.ts` `isOtaLaunch` bunu OTA saydı, `resolveArtifactSetId` `missing_ota` döndü: olaylarda artifact set id
   yoktu ("bu release'in hataları hangi build'den geldiğini söylemiyor"). Düzeltme: OTA = güncellemeler açık + gömülü olmayan
   açılış + update id; kapalıyken native build'in id'si kullanılıyor ve `app.is_embedded: true` (0.8.0 `false` yazıyordu); gerçek
   OTA aynı (native id asla). Sağlıkta `updates_launch` (`absent` / `disabled` / `embedded` / `ota`). Expo paketinde ve native kodda
   ayrı bir kopyası yok. Test: `identity.test.ts` dört durum + init.
3. **Trace yaymayan uygulamada trace bağı FAIL.** SNK mobil `tracePropagationTargets: []` kullanıyor; istekleri kendi span'i
   (`trace_propagated: false`), o istekten doğan hata o trace id'yi taşıyor; proje genelindeki kanıt "N hata, hiçbiri sunucu
   trace'ine katılmadı" diye `missing` verdi. Sunucu tarafı (her SDK sürümüyle çalışır, önce dağıtılabilir): `trace_links`
   platform başına kanıt (`by_platform`: yayılmamış istekten doğan hatalar ayrı, istekler `trace_propagated`'a göre sayılıyor);
   mobil uygulamada yayılım kanıtı (traceparent göndermiş istek ya da backend'in sürdürdüğü hata) varsa eskisi gibi yargılanıyor
   ve birleşmeyen istek yine `missing`; yoksa SDK `trace_propagation: off` diyorsa `not_applicable`, demiyorsa `unknown`, asla
   `missing`; tarayıcı değişmedi; `GET …/diagnose?platform=ios|android` aynı kuralla (`unknown`). SDK: `trace_propagation`
   (`targets` / `off`). Probe: `not_applicable` trace bağı nedeniyle gösteriliyor, mobilde `unknown` trace bağı `--strict`'i
   düşürmüyor. Test: `monitoring::check` birim testi, `e2e release_monitoring.rs`
   `an_app_that_does_not_propagate_traces_has_no_link_to_prove` (gerçek ingest, worker, SQL), `network.test.ts`,
   `release-proof.test.ts`.
4. **(a) Sarmalayıcı arkasındaki e-posta alanı `text`.** `...rest` ile `keyboardType="email-address"` geçen alan `text`
   kaydediliyordu: tür yalnız `TextInput` fiber'ından okunuyordu. Artık alanın tüm fiber'larından (native görünümden bir üstteki
   native görünüme kadar: sarmalayıcı, `TextInput`, `InternalTextInput`), gizli olan kazanıyor (gizli alan asla uzunluk sınıfı
   almıyor). Gerçek fiber şekli cihazda görülmedi; test prop'un hangi fiber'da durduğundan bağımsız. **(b) `persist: false` ile
   ölümcül JS hatası kayboluyordu.** Bellek kuyruğunda yazma hemen bitiyor, önceki işleyici hemen çağrılıp çalışma zamanı
   kapanıyordu. Native modüle senkron devir yapılmadı: Rust çekirdeği (`rustCore`) olmadan native modülde JS olayı için depo yok
   ve eklemek native değişiklik (küçük ve güvenli değil); native kuyruk varsa zaten `persist`'ten bağımsız kullanılıyor. Yapılan:
   kuyruk kalıcı değilse aynı `fatalPersistTimeoutMs` sınırında (300 ms) gönderim deneniyor, önceki işleyici istek bitince ya da
   sınırda çağrılıyor; istek yetişmezse hata yine kaybolur — sağlıkta `fatal_delivery: best_effort` (kalıcıda `next_start`),
   `getDiagnostics()` / `argus-build doctor` sorun kodu `fatal_error_not_kept`, README açıkça söylüyor. Test: `errors.test.ts`.

**Kapanmadı, kalan:** düzeltmeler SNK'nin build'inde ve cihazda yeniden koşulmadı; 0.8.0 SDK'lı uygulama trace bağında `unknown`
kalır (0.8.1 SDK ile `not_applicable`; 0.8.1 kesildi, yayınlanmadı); 4b'nin cihazda 300 ms içinde gidip gitmediği ölçülmedi; tarayıcı ve platformsuz teşhis
proje genelindeki kanıtla yargılanıyor (değişmedi). Sunucuya kurulmadı.

## Gürültü ve bütçe: maliyet ve uyarı yorgunluğu (2026-11-15)

ADR 0041, migration 0034, `docs/protocol/noise-controls-v1.md`, `docs/protocol/noise-view-v1.md`, VERIFICATION NOISE-CONTROLS,
NOISE-VIEW, DASH-MONITORING-NOISE, kanıt `docs/evidence/noise-budget-2026-11-15/`.

**Yapıldı.** Kontroller (her yazma önceki değeri ve tek çağrılık geri almayı döndürüyor, ayar geçmişinde ve audit'te): issue'yu
sessize alma (bir tarihe, tekrar gelene kadar, N kişi daha etkilenene kadar; her zaman bir sonu var) — sessizdeki issue her olayı
saklıyor ve release sağlığında, kişilerde, öncelikte sayılıyor, yalnız uyarı göndermiyor ve varsayılan listeden çıkıyor; issue
başına sunucu örneklemesi (saatte ilk N tam, gerisi sayılıyor; occurrence, kişi ve release sayıları tam kalıyor, kanıt sınırında
`server_issue_sampled`; yeni / geri dönen hata asla örneklenmiyor); kural başına özet ve sessiz saatler (kuralın saat diliminde,
gece yarısı ve yaz saati testli); proje olay bütçesi (gün / ay): %80'den SDK'nın düşük sınıfı, %100'de tüm zaman çizelgesi düşüyor,
hata, çökme, oturum, check-in, SDK sağlığı ve sonuç sinyalleri hiç düşmüyor, düşenler `budget` diye sayılıyor. Triage: otomatik
koşu issue grubu (v2 ardılları dahil) başına bir kez, benzersiz indeksle garantili; elle tekrar koşu `manual` etiketli; model proje
ayarı, fiyatı olmayan model reddediliyor; `claude-opus-5-5` + 150 USD tavan kabul ediliyor ve uygulanıyor. Fiyat tablosu
2026-11-14'te platform.claude.com fiyat listesiyle karşılaştırıldı: dört model doğruydu (claude-haiku-5-5 gerçekten 0,10 / 0,50 USD
— "şüpheli düşük" fiyat doğru); eklendi: claude-opus-5, claude-fable-5-2 / 5-1 / 5, 1 saatlik cache yazımı, hızlı mod, ABD içi
çıkarım 1,1×. "Gürültü ve bütçe" sayfası (API + MCP `get_noise_budget` + panel): gün başına tür / uygulama / release olayları ve
sınırlar, nerede ne düştü / örneklendi (SDK, ingest, taşkın, sunucu örneklemesi, bütçe), depolama, triage harcaması, kural başına
günlük uyarılar ve 24 saat içinde ilgilenilen / görmezden gelinen, en gürültülü issue'lar ve kurallar; dokuz veriye dayalı öneri
("issue #12 olayların %41'ini 2 kişiden üretti: örnekle"), her biri tek tıkla uygulanıyor ve geri alınıyor, aynı kanıtla tekrar
çıkmıyor.

Ölçüm: `e2e noise_controls.rs` 8/8, `noise_view.rs` 3/3; panel 51 test, gerçek tarayıcı 90/90. Bulunup düzeltilen: Veri girişi'nde
"Save limits" olay bütçesini sessizce kapatıyordu.

**Kapanmadı, kalan:** bütçe sunucu süreci başına (çok süreçte ≈ 10 sn aşabilir); örnekleme sembolizasyondan sonra (depolamayı
kurtarıyor, sembolizasyonu değil); örneklenen issue'nun flag / nedensellik analizi yalnız tutulan olayları görüyor; sessizdeki
monitor / bağımlılık issue'sunun kurtarma mesajı yine gidiyor; acil önceliğin sessiz saatleri delmesi uçtan uca testli değil; altı
öneri gerçek sunucuda tarayıcıda denenmedi (eşiğe ulaşılmadı). Sahibin kararları: eşikler sabit; "ilgilenildi" = 24 saat içinde
onay / çözüm / düzeltme denemesi (sessize alma sayılmıyor); bütçe oturumları koruyor; `regression` tetiği yalnız hiç triage
edilmemiş grupta koşu başlatıyor.

## Sonuç beklentileri: istisnasız bozulan iş — ödeme → sipariş → worker (2026-11-15)

ADR 0039, migration 0032 / 0033, wire-v1 "Outcomes", VERIFICATION OUTCOME-MATRIX, kanıt `docs/evidence/outcome-matrix-2026-11-15/`.
Sahibin isteği: "ödeme → sipariş → worker: sonucu kontrol et; istisna atmadan bozulan işleri yakalar; doğru sonuç kuralları tanımlı olmalı".

**Yapıldı.** Tek model, iki kaynak: uygulama kodunda `@getargus/node` `defineOutcome(ad, { within, states, critical })` →
`.expect(anahtar, değerler)` (bir şey olduğunda, commit'ten sonra) ve `.fulfil(anahtar, değerler, durum)` (sonuç kalıcı olarak
yazıldığında; "iş tamamlandı" değil); ya da panel / API'de mevcut olaylar üzerine kural (`PUT …/outcomes/{ad}`: tetikleyici ve
karşılayan eşleyici, anahtar özniteliği, süre, karşılaştırılan öznitelikler, izinli durumlar) — uygulamada kod değişikliği yok. İkisi
aynı örneğe (ad × ortam × anahtar özeti) gider; örnek başına tek karar: `met`, `late`, `unmet`, `wrong`, `unknown`. Sıra dışı varış
(karşılama önce gelir, bekler), tekrar teslim (sayılır, ikinci karar yok), geç varış (`unmet` → `late`, sayaçlar taşınır). Kayıp
telemetri `unknown`, asla `unmet`: karşılayan tarafın SDK'larının sağlık raporundaki düşmeler, kuralın olayları için kota / örnekleme;
karar son tarihten sonra bekleme süresi (varsayılan 360 s: SDK'nın 5 dakikalık sağlık aralığı + 1 dk) dolunca veriliyor. `unmet`
için gerçekleşen yol düz dille: "worker çalıştı, tamamlandı, hiçbir şey yazmadı", "işin rotası hiçbir yerde çalışmadı: worker kapalı",
"rota başkaları için çalıştı: büyük olasılıkla kuyruğa hiç konmadı", "iş başarısız oldu". Kararlar birinci sınıf: beklenti × hata
türü × ortam başına tek issue (`OutcomeUnmet` / `OutcomeWrong`), her hata bir occurrence (kişiler, release, silme hataların gibi);
alarm `new_issue`, `regression` ve yeni tetik `outcome` (olay başına değil, olay dizisinin ilk hatası; taşkın sınırları geçerli);
öncelik kritik akış gibi (kritik beklenti 5 kişide karşılanmadı → urgent); release sağlığı `outcome_unmet` sinyali (ADR 0013 motoru,
ADR 0030 kapısı; release `regressed`, karar aynı issue'ya bağlanıyor); düzeltme doğrulaması yalnız düzeltmeden sonra yeterli
karşılanmış örnekle (`max(30, ⌈3 ÷ oran⌉)`), `unknown` varsa bekletiliyor. Gizlilik: anahtar ve değerler ingest'te, temizleyiciden ve
depolamadan önce proje anahtarlı HMAC özetine çevriliyor; değerler karşılaştırılıyor, saklanmıyor; anahtar yalnız `showKey` ile
(temizlenmiş) metin. Panel: Outcomes sayfası (oranlar, release başına, son tarihe göre en yavaşlar, yol cümlesiyle hatalar) ve
issue ekranında Outcome paneli; MCP `list_outcomes`, `get_outcome` (25 araç).

**Gerçek senaryolar (9 / 9 geçti):** gerçek Postgres, Redis, BullMQ ve yerel Argus (sunucu + worker) ile ödeme callback'i → sipariş
işi zinciri: sağlıklı (20 met); iş kuyruğa hiç konmadı (3 unmet, `never_enqueued_likely`); worker kapalı (4 unmet, `worker_silent`),
sonra açıldı (4 `late`); iş hiçbir şey yazmadan tamamlandı (3 unmet, `completed_without_fulfilment`); yanlış tutar (3 wrong,
`amount`); çift callback (5 met, 5 tekrar); karşılama önce geldi (5 met); karşılayan tarafta telemetri kaybı (4 `unknown`, 0
unmet); 1 000'lik patlama (1 000 met, son callback'ten 2.1 s sonra hepsi karara bağlı).

**Ölçüldü** (patlama, Apple M2, debug build): beklenti başına ≈ 5.8 ms iş süresi (2 olay × 2.9 ms, veritabanı gidiş-dönüşleri
dahil), Argus worker'ının CPU'su tüm senaryoda 1.52 s (API ve worker span'leri dahil, beklenti başına ≤ 1.5 ms); depolama beklenti
başına 544 B örnek satırı (indeksleriyle 909 B) + iki olayın 1 908 B yükü (zaman çizelgesi saklama süresince). SDK boyutu:
`@getargus/node` 111 041 B tarball (bütçe 110 KiB'a çıkarıldı, gerekçe `docs/releases/sizes.md`), çekirdek +105 B, tarayıcı paketi
+25 B gzip (bütçe içinde).

**Kapanmadı:** karar gecikmesi son tarih + 6 dk (kayıp telemetriyi bozuk saymamanın bedeli; worker başına ayar); karardan sonra gelen
düşme raporu `unmet`'i `unknown`'a çevirmiyor; outbox üzerinden yeni trace başlatan zincirde yol "büyük olasılıkla kuyruğa konmadı"
diyebilir; release ataması bekleyen tarafın release'i; triage ajanı yeni araçları kullanmıyor; gerçek SNK trafiği ve staging koşulmadı;
SNK'ye `expect` / `fulfil` yerleştirmek SNK entegrasyon işinin (yerler: rapordaki tablo).

## Öncelik: hangi hata en önemli, neden — tek cümleyle (2026-11-14)

ADR 0037, migration 0030, `docs/protocol/priority-v1.md`, VERIFICATION PRIORITY, kanıt `docs/evidence/priority-dashboard-2026-11-14/`.
Sahibin (geliştirici değil, SNK'yi işletiyor) panelde kullanıcı seçmeden hangi hataların önemli olduğunu ve her biri için ne
yapılacağını görmesi için.

**Yapıldı.** Her açık issue'nun `urgent / high / medium / low` önceliği, worker'da, verinin değiştiği yerde hesaplanıyor (olay issue'yu
kirli işaretliyor, proje başına debounce'lu `assess_priorities` işi; saatlik tarama; okumada hesap yok). Kural bir tablo, sürümlü
(`priority_rule` = 1): etkilenen kişi (subject; yoksa oturum; ikisi de yoksa — backend — olay sayısı, ama olay sayısı hiçbir zaman
"kişi" eşiği sayılmıyor), aktif kullanıcı payı, kritik akışın bitmeyen koşuları (5 kişi → urgent, ADR 0030'un 5 birim tabanı), çökme /
ANR (ilk kullanıcıdan high), son release'te yeni (5 etkilenen → high), düzeltmeden sonra geri dönme, beklenen hata (warning → en fazla
medium), sessizlik (3 gün → en fazla medium, 7 gün → low), onaylanmış artış bir seviye yükseltiyor. Gerekçeler veri olarak
(`reasons: [{code, text, value}]`) ve tek cümle (`summary`: "30 users could not finish offer.submit (a critical flow) since release
web@3.1.0."). Kararlılık: eşiğin %60'ına kadar seviye korunuyor (4 → 5 → 4 → 5 kullanıcı ilk 5'ten sonra hep urgent, testli). Artış
ADR 0030'un iki aşamalı kapısından geçiyor (yeni kapı yok: `verdict_candidates`, tür `priority_growth`; 1e-6 altı hemen, yoksa 24
saat sonraki bağımsız veride bir kez, red 24 saat sessiz; e2e testli). Belirsizlik seviyeyi asla düşürmüyor: telemetri kaybında
"Impact may be larger than shown", kanıt sınırı ayrıca yazılıyor. API: liste varsayılanı öncelik sırası (`order=last_seen` duruyor),
süzgeçler (öncelik, son release'te yeni, geri döndü, akışı bozuyor, platform, şüpheli commit, triage sonucu, düzeltme denemesi yok),
`GET …/priorities` (bugün başlığı). MCP `search_issues` aynı alanlar ve süzgeçler ("önce neyi düzeltmeliyim": `priority=urgent,high`).
Panel: issue listesi günlük başlangıç sayfası (rozet + cümle, Today başlığı: son ziyaretten beri urgent olanlar, geri dönenler,
kararı olan release'ler, yöneticiye alarm), inceleme ekranında Priority ve sıralı "What to do next" (neden ve kanıt sınırı, şüpheli
değişiklik ve sahibi, devir belgesi indir, triage — sağlayıcı yoksa ne eksik —, düzeltme denemesini kaydet, düzeltme çıkınca Argus
neyi doğrulayacak). Uyarılar: kuralda `min_priority`, `priority` tetiği urgent'a yükselişi bir kez duyuruyor (akış sınırları
geçerli; kurulumdan sonraki ilk taramada bir günden eski issue duyurulmuyor).

**Ölçüldü** (12 000 issue'lu bulk proje, debug build): liste ilk sayfa p50 2.1 → 3.9 ms, 40. sayfa 2.0 → 3.7 ms, sıra
`issues_priority` indeksinden (0.12 ms); artış yanıtın büyümesinden (sayfa 19 → 48 KB, gerekçeler). 12 000 issue'nun hepsi olaylardan
38.9 s sonra öncelikliydi (22 koşu, en uzunu 3.8 s). Kayıtlı senaryolar: G13 regression ve outage urgent (outage'da "release'e özgü
değil"), healthy / low_traffic / kayıp senaryolarında açık hata issue'su yok; G6 çökmeleri high, tek kullanıcılı yakalanmış hatalar
low; full-stack izleyici kaçırması high; shop tohumu 2 urgent, 3 high, 1 medium, 1 low. Gerçek tarayıcı 208 / 208.

**Kapanmadı:** eşikler veriden çıkarsanmış yargı, öğrenilmiş değil (sahibin kararı, ADR 0037); bir değişikliğin işlemi okumadan önce
başlayıp sonra biterse saatlik taramayı bekleyebilir; backend hatası `withOperation` olmadan akış bozmuyor sayılıyor; flood'da
bekletilen hataların issue'su (dolayısıyla önceliği) yok; Argus'ta atama kavramı yok ("atanmamış" = düzeltme denemesi yok);
gerçek SNK trafiği, release build, ekran okuyucu koşulmadı.

## Devre dışı SDK cihaza hiçbir şey yazmıyor — DSN yok, `enabled: false`, izin esirgendi (2026-11-14)

SNK web entegrasyonunda bulundu: `@getargus/browser`'ın `init`'i, istemcinin açık olup olmadığına bakmadan önce
`indexedDB.open("argus-spool-default", 1)` çağırıyordu; DSN'siz her ziyaretçide hiçbir şey yazılmayan, gönderilmeyen
boş bir veritabanı oluşuyordu (amacı olmayan cihaz depolaması: KVKK / GDPR ve çerez politikası sorunu). Sınıfın tamamı
dört SDK'da tarandı; her bulgu, bu düzeltmeden önceki kodda kırılan bir testle kapandı (değişiklik kaydı
`sdk-inert-when-disabled-or-consent-withheld`; 0.7.0 kesiminde, yalnız `0.7.0-rc.1` adayında yayınlandı, kararlı olarak 0.8.0 ile çıktı):

| SDK | Bulunan ihlal (eski kod) | Test |
|---|---|---|
| browser | DSN'siz / `enabled: false`: IndexedDB `argus-spool-default` açılıyor. İzin esirgendi: kuyruk veritabanı, `sessionStorage` `argus.session.v1`, fetch / XHR / history yaması, 16 dinleyici türü (window 13, document 3), sağlık zamanlayıcısı | `sdk-browser/test/inert.test.ts`; gerçek Chromium: `scripts/next-matrix/inert-check.mjs` (VERIFICATION INERT-BROWSER) |
| react-native | Devre dışı: `argus-spool.db` ve `argus-recorder.db` açılıyor, native kuyruk talep ediliyor (JS'ten native yakalamayı başlatır), AppState dinleyicisi. İzin esirgendi: ErrorUtils, ret izleyicisi, ağ ve konsol yamaları, köprü (`install`, bağlam aynası, drain), iki zamanlayıcı | `sdk-react-native/test/inert.test.ts`, `consent.test.ts` |
| node | `spoolDir` ile devre dışı: dizin oluşuyor. İzin esirgendi: `uncaughtExceptionMonitor`, acil durum dizini, zamanlayıcı. `instrument*` devre dışı SDK için yama yapıyordu | `sdk-node/test/inert.test.ts` |
| core | İzin esirgenmiş `init`, önceki koşunun kuyruğunu **gönderiyordu**; esirgenmişken kaydedilen breadcrumb / mark izin geri verilince sonraki hatayla gidiyordu; bayrak zamanlayıcısı | `sdk-core/test/inert.test.ts` |
| expo (native) | Tasarım gereği: native yakalama uygulama açılışında, JS'ten ve `init`'ten önce başlar (kapatmak: config plugin `enabled: false`); izin esirgenmişken raporlar cihazda silinir | değişmedi (açık madde, aşağıda) |

Düzeltme: kuyruk, etkin bir istemcinin ilk teslimatında açılıyor (`FallbackSpool(() => open(), { discard })`);
toplayıcılar / kancalar `client.whenActive(...)` ile yalnız istemci etkin ve izin verilmişken kuruluyor, izin geri
alınınca ve `close()`'da kaldırılıyor (Hermes'in ret izleyicisi kapatılamaz: geri çağrıları etkisiz kalır). İzin
esirgenince tarayıcı kuyruk veritabanını açmadan siliyor ve iki `sessionStorage` anahtarını kaldırıyor; React Native
kendi `argus-spool.db`'sini açmadan siliyor, yalnız kararı native koda iletiyor. Devre dışı tarayıcı `init`'i eski
sürümün bıraktığı boş `argus-spool-*` veritabanını siliyor (`indexedDB.databases()` olan tarayıcıda). Node'un
`instrument*` fonksiyonları devre dışı `init`'ten sonra yama yapmıyor, öncesinde yaptıklarını o `init` kaldırıyor.
`argus-build doctor --app-url` sayfanın içinden "SDK disabled: no DSN; nothing stored on this device" diyebiliyor.
Tarayıcı ve RN README'lerinde "What the SDK stores on the device and when" bölümü (adlar, içerik, ne zaman oluşur
ve silinir).

Boyut: tarayıcı paketi (init + captureException) 32 090 → 32 754 bayt gzip (bütçe 32 768, 14 bayt pay); core
158,3 / 536,9 KiB (159 / 540); büyüme izin esirgendiğinde kur / kaldır mantığından ve eski veritabanının
silinmesinden. Hiçbir bütçe değişmedi; paketler: sizes.md.

Açık: izin esirgenmiş başlangıçta native modül yine KSCrash'i kurup koşu dizinleri yazıyor (raporlar gönderilmeden
siliniyor) — native değişiklik ve G6 matrisi gerektirir, sahibinin kararı; React Native kayıt aynası
(`argus-recorder.db`) önceki koşuların girdilerini izin esirgenince silmiyor (yaşla budanıyor); Rust çekirdek
kuyruğunda önceki koşudan kalan JS olayları, izin esirgenmiş başlangıçta silinmiyor (native kuyruk talep edilmeden
açılamaz); izin esirgenmiş Node'da `instrument*` yamaları duruyor (izin anlık değişebildiği için; kayıt yapmıyorlar);
Firefox / WebKit'te gerçek tarayıcı kontrolü koşmadı; G6 matrisi ve cihaz koşusu tekrarlanmadı (sahibinin cihazları
kullanılmadı). Rust değişmedi: yalnız `cargo fmt --check` koştu.

## Üretim: özel dashboard — herkese açık ingest, geri kalanı Cloudflare Tunnel + Access arkasında (2026-11-14)

ADR 0032, `docs/operations.md` "Production with a private dashboard". İki hostname aynı makinede: `ARGUS_INGEST_DOMAIN`
(DNS only, Caddy + Let's Encrypt, yalnız ingest rotaları) ve `ARGUS_DOMAIN` (proxied CNAME → tünel; Access; makine yolları
bypass). Seçim gerekçesi ADR'de: Cloudflare IP listesi + JWT eklentisi ve Authenticated Origin Pulls yerine tünel, çünkü
özel adın sunucuya hiç gelen yolu kalmıyor ve sunucuda güncel tutulacak bir şey yok.

| Denetim | Sonuç |
|---|---|
| `deploy/test/split_caddy_test.sh` — `Caddyfile.split` gerçek Caddy 2.11.8'de (compose'un sürümü), sahte upstream | 227 / 227: ingest adında 3 ingest yolu geçiyor, 13 makine + 78 özel + 2 iç yol 404; `/health/../api/…`, `%2e%2e`, yanlış metot 404; sahte `X-Forwarded-For` / `Cf-Connecting-Ip` yok sayılıyor (sunucu TCP eşini görüyor); 443'te özel ad için TLS el sıkışması yok, çıplak IP'ye de yok, ingest SNI + özel `Host` upstream'e gitmiyor; `ARGUS_INGEST_UPLOADS=on` yalnız yükleme yollarını açıyor; özel dinleyicide istemci adresi `Cf-Connecting-Ip`'den |
| `deploy/test/routes_test.py` | sunucudaki her `.route(…)` `routes.tsv`'de tek sınıfta, envanterle eşit; bypass önekleri tam makine yolları; Caddy'nin `@ingest` eşleyicisi = ingest sınıfı; yalnız Caddy 80/443 yayımlıyor. Bir satır silinince test düşüyor (denendi) |
| `deploy/test/cloudflare_test.py` — `setup.sh` Cloudflare API taklidine karşı | plan hiçbir şey yazmıyor; apply 9 yazma (OTP, tünel, 2 politika, 2 uygulama, tünel yapılandırması, 2 DNS); ikinci apply 0; ikinci e-posta yalnız politikayı güncelliyor; teardown yalnız kendi kayıtlarını siliyor; tünelin açık yol regex'i her makine yolunu tutuyor, hiçbir özel / ingest / iç yolu tutmuyor; API token'ı ve tünel token'ı çıktıda yok; token dosyası 600 |
| `deploy/test/deploy_remote_test.sh` — `deploy.sh`'ın sunucu betiği, docker / aws stub'lı | 24 / 24: tek ad kipinde `.env` anahtarları ve bootstrap çağrısı öncekinin aynısı; bölünmüş kipte ayarlar, token basılmadan, DSN ingest adından; `ARGUS_INGEST_DOMAIN`'siz tekrar koşu reddediliyor ve hiçbir şey değişmiyor |
| `deploy/test/install_test.sh` | 107 / 107 (yeni: umask kapsamı, `caddy-root.crt` 644, bölünmüş kip yardımcıları, Access cevabı sınıflaması, `tunnel` profili, saklama ayarları) |
| `packages/build-tools` vitest | 138 / 138 (yeni: doctor / verify iki hostname, Access arkasındaki API) |

Bulunan ve düzeltilen: `ARGUS_TLS=internal` ile taze kurulumda `write_env`'in `umask 077`'si kabukta kalıyor,
`caddy-root.crt` 600 yazılıyor, selftest konteyneri (uid 10001) okuyamıyordu (ilk AWS kurulumu buldu); `enable-backups`'ın
umask'ı da systemd birimlerini 600 yapıyordu. **Koşmadı:** gerçek Cloudflare (API, Access girişi, tünelin `access.required`
denetimi, claude.ai bağlayıcısı, 100 MB sınırı), AWS'de bölünmüş kurulum, Session Manager ile arıza erişimi.

## G17: taşkın sınırları, silinen kişinin issue metni, artifact depolama kotası (2026-11-14)

Sahibin 2026-11-14'teki üç kararı uygulandı; tasarım ve gerekçeler ADR 0034'te, migration 0027 (`flood_windows`,
`error_events.flood_window`) ve 0028 (`evicted` artifact durumu).

* **Taşkın sınırları** ("hesap başına limitleyelim"): worker'da, saatlik (olayın geliş saati, UTC) iki düzey — kişi
  başına (`subject_id`) ve proje başına — yeni issue ve alarm sınırı. Varsayılanlar ölçümden: proje başına saatte 200
  yeni issue / 100 alarm, kişi başına 50 / 50 (en yoğun gerçek koşular: G8 Next matrisinde bir projede ≤ 70 issue, G6
  çökme bataryasında tek cihazdan 26 dakikada 44, tam yığın cihaz koşusunda 21 dakikada 26; ölçülen saldırı saniyeler
  içinde 300). Sınırın üstünde olay yine saklanıyor ve sayılıyor: hata parmak iziyle, issue açmadan tutuluyor
  (`stats/flood` ve Data intake sayfası, örnek olay kimliğiyle); parmak izi yer olan bir saatte tekrar gelince issue
  açılıyor ve tutulan hatalar ona katılıyor. Saatte tek `flood` alarmı (hangi sınır, değeri, sınırı aşan kişi), proje
  ayarı (`PUT …/settings/ingest` `flood`), geçmiş o saatteki sınırla değerlendiriliyor. Koşullu artırma + parmak izinin
  oluşturma kilidi: üç worker süreci × altı yuva yarışırken 300 olay → tam 200 issue, 100 alarm, 1 taşkın alarmı, 300
  hata saklı (`flood_caps.rs`, `security_abuse.rs`). `argus alarms` (`flood.<proje>`), teşhis (`flood`), kanıt sınırı
  (`flood_cap_held`). Neden "taşkın issue'su" değil: ilgisiz hataları tek issue'da toplayıp sürüm kararını, triage'ı,
  şüpheli commit'i ve etkiyi yanlış kanıtla beslerdi.
* **Silinen kişinin issue metni:** silme, issue başlığı / culprit / hata türü, parmak izi bileşenleri, saklı alarm ve
  taşkın yüklerinden kişinin kimliğini ve oturum kimliklerini siliyor; başlığı kişinin silinen olayından gelmiş issue
  kalan başka bir olaydan yeniden adlandırılıyor, kalmamışsa `<tür>: [deleted]`; yalnız kişinin olaylarının taşıdığı
  parmak izinin metin bileşenleri `[deleted]`. Parmak izi hash'i değişmiyor (gruplama aynı). `security_deletion.rs`
  tüm şemayı kişinin serbest metindeki adıyla da tarıyor: defter dışında hiçbir tabloda yok. Gönderilmiş Slack /
  e-posta / webhook mesajı geri alınamıyor: silme cevabında (`already_sent`) ve `docs/security.md`'de yazıyor.
* **Artifact depolama kotası:** proje başına 20 GiB (ayarlanabilir); dolunca en eski build'ler önce, son 30 günde olay
  alan release'lerin build'leri en son siliniyor; yükleme cevabı silinenleri sayıyor, sığmayan dosya 507. Silinen
  build'in olayları "artifact missing", sebep "evicted by quota"; aynı set tekrar yüklenince geri geliyor
  (`artifact_quota.rs`). `argus alarms` %80'de uyarıyor; Data intake sayfası kullanımı gösteriyor. `argus-build`
  Android'de emülatör ABI'lerini (x86, x86_64) varsayılan olarak yüklemiyor ve kaç MB bıraktığını yazıyor
  (`--include-emulator-abis`). Aynı dosya proje içinde tek kopya (blob deposu zaten içerik adresliydi; artık her tür
  kayıtta yeniden kullanılıyor, projeler arası asla). Build başına (ölçülen dosya listelerinden hesap, ikinci gerçek
  build koşulmadı): ilk build 713 → 377 MB (sahibin build'i), 671 → 357 MB (G7 kaydı); yerel bağımlılıkları değişmeyen
  sonraki build ≈ 32 MB, derlenen kütüphaneler tekrarlanabilir değilse ≈ 75 MB.
* **Bulunup düzeltilen:** iki worker süreci aynı dakikanın iş metriklerini yazarken birbirini kilitliyordu (satırlar hash
  sırasıyla); tek anahtar sırası (`job_metrics.rs`).

Kalan: release / bağımlılık parmak izi / flag anahtarı sayısında üst sınır yok (alarmları proje sınırına sayılıyor);
artifact doğrulayıcıda bellek ve eşzamanlılık sınırı yok; ikinci gerçek Android build'iyle ölçüm yapılmadı.

## G17: temizleme kapsamı — kimlik bilgisi, adından sonra gelen sır, IBAN, IP (2026-11-14)

Sahibin 2026-11-14 kararı ("önerildiği gibi yap") ve gerçek telefonla tam yığın koşusunun bulgusu (`scripts/fullstack-matrix`,
`privacy` senaryosu: uygulamanın kendi hata mesajındaki `token …` ve `password …` olduğu gibi saklanıyordu) uygulandı.
Kurallar wire-v1 §10'da (3, 4, 7, 8 numaralı kurallar), gerekçeler ADR 0031'de.

* **Kimlik bilgisi biçimleri** (`[credential]` / `[private key]`): OpenAI / Anthropic `sk-…`, GitHub, npm, Slack (token ve
  webhook URL), AWS anahtar kimliği + yanındaki sır ve adıyla yazılan sır, Stripe `sk_` / `rk_` (live, test), `whsec_`,
  Google `AIza…`, Argus anahtarları ve MCP token'ları, PEM özel anahtar blokları. Liste tek yerde
  (`packages/sdk-core/src/shapes.ts`); npm tarball taraması aynı dosyayı içe aktarıyor.
* **Adından sonra gelen sır** (ad kalıyor, değer `[redacted]`): `password|passwd|passphrase|pwd|secret|token|api key|
  authorization|cookie|session id|şifre|sifre|parola`, daha uzun bir adın sonunda da (`db_password`, `x-api-key`;
  `max_tokens`, `token_count` değil). Ada bitişik `=` (`password=…`), tırnaklı değer ve `Basic` / `Digest` şeması her
  zaman; `:`, boşluk veya boşluklu `=` sonrasında (cümle ve SQL: `u.token = ?`, `SET token = excluded.token` kalıyor)
  yalnızca değere benzeyen (dört harf / rakam arasında bir rakam ya da yirmi harf / rakam) değer. Okunur kalan
  cümleler test edildi: `token expired`, `invalid token`, `password is required`, `password: required`, `token: null`,
  `reset your password in 24 hours`, `Şifreniz yanlış`. Yakalanmayan: boşluktan sonra yalnız harften oluşan değer
  (`password letmein`), `password is hunter2`, ekli Türkçe biçimler (`şifreniz 1234`).
* **IBAN** (`[iban]`): SWIFT kaydındaki 89 ülkenin tam uzunluğu + mod 97, büyük harf, bitişik veya dörderli gruplar
  (TR = 26 karakter). Bozuk sağlama, eksik / fazla karakter, küçük harf, sonunda harf, `be` ile başlayan 16 haneli hex
  kimlik, kayıtta olmayan ülke maskelenmiyor.
* **IP adresi**: IPv4 son okteti `0`, IPv6 ilk 48 bit (`2001:db8:85a3::`); loopback ve `0.0.0.0` kalıyor; özel ağ
  adresleri de maskeleniyor (telefonda kullanıcının kendi ağı). Sürüm sanılmasın diye: `v1.2.3.4`, beş parçalı sürüm,
  `1.2.3.4a`, başında sıfır, 255'ten büyük oktet adres değil; adı `version` sözcüğü içeren anahtarın altındaki değer
  (`app_version`, `osVersion`, `os.version`, `min_version`) sürümdür — kural 8 orada uygulanmıyor, diğerleri
  uygulanıyor. Serbest metinde çıplak yazılmış dört parçalı sürüm son parçasını kaybediyor (bilinçli: metin ayırt
  edemiyor). Saat, MAC, `std::fmt`, `dosya:satır:sütun`, `ab::cd` IPv6 sayılmıyor.
* **Sunucu tarafı istemci adresi:** sunucu hiçbir istemci adresi saklamıyor — ingest kaydetmiyor, SDK göndermiyor,
  başka istemcinin `user.ip_address` alanı wire-v1'de olmadığı için düşüyor. Adres yalnızca bellekte, giriş ve MCP
  kayıt hız sınırları için kullanılıyor (IPv4 tam, IPv6 /64, değişmedi). Coğrafya veya tekil kullanıcı tahmini
  adrese dayanmıyor (tekil kullanıcı `subject_id` ile sayılıyor).

Nerede uygulanıyor: SDK (`packages/sdk-core`: tarayıcı, Node, React Native), Rust mobil çekirdek
ve sunucu: ikisi de aynı küçük crate'i kullanıyor (`crates/scrub-shapes`, MIT, platform bağımlılığı yok; Rust'ta tek
uygulama). Sunucu mobil çekirdeğe bağlı değil (ilk sürümde bağlıydı ve Android JNI bildirimlerini, `jni-sys`'i,
sunucunun bağımlılık ağacına taşıyordu; CI'ın üçüncü taraf kaydı yakaladı). Sunucu, gelen istemci ne olursa olsun (`0.7.0-rc.1` öncesi SDK dahil) attributes, `device`, `app`, flag
değerleri, mesaj, ham ve bileşen yığını ve rapor yükünde uyguluyor. Korpus TypeScript ile çekirdekte bayt bayt, ASCII
metin vakaları sunucuda aynı cevabı veriyor; `security_scrub.rs` dört sınıfı her giriş alanından her çıktıya (API,
MCP, bundle, handoff, repro, triage istemi, alarm, tablo, log) "sızmaz" diye doğruluyor (yerel Postgres 18, yeşil).

Maliyet (yüklü geliştirme makinesi, CPU süresi): `scrubEvent` dört olaylık karışımda ≈ 4.4 → ≈ 7.6 µs / olay (aynı
süreçte sıralı karşılaştırma); `scripts/sdk-cost/node.mjs` üç önce / sonra çiftinde yalnız emit +3–6 µs / olay
(dosya kuyruğu 37.2 / 36.9 / 33.5 → 42.2 / 42.6 / 36.3 µs), gönderimin tamamı ≈ %5. Bir sonucu hiç değiştirmeyen ön
kontroller (kimlik bilgisi önekinden sonra `_` / `-`, rakamlar arasında üç nokta, yedi iki nokta üst üsteli dizi)
taramayı atlıyor; G16'nın anahtar karar önbelleği korunuyor (sürüm kararı aynı girdinin ikinci biti).

Önceden saklanan veri: yeniden temizleme işi yok — olaylar saklama süresiyle gidiyor (zaman çizelgesi 14, hata 30,
toplamlar 90 gün); silinen kişinin issue başlığı / parmak izi bileşeni / alarm yükündeki metni silmeyle temizleniyor
(ADR 0034 §2, yukarıdaki bölüm). Staging'de (yalnız test trafiği) temiz başlangıç için test projelerinin verisi silinmeli.

## G15: panelde inceleme — API çağrısı yazmadan (2026-11-14)

Kanıt: `docs/evidence/g15-dashboard-2026-11-14/` (68 ekran görüntüsü, `checks.json`; VERIFICATION anahtarı G15-DASHBOARD),
ADR 0028. Koşu: `scripts/dashboard-check/server.sh` (kendi Postgres kümesi, gerçek `argus server` + `argus worker`,
build edilmiş panel), `seed.py` (uydurma ama gerçekçi veri; kişisel veri yok), `shots.mjs` (Playwright, headless Chromium,
1280 ve 390 px). Sonuç: **180/180 kontrol** — 28 ekran her biri beklenen metni gösteriyor, sayfa hatası yok, yatay sayfa
kaydırması yok; 12 000 issue'lu projede liste sayfa sayfa (125 satır, "sunucuda daha fazla") ; sunucuya ulaşılamayınca
"The server could not be reached"; viewer için kota formu salt okunur, İşleme sayfası hata kodu yerine açıklama; yalnız
klavyeyle issue listesi → inceleme → "How it happened" → başka oluşum seçimi, odak halkası görünür.

| Ekran | Kaynak (sunucu) | Durumlar |
|---|---|---|
| Issue = inceleme ekranı | issue, impact, causal-graph, coverage, dependencies, flags, suspect-commits, symbolication, fix-attempts, fix-verification, handoff / repro | normal, kanıtlı / tahmini bağlantı, şüpheli commit, düzeltme doğrulaması, örnek olay yok, bulunamadı |
| Akışlar, akış | flows, flows/{name} | normal, boş |
| Release listesi, release | releases, releases/{r}/regressions, flow-impact, commits, fix-verifications | normal, boş, 40 release |
| Veri girişi | diagnose, settings/ingest (GET / PUT), stats/ingest-drops | normal, boş proje, viewer |
| İşleme | **yeni** alarms, jobs/metrics, jobs/dead, jobs/{id}/rerun | normal, viewer (yetki) |
| Alarm kuralları | alert-rules PATCH, **yeni** alert-rules/{id}/test, deliveries | normal, düzenleme, test, boş, viewer |

Bulunup düzeltilen: dar ekranda tablo başlığındaki `sr-only` metin mutlak konumlu olduğu için sayfayı 182 px yatay
kaydırıyordu (alarm kuralları; `.table-wrap` artık onu içeriyor); bir bağlantıyla ekran değişince klavye odağı kayboluyor ve
Tab sayfanın başından değil belirsiz bir yerden devam ediyordu (odak artık yeni ekranın içeriğine geçiyor); izleme
(monitor) issue'sunda şüpheli commit cevabındaki `release: null` sayfayı çökertiyordu (Playwright koşusu buldu).

Yapılmayan: gerçek ekran okuyucu (VoiceOver / NVDA), Firefox ve Safari, staging veya üretim; zincir oluşum başına çiziliyor,
serbest grafik yok.

## G5: entegrasyon teşhisi — "Argus neden hatayı göstermiyor?" (2026-11-14)

Kanıt: ADR 0022, `docs/protocol/diagnosis-v1.md`, VERIFICATION anahtarı G5-DOCTOR. Yerel Postgres 18, gerçek `argus server` ve
`argus worker` (ayrı süreçler), `examples/next-trpc`'nin gerçek `next build`'i, gerçek headless Chrome, her vakada bir şeyi bozan bir
vekil (`scripts/doctor-fault-proxy.mjs`).

**Önceden olan / eksik olan.** `argus doctor` yalnız sunucuyu (veritabanı, şema, RLS, kuyruk, veri dizini) kontrol ediyordu;
`argus-build verify` bir test hatası gönderip varışı ölçüyordu. İngest'in reddettiği her şey (kota / örnekleme dışında) projesiz bir
Prometheus sayacıydı; iptal edilmiş ya da yanlış türde bir anahtar hiçbir projeye yazılmıyordu; SDK kendi durumunu yalnız
`getHealth()` sayılarıyla veriyordu (neden yok); bir hata oturumu sağlık raporu göndermeden bitebiliyordu (ADR 0014'teki `unknown`).

| Vaka (gerçek koşu, `scripts/doctor-real-e2e.sh`) | Raporun söylediği |
|---|---|
| sağlıklı | ağ kontrollerinin hepsi geçti; sayfadaki SDK `argus-browser@0.5.0 enabled … delivered 6`; varış; "all 2 failed browser request(s) with a trace joined a server trace" |
| CSP `connect-src 'self'` | `network:csp` "CSP blocks http://127.0.0.1:18796: the browser refuses every send before it leaves the page" / "add http://127.0.0.1:18796 to connect-src"; sayfadaki SDK'nın kendisi `csp_blocked (connect-src)` |
| Argus önünde preflight'ı reddeden vekil | `network:cors` "the preflight from http://127.0.0.1:13296 answered 403, allow-origin missing"; SDK `delivery_fetch_failed` |
| tarayıcı DSN'i çalışma anında yok | `app:no_dsn` "the SDK is disabled: no DSN reached init in this runtime" + nereye konacağı |
| DSN'de upload anahtarı | "your DSN's key is an upload key: ingest refuses it (403), and it is a secret that must not ship in an app"; anahtar hiçbir çıktıda yok |
| `traceparent` silinmiş | `trace_link` fail: "2 of 2 failed browser request(s) with a trace have no server span in their trace" / "the server handled requests but none continued a browser trace: the `traceparent` header did not reach it" |
| worker durdurulmuş | `processing` fail: "events are accepted but the symbolication lane has 3 job(s) due, the oldest waiting 70 s" / "no worker is processing jobs: none is running anywhere in the installation" |

e2e (`crates/e2e/tests/diagnose.rs`, 8 test, gerçek Postgres): iptal edilmiş anahtar (`revoked_key:ingest`, "revoked at …"), yanlış tür
("the app's DSN holds an upload key"), doctor probu sayılmıyor, kota ("1 error event(s) over max_errors_per_minute = 1"), örnekleme,
kopya, geçersiz tür, durmuş worker ("waiting in the symbolication lane for 5 min"), dead letter (son hata + `argus jobs rerun`),
çözülmüş issue + 3 saat geri saat ("before the resolution … 3 h 0 min behind"), eksik artifact (G7 raporunun aranan kimliği ve nedeni),
trace kopuk (hata ve başarısız istek yoluyla), SDK öz raporları (native modül yok, bellek kuyruğu, kuyruk düşmesi, iki init).

Paket boyutu: tarayıcı `init` + `captureException` paketi esbuild 0.27.7 ile kaynaktan 78 800 → 81 097 bayt, gzip 26 277 → 27 195 bayt
(+918 bayt; bütçe 30 KiB). `getDiagnostics()` çağıran paket 31 740 bayt gzip: teşhis kodu yalnız çağrılınca giriyor. React Native:
`scripts/rn-metro-bundle-check.sh` (`expo export` ios + android) `getDiagnostics()` ve kurallarının Metro paketinde olduğunu doğruladı.

**Ölçülmeyen / cihaz isteyen:** RN'de native modülün gerçekten bulunmadığı bir build (Expo Go ya da modülsüz binary) ve kalıcı kuyruk
kapalıyken cihaz logundan `ARGUS_DIAGNOSTICS` satırıyla doctor — test dublörleriyle kanıtlı, cihazda koşmadı; ilk hatayla giden sağlık
raporunun trafik etkisi.

## G8: Next.js ve tarayıcı matrisi — gerçek production build'den kaynak satırına (2026-11-14)

Kanıt: `docs/evidence/g8-next-matrix-2026-11-14/` (VERIFICATION anahtarı G8-MATRIX). Tanım tek dosyada:
`scripts/next-matrix/matrix.json` — 5 build (webpack, `--turbopack`, `output: 'standalone'` her iki bundler'la,
`@getargus/node` `serverExternalPackages` içinde), 27 hücre, motorlar (webpack ve Turbopack için Chromium + Firefox +
WebKit, diğerleri Chromium); her hücrenin beklenen sonucu veri. `scripts/next-matrix/run.mjs` her build için ayrı
proje açar, gerçek `next build` yapar (map'leri withArgus yükler), gerçek sunucuyu (`next start` / standalone
`server.js`) başlatır, sunucu hücrelerini HTTP ile, tarayıcı hücrelerini Playwright ile sürer, tarayıcı ile Argus
arasına kayıt tutan bir proxy koyar (beacon mı fetch mi), sonra API'den her occurrence'ı okur: sayı (motor başına,
mesajdaki `[motor]` etiketiyle), mekanizma, öznitelikler, build'in kendi artifact set id'si ve release'i, kaynak
haritasıyla çözülmüş en üst uygulama frame'i (dosya, satır, fonksiyon); hiçbir hücrenin açıklamadığı issue olmamalı.
Giriş noktası `scripts/next-matrix.sh` (kendi veritabanı, `argus server` + `argus worker` ayrı süreçler). CI:
`.github/workflows/next-matrix.yml` (ci.yml her push'ta çağırıyor; elle de: `gh workflow run next-matrix.yml --ref <dal>
-f builds=… -f cells=… -f engines=… -f repeat=…`). İlk CI koşusu (43605539661, ubuntu-24.04, 50 dk): 221 geçti, 8 kaldı —
`static_page` beş build'de (doctor'un headless Chrome'u runner'da açılmadı: "no DevTools endpoint") ve `close` üç
build'de (Playwright'ın Chromium sekme kapatması 240 sn yanıt vermedi). Doctor artık Chrome'un çıkış nedenini
yazıyor ve sandbox açılamazsa (Ubuntu 23.10+ ayrıcalıksız user namespace kısıtı) bir kez `--no-sandbox` ile deniyor,
bunu raporda söylüyor; `close` hücreleri gezinmeyen bir düğmeyle hata atıp sekmeyi sınırlı süreyle kapatıyor.
Düzeltmeler runner'da henüz koşmadı; bütün hücreler CI'da koşabilir (Linux'taki WebKit de Playwright WebKit'i, Safari değil). Yalnız yerelde
anlamlı olan: macOS WebKit'i (Safari'ye daha yakın), makine yükü altındaki zamanlama.

Ortam: `examples/next-matrix` (Next 15.5.29, App Router, React 19.3.1), Node 24.22.2, Playwright 1.64.1 (Chromium
156.0.8078.4, Firefox 157.0, WebKit 27.2, headless, macOS arm64), Postgres 18, debug `argus`. Makine iki başka işçiyle
paylaşıldı.

Son tam koşu (main b5b6bab üzerine rebase edilmiş dal, teslim düzeltmesinden sonra): **228 geçti, 5 "reported" (Edge
yetenekleri), 1 kaldı, 1 koşulmadı**. Kalan, matrisin kendi `behaviour` sürücüsüydü (Firefox'ta bfcache sorgusu sayfa
değişirken okundu); sürücü düzeltildi, hücre yeniden koşuldu (aşağıda). Koşulmayan: son build'in sürüm kayması hücresi
(yerini alacak build yok). Teslim hücreleri ayrıca motor başına 100 tekrarla: 1 590 tekrar, 0 kayıp
(`delivery-100.json`).

| §G8 maddesi | Sonuç |
|---|---|
| App Router: RSC, SSR, route handler, server action, streaming, `error.tsx` / `global-error.tsx` | her biri ayrı hücre; beş build'de de doğru dosya / satır / fonksiyon (ör. `lib/server-sites.ts:6 loadRecord`, `lib/client-sites.ts:41 failInRootLayout`); sunucu hatasının tarayıcıdaki yansıması (digest) ikinci issue değil, `next.server_error.observed` olarak oturumda |
| Webpack, Turbopack, standalone, `serverExternalPackages` | matris veri olarak, beşi de geçti. Turbopack monorepo'da dosyaları depo kökünden adlandırıyor (`examples/next-matrix/lib/…`, webpack: `lib/…`); ikisi de doğru satır |
| Node ve Edge | Edge sayfası ve Edge route handler kaynak satırına çözülüyor; Edge'de olmayan yetenekler (`uncaught_exception: false`, `unhandled_rejection: not_covered`, `durable_spool: false`, `fatal_delivery: none`) `sdk.health` ile sunucuya raporlanıyor (her build'de "reported"). Self-hosted'da Next, Edge route handler hatasını Node kancasına veriyor (`runtime: nodejs`, route `/api/x/route`): kaydedildi, düzeltilmedi |
| Hydration, chunk, navigation hatası doğru build'e | hydration (React #418) ve chunk hatası (istek reddedildi) build'in set id + release'iyle; chunk hatası webpack'te `import()` satırına çözülüyor; **sürüm kayması**: build N'in açık sayfası, N+1 dağıtıldıktan sonra chunk'ını istiyor (404) → hata N'in projesinde, N'in set id'si ve map'leriyle (`chunk/page.tsx:12`); navigation hatası oturumda `navigation.start → /nav-target` ile |
| Chrome, Safari (WebKit), Firefox: unload, sendBeacon, keepalive, storage engeli, offline | üç motorda: sayfadan ayrılınca keepalive fetch, keepalive reddedilince `sendBeacon` (proxy'de görüldü), IndexedDB + Web Storage engelli (init script ile `SecurityError`) → bellekten gönderim ve `queue_not_durable`, offline → çevrimdışıyken hiç istek yok, çevrimiçi olunca tek occurrence, CSP → `csp_blocked`. Hata yakalandığı anda `sendBeacon` ile de gidiyor (aşağıda "Teslim"): sayfadan ayrılma, sekme kapatma, profilin tamamen kapanması ve keepalive reddi hücreleri motor başına **100 tekrarda 0 kayıp**, her tekrar tek occurrence (sunucuya çoğu iki kopya ulaştı: tekilleştirme hücrede kanıtlı); çevrimdışıyken kapanan sekmenin hatası bir sonraki ziyarette depodan, bir kez (30 tekrar) |
| Aynı hata framework + global handler tarafından iki kez sayılmasın | her build'de "no_duplicates": tüm issue'lar bir hücreyle açıklanıyor; error.tsx'in yakaladığı hata `onerror`'a ikinci kez düşmüyor; RSC / SSR / stream hatasının tarayıcı tarafı issue açmıyor |
| CSP / CORS, runtime DSN, statik sayfa kurulumda açıklansın | `setup` uygulamanın kendi CSP'sini bulunca `connect-src` notu yazıyor; statik sayfa hücresi: önceden render edilmiş sayfada DSN yok, SDK `no_dsn` diyor, `argus-build doctor` `app:no_dsn` fail; runtime DSN notu zaten vardı; CORS: Argus her origin'e izin veriyor, sorun yalnız araya giren proxy'de (G5 doctor) |
| Web Vitals ve route ölçümü uygulamayı bozmasın | `behaviour` hücresi SDK açık / `?argus=off` karşılaştırması (ısınma turundan sonra): uygulamanın kendi PerformanceObserver'ı, `window.onerror` çağrıları, `unhandledrejection` olayları ve `defaultPrevented`, fetch sonucu eşit; tık → sonraki kare medyanı 20.3 / 20.2 ms (Chromium), istemci navigasyonu medyanı 19.3 / 19.7 ms; sınırlar 8 ms / 60 ms. bfcache: headless motorlar sayfayı ne SDK'lı ne SDK'sız geri yükledi (eşit, ama uygunluk kanıtlanmadı) |

Matrisin bulduğu ve düzeltilen hatalar (her biri testli):

* Edge runtime'lı bir sayfanın üstündeki kök layout `argusMetaTags`'i `@getargus/node/next`'ten aldığında `next build`
  kırılıyordu ("Can't resolve 'path'"); `argus-build setup` tam bu import'u yazıyor. `@getargus/node/next` artık Next'in
  `edge-light` koşulunda Edge girişine çözülüyor.
* `setup`'ın yazdığı `instrumentation.ts` Edge'de `onRequestError`'ı iletmiyordu: Edge sayfalarının render hataları iz
  bırakmadan kayboluyordu. Şablon iki runtime'ı da iletiyor; `discover` / `doctor` eksikliği `entry:next:edge-errors`
  olarak gösteriyor.
* Turbopack: hiçbir şey eşlemeyen map'ler (`"mappings":""`) sunucuca reddediliyor ve tüm sunucu set'i yüklenemiyordu →
  atlanıyor; `%28app%29` gibi yüzde kodlu `sourceMappingURL` izlenmiyordu → Edge chunk'ları map'siz kalıyordu.
* `ARGUS_BIN` tanımlıyken `auto` yükleme Turbopack'in tarayıcı map'lerini CLI'ya veriyordu; CLI map'i kendi dosya adıyla
  adlandırdığından Turbopack build'inin **hiçbir tarayıcı frame'i çözülmüyordu**. `auto` böyle planı HTTP ile yüklüyor.
* Turbopack'in kendi runtime'ı (`[turbopack]/…`) uygulama kodu sayılıyordu: chunk hatasının en üst uygulama frame'i
  bundler'dı (`crates/symbolication/src/inapp.rs`).
* `withArgus`'un `serverExternalPackages` uyarısı yanlıştı ("server errors are not symbolicated"): Next 15.5.29
  instrumentation'ın `@getargus/node/next` import'unu yine derliyor, id gömülü (external build env'siz geçti). Not oldu.
* Firefox / WebKit'te aynı görevde sayfadan ayrılan hata (yukarıda "Teslim"): yakalanma anında `sendBeacon`; 100
  tekrarlı hücreler (`unload`, `close`, `close_quit`, `beacon`) ve depodan sonraki ziyaret (`revisit`) eklendi.
* Matris sürücüsünün kendisi: tarayıcı profilini sekme kapanır kapanmaz kapatıyordu (gerçek tarayıcı yaşar); bir
  Chromium bağlamını sayfasının hemen ardından kapatmak zaman zaman asılıyordu (`close_quit` artık tekrar başına kendi
  tarayıcısını kapatıyor); issue / olay listeleri sayfalanıyor (100'den çok occurrence).
* P1 Web Vitals "full load, tab closed" CLS = 0 (G9 işçisinin koşusu): yeniden üretilmedi (P1 bu dalda koşulmadı).
  Fixture'ın geç banner'ı mount'tan 400 ms sonra ekleniyordu; yük altında ilk boyamadan önce eklenirse kayma yoktur
  (Chrome kaymayı boyanmış içerikte sayar) — test hatası olarak değerlendirildi. Banner artık ilk boyamadan 400 ms
  sonra; denetleyici Chrome'un kendi kayma toplamı 0 ise bunu "fixture" diye ayrı söylüyor.

Teslim — "aynı görevde sayfadan ayrılan hata" (sahibinin talimatıyla kök neden + düzeltme; kanıt
`docs/evidence/g8-next-matrix-2026-11-14/delivery-root-cause.md`): sayfa içi iz (error olayı, pagehide,
visibilitychange, her fetch / sendBeacon çağrısı), Playwright ağ olayları ve Argus önündeki kayıt proxy'si ile
Firefox ve WebKit'te ölçüldü. İlk matris koşularının "30'da 6 kayıp"ının çoğu sürücüdendi: sekme kapanır kapanmaz
(proxy ilk isteği görünce) Playwright tarayıcı bağlamını, yani bütün profili kapatıyor, uçuştaki keepalive isteğini ve
çalışmamış pagehide işini öldürüyordu; gerçek tarayıcı sekme kapanınca yaşamaya devam eder. Profil açık kalınca SDK
değişmeden 80'de 0 kayıp. Profil anında kapanınca WebKit'te 20'de 1 gerçek kayıp: hata yakalanmış (iz), ama pagehide hiç
çalışmamış, IndexedDB yazısı bitmemiş, proxy'ye hiçbir şey ulaşmamış — **yakalandı, gönderilmedi**: gönderim pagehide'a ve
5 sn zamanlayıcıya bağlıydı. İzlemenin ilk turlarında ayrıca etiketteki 13 haneli sayı `[card]` diye maskelendiği için
bulunamayan olaylar "kayıp" göründü (proxy'ye ulaşmışlardı; sayılar birebir tuttu). Düzeltme (`@getargus/core` teslim
motoru, `@getargus/browser` transport'u): keepalive kanalı olan istemcide bir hata yakalandığı anda, aynı görevde,
zamanlayıcıyı ve depolama yazısını beklemeden `sendBeacon` ile gönderiliyor; kuyruktaki kopya ve pagehide gönderimi
aynı `event_id` ile, sunucu tekilleştiriyor. Fırtına sınırı: 3 hemen, sonra 10 sn'de 1 (1000 hatalık döngü 3 fazladan
istek; birim testli). Onay, örnekleme, `beforeSend` ve temizleme önce uygulanıyor (motor yalnız geçen olayı görür).
Node / React Native'de keepalive kanalı yok, değişmedi. Boyut: core 138.5 / 475.0 KiB (bütçe 140 / 480'e çıktı,
`docs/releases/sizes.md`), tarayıcı paketi init + capture 27.4 KiB gzip (bütçe 30). Profil anında kapanınca düzeltmeden
sonra 100'de 0.

Kapanmadı:

* Mesajdaki 13 haneli bir sayı (ör. milisaniye zaman damgası) Luhn'a uyarsa (~%10) `[card]` diye maskeleniyor:
  gizlilik açısından doğru taraf, ama mesajı okuyan biri şaşırabilir. Karar sahibinin.
* Tarayıcı hata olaylarında `route` özniteliği yok; navigation hatası route'a yalnız oturum zaman çizelgesiyle bağlı.
* Edge route handler hatası self-hosted'da `runtime: nodejs` ve route `/api/x/route` ile geliyor (Next'in davranışı).
* Turbopack'te dosya yolları depo kökünden: şüpheli commit / code owner eşlemesine etkisi denenmedi.
* Koşulmadı: gerçek Safari, mobil tarayıcılar, Vercel'in Edge'i, Next 16, Pages Router, `next dev`, CI işi. Depolama
  engeli gerçek tarayıcı ayarıyla değil init script ile.

## G6: çökme yakalama matrisi — senaryo × yapılandırma, gerçek Release build'lerde (2026-11-14)

Kanıt: `docs/evidence/g6-crash-matrix-2026-11-14/` (VERIFICATION anahtarı G6-MATRIX), ADR 0023. Tanım tek dosyada:
`scripts/crash-matrix/matrix.json` — 29 senaryo, 9 yapılandırma (depolama SQLite / MMKV, Rust core kapalı / açık
(JS boşaltması ya da JS öncesi native kuyruk), `beforeSend` var / yok / crash'i düşüren, izin verildi / esirgendi),
platform başına 81 hücre; ağ (çevrimiçi, çevrimdışı, ACK kaybı, gönderim sırasında öldürme, aralıklı hata) senaryo
adımı. `scripts/crash-matrix/run.py` uygulamayı sürer, kendi proxy'sini çalıştırır, Argus'u (API + Postgres) okur,
JSON + tablo yazar; `scripts/{ios,android}-crash-matrix.sh` giriş noktası, eski iki denetleyici kaldırıldı.
Desteklenmeyen hücre `not_supported: <neden>` der ve yine koşulur: bir şey crash gibi görünürse hücre kalır.

Ortam: `examples/rn-expo` (Expo SDK 57 / RN 0.86.3, Hermes, react-native-mmkv 4.3.2), Release; semboller build'in
kendisinden (ADR 0020). iOS 26.4 simülatör (kendi cihazı `argus-g6-sim`, iPhone 17 Pro); Android 14 / API 34
emülatör (AVD CBM34'ün salt-okunur kopyası). Yerel sunucu (Postgres 18). Makine yükü yüksekti (yük ortalaması 40–55).

| Platform / build | Sonuç (son koşu) | Not |
|---|---|---|
| iOS, core kapalı | 39 geçti, 3 `not_supported`, 2 `covered_by` (hepsi yeşil) | İlk koşu (eski kod): 36 geçti, 3 kaldı (`op_logout` → SDK hatası; `kill_during_send` ×2 → test düzeneği) |
| iOS, core açık | 33 geçti, 2 `covered_by`, 1 `not_applicable`; `core-native/prejs` tam koşuda kaldı, tek başına geçti | Kalan: arma adımı 45 sn sürdü, çökme hiç kurulmadı (düzenek; artık "harness" diye ayrı raporlanıyor). Önceki koşular: `op_logout` (düzenek, tek başına geçti), `prejs` belirsiz bağlam ve `ack_loss` fazladan gönderim → SDK hataları, düzeltildi |
| Android, core kapalı | 44/44 (`full_disk` ikinci koşuda) | Google `retrace` ile 20 satır birebir; ANR → `anr` + OS thread dump metni; SIGKILL → `observation` (SIGNALED), issue değil; OOM → `OutOfMemoryError` crash; tombstone + kendi `.so` (`crashlab.cpp:9`) |
| Android, core açık | 36 geçti, 1 `not_applicable` | `core-native`: native kod raporu JS'ten önce kuyruğa aldı (`moved_reports` 2: uncaught kaydı + çıkış kaydı) |
| Fiziksel Android (G510, Android 12) | bkz. "G6 fiziksel" (2026-11-14): her iki build, `sigkill` koşulmadı (root) | Fiziksel iPhone: koşulmadı (imzalama) |

**Matrisin bulduğu ve düzeltilen hatalar.**

| Bulgu | Nerede görüldü | Düzeltme |
|---|---|---|
| Kritik operasyonun `persisted` sözünden hemen sonraki çökmede operasyonun kendi başlangıç olayı kayboluyordu (kuyruk yazımı bitmemişti) | `op_logout`, iOS SQLite (MMKV'de yazım eşzamanlı olduğundan görülmedi) | `persisted` artık kuyruk yazımını da bekliyor; test |
| ACK'tan sonra fazladan gönderim: aynı id'li kopya istek uçuştayken yeniden kuyruğa girince ACK eskisini siliyor, yenisi bir kez daha gidiyordu | `ack_loss`, iOS Rust core | Teslimat, ACK'lı kayıtları silmeden önce bekleyen yazımları bekliyor; test (düzeltmesiz kalıyor) |
| Başlangıçta (JS öncesi) çöken koşu, bağlam dosyası henüz yazılmadığı için `uncertain: true` işaretleniyordu — kaybedilecek bağlam yoktu | `prejs`, iOS Rust core (yarış) | Revizyon görmemiş, kendi koşusunu bilen rapor kesin sayılıyor (iOS + Android) |
| Fatal JS hatasının native sarmalayıcısı, JS olayı ondan **sonra** gelirse ikinci issue kalıyordu (elle yeniden işleme gerekiyordu) | kod okuması; e2e testi elle reprocess çağırıyordu | JS fatal olayı işlenince aynı koşunun sarmalayıcıları yeniden kuyruğa (idempotent); e2e testi artık reprocess'siz |
| İzin (consent) kavramı yoktu; Rust core yolunda raporlar JS'ten önce kuyruğa girebiliyordu | kapsam | `init({ consent })` / `setConsent`; native karar kalıcı + koşu başına, **eşzamanlı** kaydediliyor; rapor şimdi ya da koşu bittiğinde izin yoksa cihazda silinip gönderilmiyor (drain ve core yolu) |
| Uygulamanın kendi `scrub` seçenekleri Rust core'un JS öncesi yolunda uygulanmıyordu | kod okuması | Özel `scrub` olan uygulama raporları JS yolundan geçiriyor |
| Okunamayan KSCrash raporu sonsuza dek "bekliyor" kalıyordu | `corrupt_reports` tasarlanırken; hücre geçiyor (cihazda 0 rapor) | Silinip sayılıyor (`unreadable_report_deleted`) |

Düzenek hataları (ürün değil): `kill_during_send` önceki toplu gönderimi tutuyordu (artık yalnız crash yüklemesini
tutuyor); `adb root` `adb reverse` eşlemelerini siliyor (önce root); ANR diyaloğu (emülatörde diyaloglar gizli: sistem
uygulamayı kendisi `REASON_ANR` ile kapatıyor); SQLite "disk dolu" hatası eski dosyanın boş sayfalarına düşüyordu
(ayrı veritabanı); yavaş başlatma yüzünden kurulmayan JS öncesi çökme (artık "harness" diye işaretleniyor).

**Depolama ve core farkları (bulgu, hata değil).** Kuyruk dosyası üzerine yazılınca bekleyen hata: SQLite'ta kurtuldu
(iOS + Android, WAL), MMKV iOS'ta kayboldu, Android'de kurtuldu, Rust core'da kayboldu — her durumda uygulama
çalışmaya ve yeni olayları teslim etmeye devam etti. Disk dolu: SQLite ve MMKV ikisi de `memory_fallback`'e düştü,
teslimat sürdü. Rust core açıkken flight recorder deposu varsa (varsayılan) raporlar JS'ten geçiyor; native JS öncesi
kuyruk yalnız kanca, özel `scrub` ve recorder deposu yokken (`core-native`). Bozuk rapor: iOS'ta veri yok (silinir),
Android'de OS çıkış kaydı stack'siz crash olur (`stack_unavailable` nedenini söyler).

**Anormal çıkış sınıflandırması** (ADR 0023 §4; olaylarda `exit_kind`, `evidence`, `stack_unavailable`): Android
`ApplicationExitInfo` (API 30+) CRASH / CRASH_NATIVE / ANR / LOW_MEMORY / SIGNALED / USER_REQUESTED / EXIT_SELF /
PACKAGE_UPDATED'i söyler — crash yalnız OS crash dediğinde ve yakalanmış ikizi yoksa; kullanıcı durdurması, kendi çıkışı,
güncelleme raporlanmıyor. iOS bir sonraki açılışa hiçbir çıkış nedeni vermez: jetsam / watchdog / zorla kapatma
kaydedilmiyor ve matris bunu "desteklenmiyor" diye söylüyor. Sezgisel (heuristic) kayıt üretilmiyor; sonraki sağlam
adım MetricKit (`MXCrashDiagnostic` watchdog'u içerir) — cihaz ister.

**main'e (5efad62: G5 teşhis, G17 tanımsız alan kuralı) yeniden dayandıktan sonra** temsilî dilim yeniden koşuldu: Android core kapalı 9/9 (ANR, SIGKILL, tombstone, izin esirgendi dahil), iOS core açık 6/6 (JS öncesi native kuyruk, izin esirgendi); her crash hücresi `exit_kind` / `evidence`'ı API'den okudu. Uygulamanın gönderdiği native rapor batch'leri `fixtures/wire-compat/react-native-0.5.0-native-reports.json` oldu: tanımsız alan kuralı hiçbir alanını düşürmüyor. İzin esirgenmişken `sdk.health` öz-raporu da gönderilmiyor; `getDiagnostics()` `consent_withheld` diyor.

**JS hiç başlamazsa native gönderim:** tasarım ADR 0023 §5 (kurulmadı).

Kalan: fiziksel iPhone ve başka üreticilerden Android'ler (G510 koşuldu: "G6 fiziksel"); iOS OOM / watchdog / SIGKILL kanıtı
cihaz ister; Rust core kuyruk dosyası için disk dolu enjeksiyonu yok; native kayıt deposunun (KSCrash / uncaught)
disk dolu davranışı koşulmadı; Swift / Kotlin birim testleri hâlâ CI'da değil.

## G6 fiziksel: çökme matrisi gerçek Android telefonda (2026-11-14)

Kanıt: `docs/evidence/g6-crash-matrix-physical-2026-11-14/` (VERIFICATION anahtarı G6-PHYS). Cihaz: **General Mobile
G510, Android 12 / API 31**, arm64-v8a, MediaTek, root yok, USB + `adb reverse`; yerel Argus. Tek komut
`scripts/crash-matrix-device.sh android U1793603059`, iki build (Rust core kapalı / açık), aynı matris (ADR 0023).

| Build | Sonuç | Not |
|---|---|---|
| core kapalı | 42 geçti, 1 `not_run` (`sigkill`: root gerekiyor), 1 kaldı (`corrupt_reports`) | kalan hücre düzenek: telefonun "uygulama durdu" diyaloğu (aşağıda); düzeltmeden sonra geçti |
| core açık | 35 geçti, 1 `not_applicable`, 1 kaldı (`corrupt_reports`, aynı neden) | düzeltmeden sonra 3 koşuda geçti |

**Emülatörde görünmeyen, telefonda görünen:**

| Bulgu | Tür | Sonuç |
|---|---|---|
| Play Protect yerel APK'nın her `adb install`'ını "Send app for a security check?" diyaloğunda tutuyor | düzenek | `scripts/android-play-protect.py` yalnız bu uygulamanın diyaloğuna "Don't send" diyor (`run.py`, `android-build-example.sh`) |
| Çöken süreç "uygulama durdu" diyaloğu cevaplanana kadar yaşıyor; o sırada `force-stop` gelirse Android çıkışı `USER_REQUESTED` kaydediyor, `CRASH` değil | cihaz davranışı | uncaught kaydı sağlamken etkisiz (tüm crash hücreleri geçti); `corrupt_reports`'ta tek kanıt OS kaydı olduğundan crash kalmıyordu. Düzenek diyaloğa kullanıcı gibi "Close app" diyor |
| **Tek çökme iki issue**: diyalog 10 sn'den geç cevaplanınca OS çıkış kaydı modülün kesin eşleşme penceresinin dışında kalıyor; modül "muhtemelen aynı → gözlem" diyordu ama bu karar cihazdan çıkmıyordu, sunucu kaydı ikinci crash sayıyordu (`native`, iki kez yeniden üretildi) | **ürün hatası, düzeltildi** | modül payload'a `match_uncertain` yazıyor (wire-v1 §5), sunucu böyle kaydı gözlem sayıyor (`crates/symbolication` `exit_info_classification`); telefonda doğrulandı: 17,5 sn sonra kapanan diyalog → bir crash + bir gözlem |
| Gerçek ANR diyaloğu çıktı ve "Close app" ile cevaplandı | — | `anr` + OS thread dump, emülatördeki gibi |
| Üretici `ApplicationExitInfo` nedenleri standart (`APP CRASH(EXCEPTION)`, `APP CRASH(NATIVE)`, `ANR`, `USER REQUESTED`, `EXIT_SELF`); API 31 tombstone okunuyor; pil optimizasyonu koşular sırasında uygulamayı öldürmedi (ekran açık tutuldu) | — | — |

Kalan: fiziksel iPhone (imzalama), başka üreticiler (Samsung, Xiaomi …), `sigkill` (root).

## Full-stack: telefon → tRPC backend → Postgres / Redis / HTTP → BullMQ, gerçek cihazda (2026-11-14)

Kanıt: `docs/evidence/fullstack-device-2026-11-14/` (VERIFICATION anahtarı FULLSTACK-DEV). Tanım veri olarak:
`scripts/fullstack-matrix/matrix.json` (40 senaryo), sürücü `run.mjs`; backend `backend.mjs` (tRPC 11 HTTP batch,
`@getargus/node`: tRPC middleware `classify` + `subject`, `instrumentPg`, `instrumentRedis`, `instrumentHttp`,
`instrumentBullmq` + üreticide `withJobTrace`), iki BullMQ worker süreci (`jobs.mjs`), gerçek Postgres 18, iki
redis-server, partner API taklidi. Telefon: G510 (Android 12), `examples/rn-expo`'nun yeni "Full stack" ekranı
(`src/fullstack.ts`, gerçek `@trpc/client`), intent ile sürülüyor — ekrana dokunulmuyor. Her koşu kendi projesinde;
semboller build'in kendi yüklemesinden. Geri okuma: uygulamanın kendi gözlemi (cihaz günlüğündeki `FSAPP` satırları),
veritabanı, event API, telefon hatasının causal graph'ı, backend hatasının dependency bağlamı, job trace'leri,
monitörler, `argus-build doctor`, `argus diagnose`; sonunda tüm proje üzerinde gruplama denetimi ve gizlilik taraması
(projenin tüm satırları, okunan her API cevabı, her MCP aracının çıktısı, artifact dışı veri dizini).

**Üç koşu: 37 geçti, 3 kaldı — üçünde de aynı hücreler** (bazen geçip bazen kalan yok).

| Grup | Senaryolar | Sonuç (3/3 koşu) |
|---|---|---|
| Yerel hatalar | handled, fatal JS, rejection, render (boundary), native crash, init öncesi hata, izin esirgenmiş | geçti: tek issue, doğru sınıf, kullanıcı / oturum / release / artifact set, üst frame dosya:satır (JS: App.tsx, native: `CrashLabModule.kt:25`); init öncesi hata native sarmalayıcıyla tek crash (`[runtime not ready]`); izin esirgenince telefondan hiçbir batch çıkmadı |
| Varmayan istekler | sunucu kapalı, DNS, uçak modu (gerçek Wi-Fi yolu), zaman aşımı, yanıt ortasında reset, proxy'den 502 HTML, yavaş yanıt + uygulama öldürüldü, dakikalarca çevrimdışı + 3 açılış + öldürme | geçti: her biri tek issue; uçak modunda hiçbir şey gelmedi, sonra bir kez; çevrimdışı 5 hata 161–170 sn sonra, yakalama sırasında, tekrar gönderim yok |
| tRPC | validation, auth, iş kuralı (`cause` zinciri), beklenmeyen hata, tek tick'te 5 çağrı (2 batch: GET sorgular, POST mutasyonlar), retry → başarı, abort | geçti: beklenen kodlar `warning` (sunucu `classify`, uygulama politikası), her telefon hatası **kendi** prosedürünün backend hatasına `proven` bağlı, başka prosedüre değil; retry'da sunucuda 2 deneme hatası, telefonda issue yok; abort `cancelled`, issue yok |
| Bağımlılıklar | Postgres statement timeout / unique / bağlantı koptu, Redis WRONGTYPE / kesinti, partner 503 | geçti: telefon hatası → istek → prosedür → backend hatası → bağımlılık çağrısı (`57014`, `23505`, `57P01`, `wrongtype`, `connection`, `http_5xx`) zinciri `proven` |
| | partner bağlantıyı resetliyor | **kaldı** (aşağıda 1) |
| BullMQ | dokunuşla başlayan job: 2 hatadan sonra başarı, deneme bitti (job içinde partner 503), stall, worker SIGKILL, kaçırılan zamanlanmış job + geç çalışan delayed job | geçti: job olayları dokunuşun trace'inde; `attempt_failed` / `retries_exhausted` / `stalled`; monitör ok → missed → ok |
| Argus yok | ingest ~2 dk kapalı, telefon 80 çağrı + 80 hata, backend 80 hata | geçti: uygulama gecikmesi aynı (medyan 72→75, 69→55, 53→54 ms); telefon kuyruğu 334 olaya çıktı, düşen yok; açılınca 95/95 telefon ve 95/95 backend hatası geldi; backend RSS 49→53→57 MB, spool sonra 0 KB. Kuyruk sınırına (düşürme) bu sürede varılmadı: sınır **zorlanmadı** |
| Teşhis | sağlıklı; bilinmeyen ingest anahtarı; ingest erişilemez | geçti: sağlıklıda `ok`; anahtar → `network:key` 401 + SDK `delivery_http_401`; erişilemez → `network:server` "nothing accepts connections" |
| Gizlilik | token, parola, e-posta, telefon, TCKN, kart; girdi, başlık, URL, hata mesajı, breadcrumb, attribute, SQL'de | **kaldı** (aşağıda 2): e-posta, telefon, TCKN, kart, Bearer, URL query, SQL literal / parametre hiçbir yerde yok |
| Gruplama | tüm proje | **kaldı** (aşağıda 3) |

**Bulunan ve düzeltilen (testli):**
1. Expo SDK 52+ global `fetch`'i native `expo/fetch`: RN SDK bunu ilk istekten öğreniyordu, yani **her koşunun ilk isteği
   `traceparent`'sız** gidiyordu (soğuk açılıştaki çağrının hatası backend'e bağlanamıyordu). Artık yalnız `whatwg-fetch`
   (`fetch.polyfill`) XHR'a bırakılıyor; diğerine başlık ilk istekten. `expo/fetch` iptali `AbortError` değil
   "IOException" ile reddediyor: iptal artık sinyalden (`cancelled`), doğrudan `fetch`'e verilen `AbortSignal.timeout()`
   → `timeout` (`packages/sdk-react-native/test/network.test.ts`). Telefonda doğrulanan: ilk istekte `traceparent`,
   abort → `cancelled`. tRPC üzerinden verilen zaman aşımı sinyali tRPC'nin kendi sinyaline sarıldığından SDK'ya
   iptal olarak ulaşıyor (`cancelled`, `timeout` değil): sınır, belgelendi.
2. "Uygulama durdu" diyaloğu geç cevaplanınca tek çökme iki issue (bkz. "G6 fiziksel").

**Açık bulgular (yeniden üretme: aynı matris, `--only <senaryo>`):**
1. *Reset edilen giden fetch'in hatası ebeveyn span'sız kaydediliyor* (`dep_http_reset`): backend hatasının
   `parent_span_id`'si yok, dependency bağlamı `same_trace_only`; 503 durumunda aynı çağrı `span_parentage` ile
   `proven`. Telefon tarafının causal graph'ı reset'li isteği yine kök buluyor — iki görünüm tutarsız. `@getargus/node`
   (http + tRPC bağlamı) işi; Node SDK'da başka bir işçi çalıştığı için dokunulmadı.
2. *Serbest metindeki parola ve öneksiz token temizlenmiyor* (`privacy`): `captureException(new Error("… token
   tok_fs_… , password Hunter2…"))` → e-posta / telefon / TCKN / kart `[…]` olurken token ve parola olduğu gibi
   `error_events`, `events`, API, MCP çıktısında ve **triage prompt'unda** (aşağıda). Anahtar adıyla gelen alanlar
   (`password:` attribute, URL query, başlıklar) temizleniyor. Karar sahibin: "password …" / "token …" gibi anahtar
   kelime bitişiği kuralı (yanlış pozitif riski) mi, belgelenmiş sınır mı.
3. *Gruplama* (`grouping`; GROUPING_VERSION değişikliği gerektirir, ADR 0005): (a) telefondaki **tüm**
   `TRPCClientError`'lar tek issue (frame'ler yalnız kütüphane kodu: 10 farklı prosedür, `warning` ve `error` karışık,
   başlık ilk gelenin: "TRPCClientError: ["); (b) backend'de anonim tRPC handler'larındaki aynı tipli hatalar tek issue
   (pg `57014` + `23505` + `57P01` hep "statement timeout" başlığıyla; `flaky.ping` ile `cache.read`); (c) aynı
   fonksiyonda atılan farklı `new Error(...)`'lar tek issue (satır imzaya girmiyor, mesaj ancak frame yoksa giriyor).
   Öneri: frame imzası ayırt edici değilken (yalnız kütüphane / anonim) `procedure_path` / `call` ve mesaj şablonu
   bileşene girsin. **Gruplama v2 ile düzeltildi** (b, c; ADR 0035, aşağıda "Gruplama v2"); (a) SDK'da düzeltilmişti. Ayrıca Zod hatalarında issue başlığı "TRPCError: [" (mesajın ilk satırı).
4. *Teşhis*: (a) proje genelinde `argus diagnose` düz Node backend hatalarını (build adımı yok, frame'ler zaten kaynak)
   "symbolication: no_artifact_set_id" diye **fail** sayıyor — sağlıklı projede yanlış neden; `--platform android` ile
   kapsanınca doğru; (b) `trace_link` yalnız tarayıcıya bakıyor: mobil → backend bağı "unknown"; (c) saat kayması
   `occurred_at − received_at` medyanından: çevrimdışı gönderilen olaylar saat kayması gibi görünüyor (−165 sn ölçüldü;
   3 dk eşiği aşınca yanlış "clock" uyarısı verir, batch `sent_at` kullanılmıyor); (d) RN'de `delivery_fetch_failed`
   metni tarayıcıya göre ("CORS, CSP").
5. *Gözlem, hata değil*: izin esirgenmişken telefon kendi backend'ine `traceparent` göndermeye devam ediyor (rastgele
   id, Argus'a değil); işçisi kaldırılan bir monitör kaçan her 30 sn'lik slot için yeni occurrence üretiyor (koşudan sonraki saatte 113); `instrumentBullmq` üretici tarafını otomatik bağlamıyor — README'deki `withJobTrace` şart.

**Triage (gerçek sağlayıcı): koşulamadı.** Anahtar SSM'den sürecin ortamına okundu (yazdırılmadı, dosyaya yazılmadı),
varsayılan model `claude-sonnet-5-5`, bütçe tavanı 500 sent, istekler loopback kayıtçısından (`provider-capture.mjs`,
yalnız gövde). Sağlayıcı ilk çağrıyı reddetti: "This API key is not scoped to a workspace, so this request must include
the anthropic-workspace-id header". Argus'ta bu başlık için ayar yok; 12 issue'nun 12 koşusu `provider_error`, **harcama
0 USD**, token 0. Kaydedilen ilk tur prompt'larından: 12'nin 2'sinde yukarıdaki parola ve token (aynı saklı mesajdan);
e-posta, telefon, TCKN, kart, Bearer hiçbirinde yok. Sahibin işi: workspace'e bağlı bir anahtar, ya da workspace id
(ayar eklemek küçük bir değişiklik, `ARGUS_TRIAGE_ANTHROPIC_WORKSPACE_ID` önerisi).

## Gruplama v2: hangi hata olduğu, yalnız nerede olduğu değil (2026-11-14)

Sahibin kararı (2026-11-14), ADR 0035, migration 0029, `docs/protocol/grouping-v2.md`. Yukarıdaki "Full-stack" açık bulgu 3'ün
(b) ve (c)'si ile SNK'de görülen birleşmeler. (a) — telefondaki `TRPCClientError`'lar — SDK tarafında zaten düzeltilmişti
(`['trpc', path, code]`); yeniden oynatmada 10 prosedür 10 issue, v1'de de v2'de de.

**Ölçüm** (`cargo test -p argus-symbolication --test grouping_replay -- --nocapture`; her olay ingest doğrulaması + temizleme,
normalizasyon, artifact'sız symbolication ve iki kural setinden geçiyor, gerçekte hangi hata olduğuyla karşılaştırılıyor; sayılar
testte sabit):

| Set | Kaynak | Olay | Hata | Issue v1 → v2 | Yanlış birleşme v1 → v2 | Yanlış bölünme v1 → v2 |
|---|---|---|---|---|---|---|
| full-stack backend + BullMQ worker (pg, redis, partner HTTP) | kaydedildi | 53 | 17 | 12 → 17 | 5 → 0 | 0 → 0 |
| telefon tRPC istemci hataları, SDK düzeltmesinden önce | yeniden kuruldu | 20 | 10 | 1 → 10 | 9 → 0 | 0 → 0 |
| telefon tRPC istemci hataları, bugünkü SDK | yeniden kuruldu | 20 | 10 | 10 → 10 | 0 → 0 | 0 → 0 |
| telefon: tek fonksiyonda farklı uygulama hataları | yeniden kuruldu | 9 | 4 | 1 → 4 | 3 → 0 | 0 → 0 |
| web: üç tarayıcının TypeError metni | yeniden kuruldu | 5 | 2 | 2 → 2 | 0 → 0 | 0 → 0 |
| ios: OS mesajı üç cihaz dilinde | yeniden kuruldu | 4 | 2 | 1 → 4 | 1 → 0 | 0 → 2 |
| node: mesajda id, sayı, tırnaklı değer | yeniden kuruldu | 12 | 4 | 2 → 5 | 2 → 0 | 0 → 1 |
| node: tek çağrı yerinden HTTP 503 / 404 | yeniden kuruldu | 3 | 2 | 1 → 1 | 1 → 1 | 0 → 0 |
| android: iki release'te aynı Java crash (satır 25 / 31) | yeniden kuruldu | 2 | 1 | 1 → 1 | 0 → 0 | 0 → 0 |
| ios: üstte sistem frame'leri, farklı adres | yeniden kuruldu | 3 | 1 | 1 → 1 | 0 → 0 | 0 → 0 |
| ios: iki farklı JS çökmesinin native sarmalayıcısı | yeniden kuruldu | 3 | 2 | 2 → 2 | 0 → 0 | 0 → 0 |
| node: stack'li `captureMessage`, tek fonksiyondan iki metin | yeniden kuruldu | 3 | 2 | 1 → 2 | 1 → 0 | 0 → 0 |
| Hermes: iki OTA güncellemesinde tek hata, sembolsüz | kaydedildi | 2 | 1 | 2 → 1 | 0 → 0 | 1 → 0 |
| Hermes: aynısı sembollü | yeniden kuruldu | 2 | 1 | 1 → 1 | 0 → 0 | 0 → 0 |
| node: tRPC bilinmeyen prosedür, 0.7.0-rc.1'e kadarki SDK (mesaj yolu tırnaklıyor; kütüphane frame'li ve stack'siz) | yeniden kuruldu | 9 | 1 | 4 → 4 | 0 → 0 | 3 → 3 |
| node: tRPC bilinmeyen prosedür, bugünkü SDK (`['trpc', 'unknown_procedure']`), uygulamanın kendi `NOT_FOUND`'u yanında | yeniden kuruldu | 20 | 2 | 2 → 2 | 0 → 0 | 0 → 0 |
| wire-compat SDK batch'lerinin tüm hata / crash'leri | kaydedildi | 17 | 8 | 8 → 8 | 0 → 0 | 0 → 0 |
| **toplam** | | **187** | **70** | **52 → 75** | **22 → 1** | **4 → 6** |

Kaydedilen backend olayları: `scripts/grouping-replay/capture-backend.mjs` full-stack backend'ini (`backend.mjs`) ve BullMQ
worker'ını (`jobs.mjs`) Argus yerine bir ingest taklidine karşı çalıştırdı (kendi Postgres 18'i 54497, iki redis-server, partner
taklidi, BullMQ; portlar 57501–57505), her çağrı 2–3 kez, her çağrıdan sonra flush — etiket gerçek. Cihaz koşularının ham batch'i
saklanmamıştı (matris yalnız id kaydediyor); o setler kanıttaki başlık, tip ve frame'lerden yeniden kuruldu
(`fixtures/grouping/cases.json`). Crash / BullMQ / Next / kapasite kanıtlarında ham olay yok.

**Geçiş, uçtan uca** (`crates/e2e/tests/grouping.rs`, kaydedilmiş backend olaylarıyla): v1'de üç Postgres hatası tek issue P ve
tek fonksiyonun iki hatası tek issue Q; v2'ye geçince timeout P'de devam ediyor (P'yi o açmıştı), unique ve kopan bağlantı P'den
bölünen iki issue, Q'nun ilk hatası Q'da, ikincisi bölünüyor — webhook'a **ikinci `new_issue` gitmiyor**; `reprocess` olayları
taşımıyor ve sürümlerini koruyor; çözülmüş P'nin hatası v2'de dönünce bölünen issue `regressed`, P de `regressed`, tek `regression`
uyarısı `split_from` ile; custom parmak izi, stack'siz hata ve kodsuz `TypeError` issue'larında kalıyor; migration v1 issue'su
olan projeye v1 yazıyor, boş projeye hiçbir şey (v2).

**Koşulmadı:** gerçek telefonla full-stack `grouping` senaryosu v2 ile (telefon bu işte kullanılmadı); staging'de sürüm değişimi
(sunucuya dokunulmadı). Ölçülen kalan hatalar ve diğer özelliklere etkisi ADR 0035'te.

## G9: tRPC — eşzamanlı çok batch, çağrı başına neden, sınıflandırma (2026-11-14)

Kanıt: `scripts/trpc-load-e2e.sh` + `scripts/trpc-load-check.py` (VERIFICATION G9-LOAD), `packages/sdk-node/test/trpc.real.test.ts`,
`crates/analysis/src/causal/graph/tests.rs`, `e2e causal.rs` (`each_call_of_a_trpc_batch_takes_only_its_own_backend_failure_as_cause`),
ADR 0025. Gerçek tRPC 11.28.0 sunucu (fetch adaptörü) ve gerçek tRPC istemcileri (`httpBatchLink`) iki ayrı süreçte, gerçek
`argus server` + `argus worker` + Postgres 18'e karşı. Denetleyici **saklananı** okuyor (olaylar, worker'ın `causal_links`
satırları, causal-graph API) ve her olayı çağrısının gerçekte ne olduğuyla karşılaştırıyor; zamana göre hiçbir eşleştirme yok.

| Koşu | Yük | Sonuç |
|---|---|---|
| 24 kullanıcı × 6 batch | 144 eşzamanlı HTTP batch, 561 çağrı (447 başarısız) | 2.013 olay saklandı; her olay çağrısıyla eşleşti |
| 32 kullanıcı × 8 batch | 256 eşzamanlı HTTP batch, 1.012 çağrı (783 başarısız: 172 `error`, 455 `expected`, 156 `ignore`) | 3.622 olay; 957 nedensellik bağı (358 `procedure_call` kanıtlı, 599 `procedure_call_ambiguous`); her olay eşleşti, girdi / bağlam sırrı hiçbir yerde yok |

| Kapsam maddesi | Sonuç |
|---|---|
| Batch içinde ayrı span ve hata bağlamı | **Doğrulandı**: her çağrı `trpc.<path>` span'i, `batch_index`, kendi bağlamı; hata kendi span'inde. Gerçek yükte istek başına çağrı kümesi batch'le birebir |
| Eşzamanlı isteklerde kullanıcı / operasyon / trace karışmaması | **Doğrulandı**: kullanıcı yalnız tRPC bağlamından (`subject: (ctx) => ctx.userId`); istemcinin kendi `subject_id`'si sunucu olaylarına hiç geçmedi; her handling yalnız kendi isteğini sürdürüyor |
| Uygulamanın ayarlayabileceği sınıflandırma | **Güçlendirildi**: tek `classify(error, { path, type, code })` → `error` / `expected` / `ignore` / varsayılan; eski dört seçenek kaldırıldı (değişiklik kaydı çeviriyi veriyor). `expected` span'i hatalı işaretlemiyor |
| `TRPCError.cause` zinciri ve asıl kaynak | **Doğrulandı**: `TRPCError ← LedgerError ← DbError` zinciri ve asıl hatanın stack'i saklanıyor; zod doğrulama hatası `ZodError` nedeniyle |
| İstemci hatası → doğru backend çağrısı (batch üyesi) | **Düzeltildi**: istemci hatası çağrısını adlandırıyor (`attributes.procedure_path`, hata şeklindeki `data.path`'ten); grafik isteği çağrı başına ayırıyor. Aynı prosedür aynı istekte birden çok kez başarısız olduysa bağ o çağrıların kümesine, **çıkarım** olarak (`procedure_call_ambiguous`) |
| Retry, abort, timeout, bağlantı kesilmesi, gövde ayrıştırma | **Doğrulandı** (gerçek tRPC): retry'da her deneme ayrı sunucu hatası, son istemci hatası son denemeye bağlı, retry sayısı değişmedi; abort → `cancelled`, istemci hatası damgasız; tRPC sinyaliyle timeout da `cancelled` görünüyor (tRPC nedeni düşürüyor), `fetch` üzerindeki süre sınırı `timeout`; bağlantı kesilmesi tek olay; JSON olmayan gövde (proxy 502) isteğe **bağlanamıyor** (nesne bağı yok), 502 kaydediliyor |
| Subscription / WebSocket | **Desteklenmiyor** (ADR 0025): span yok, yaşam döngüsü iddiası yok; `onError`'a gelen akış hatası yakalanıyor (SSE test edildi, WebSocket test edilmedi) |
| Input / context temizliği | **Doğrulandı**: girdi, çıktı ve bağlam hiç okunmuyor; şifre, e-posta, girdi sırrı ve oturum token'ı ne SDK olaylarında ne veritabanında; istemcinin yazdığı prosedür olmayan yol olay adı olmuyor (`trpc.unknown`); scrub korpusu tRPC hata zinciriyle genişletildi |
| HTTP, middleware ve uygulama capture'ı arasında çift kayıt | **Doğrulandı**: middleware, `onError`, uygulamanın kendi `onError`'ı ve `captureException`'ı aynı hatayı görse de tek olay; `ignore` hiçbir kayıt üretmiyor |

**Bulunan ve düzeltilen hatalar.**

| Bulgu | Düzeltme |
|---|---|
| Bir istekteki tüm istemci hataları tek "başarısızlık birimi"ydi: batch'te iki çağrı başarısız olunca her sunucu hatası **iki** istemci hatasının da nedeni görünüyordu | İstemci hatası çağrısını adlandırıyor; grafik birimi çağrı başına ayırıyor (`procedure_call`) |
| Tüm çağrıları INTERNAL olan batch 500 dönüyor; handling span'i kendi başına birim olup her çağrının hatasını her istemci hatasına ikinci yoldan bağlıyordu | Yalnız çağrıları yüzünden başarısız olan handling birim değil, geçit |
| `expected` sınıfı (ör. iş kuralı) aynı istekte 500'e yol açınca bağ hiç kanıtlanamıyordu (span hatalı değil) | Entegrasyonun çağrı sonucu raporu (`mechanism: trpc`) kanıt sayılıyor |
| Subscription span'i akış daha çalışmadan `ok` bitiyordu | Subscription'a span yok |
| İstemcinin URL'ye yazdığı herhangi bir metin (`/api/trpc/jane@…`) olay adı ve öznitelik oluyordu | Yalnız prosedür adı biçimindeki yol kullanılıyor |
| Örnek ve `argus-build setup` `as never` ile tip susturuyordu | Tipler tRPC 11'e cast'siz uyuyor |

Kalan: aynı prosedürün aynı batch'te birden çok başarısız çağrısı yalnız küme olarak bağlanıyor (yükte 783 istemci
hatasının 269'u); kesin bağ için istemcinin çağrı sırasını bilmesi gerekir ve tRPC bunu güvenilir vermiyor (karar sahibin:
uygulamanın `errorFormatter`'ına çağrı kimliği ekleyen isteğe bağlı bir yardımcı). JSON olmayan yanıt gövdesi isteğe
bağlanmıyor. `httpBatchStreamLink` ve WebSocket adaptörü test edilmedi. Gerçek tarayıcı SDK'sıyla yük koşusu yok
(istemci süreci aynı çekirdeği kullanan Node SDK'sı; tarayıcı yolu `sdk-browser` testinde gerçek tRPC istemcisiyle).
`scripts/p1-real-e2e.sh` main'e (54588f2) dayalı dalda yeniden koşuldu: 16 yakalama yolu ve gerçek tarayıcı hatasının nedensellik zinciri geçti (zincirin son halkası artık `procedure_call`, kanıtlı); tek başarısız kontrol Web Vitals "tam yükleme, sekme kapandı" CLS'nin 0 ölçülmesi (G8 alanı, bu dalın değiştirmediği tarayıcı yolu; yüklü makinede).

## G7: mobil semboller build'in kendisinden, artifact teşhis raporu, doğruluk fixture'ları (2026-11-14)

Kanıt: `docs/evidence/g7-mobile-symbols-2026-11-14/` (VERIFICATION anahtarı G7-SYMBOLS), ADR 0020. Yerel sunucu (Postgres 18),
`examples/rn-expo` (Expo SDK 57 / RN 0.86.3, Hermes), paketler bu dalın tarball'larından.

**Önceden olan / eksik olan.** Config plugin artifact set id'sini yalnız *prebuild* sırasında (ortamdan) Info.plist /
manifest'e yazıyordu; `withArgus` aynı id'yi bundle'a koyuyordu; `argus-build upload ios | android | expo-export`
vardı. Ama hiçbiri build'e bağlı değildi: id elle üretilip prebuild, build ve upload boyunca ortamda taşınmalı,
iOS'ta `SOURCEMAP_FILE` elle verilmeli, upload build'den sonra elle koşulmalı ve dSYM / mapping / `.so` için build
makinesinde Rust `argus` binary'si olmalıydı (Node yükleyicisi yalnız JS taşıyordu). EAS kancası, Gradle / Xcode adımı,
OTA adımı yoktu; aynı native projeden ikinci build aynı id'yi kullanıp `409` alırdı.

| Ne | Sonuç | Kanıt |
|---|---|---|
| iOS Release (simülatör, `xcodebuild`, id verilmeden, `ARGUS_BIN` yok) | Xcode fazı id üretti (`ios-1.0.0-1-01a1d6bb…`), **imzadan önce** build'in Info.plist'ine yazdı (`codesign -v` geçiyor), dSYM (UUID `7b89b552…`, `dwarfdump` ile aynı) + `main.jsbundle` + Hermes map'i yükledi. Ayrı simülatörde: JS hatası → `App.tsx:92`, native crash → `CrashLabModule.swift:14` | `ios-*.txt/json` |
| İlk iOS build'de sunucu tarafı hata | Upload `HTTP 500` (sunucunun doğrulayıcı binary'si silinmişti): build durmadı, **tek uyarı** + `failed` kaydı; `argus-build retry-upload --platform ios` aynı set'i tamamladı. İkinci build yeni id aldı (artımlı build'de eski id'yi taşımadı — bu koşuda bulunan hata, kaynak Info.plist okunarak düzeltildi) | `ios-first-build-failed-upload.txt` |
| Android Release (R8 açık, `gradlew assembleRelease`, id verilmeden) | `argusArtifactSetIdRelease` id'yi manifest'e birleştirdi, `argusUploadRelease` R8 mapping + Hermes map + bundle + DWARF/symtab taşıyan 29 `.so` yükledi (toplam 32 dosya) (33 stripped `.so` atlandı). AVD'nin salt-okunur kopyasında: JS → `App.tsx:92`, Java → `CrashLabModule.kt:22` (R8), kendi `.so` → `crashlab.cpp:9 ← :17` (build id `78d65c5e…`) | `android-*.txt/json` |
| EAS `eas-build-on-success` | EAS'ın çalıştırdığı gibi (`npm run`, `EAS_BUILD*` değişkenleri, proje dizini) iki platformda: kayıttaki set sunucuda `ready`, dSYM UUID / build id'ler basıldı; anahtar yokken tek uyarı, `required` ile çıkış 1. **Gerçek EAS bulut build'i koşulmadı** (hesap yok) | `eas-build-hook-*.txt` |
| OTA 1 → OTA 2 → rollback (`argus-build eas-update --no-publish`, yerel güncelleme sunucusu, Android) | her hata kendi set'inin map'iyle: `App.tsx:95 / 100 / 95` (gömülü: 92); OTA 1 sırasındaki Java crash OTA set'iyle geldi ve **parent** native set'in R8 mapping'iyle çözüldü. `scripts/ota-check.py` bu projede eski olayları da saydığı için 11 hata verdi; olay başına kendi-map kontrolü `scripts/ota-own-map-check.py` geçti. **Gerçek `eas update` bu komutla koşulmadı** | `android-ota-own-map.txt` |
| Geç gelen artifact (gerçek) | OTA 3 upload anahtarı olmadan yayınlandı (tek uyarı), hata geldi: rapor `not_uploaded`, bekleme anahtarı `set:…`; `argus-build upload expo-export` → finalize "2 waiting event(s) queued" → olay `App.tsx:97`, `derived_version` 2 | `late-*.txt/json` |
| Dağıtılan çıktıda map yok | APK'da 0, `.app`'te 0 map / dSYM / mapping; APK'daki `libcrashlab.so` 4232 bayt (stripped), yüklenen 8456 bayt; OTA export dizinindeki `.map` `metadata.json`'da yok, yayınlanmıyor | `shipped-artifacts-no-maps.txt` |

Fixture'lar ve testler (CI'da): `fixtures/hermes` (iki OTA'nın gerçek Hermes yığınları: **aynı bytecode offset'i**,
doğru set ile 95 / 100), `e2e symbolication.rs` 6 test: OTA'lar kendi map'iyle; yanlış platform / bozuk / eksik map
satır üretmiyor ve rapor nedeni söylüyor; başka build'in dSYM'i aday olarak gösteriliyor ama kullanılmıyor; dSYM geç
gelince tek iş, ikinci finalize iş eklemiyor, doğrulanmış native byte'lar yeniden yüklenmiyor; OTA'da parent yoksa
`no_mapping`; asılı / öldürülen doğrulayıcı 2 sn'de kesiliyor, sunucu bu sırada cevap veriyor. Bulunan yanlış satır
hatası yok; yanlış platform set'i önceden **çözülürdü** (iOS olayı Android map'iyle) — artık `invalid_artifact`.

Kalan: gerçek EAS Build / EAS Update; fiziksel cihaz; doğrulayıcıda bellek sınırı yok; ELF için statik fixture yok
(cihazda kanıtlı); Kotlin `build.gradle.kts`; OTA'nın parent set'i otomatik bulunmuyor.

## G4: sunucu kurulumu, ikinci çalıştırma, güncelleme, geri dönüş, geri yükleme (2026-11-13)

`deploy/install.sh` (release paketinden), `.github/workflows/install-test.yml` ile **taze GitHub-hosted VM'lerde**
(Ubuntu 24.04, Docker 28.0.4 + Compose 2.38.2 önceden kurulu, kamu adresi yok → Caddy'nin iç CA'sı,
`ARGUS_TLS=internal`, ad `<özel-ip>.sslip.io`). Çalıştırma `image` iş akışı 43496939271; önceki sürüm = main
`a903b4d` imajı (0014 migration'ı yok), yeni sürüm = `eca38f9` (bu dal). Kanıt: `docs/evidence/g4-install-2026-11-13/`.

| | amd64 | arm64 | Kanıt (adım) |
|---|---|---|---|
| Kurulum öncesi kontrol | geçti | geçti | 01: Docker / Compose sürümü, ad çözülüyor, 80 ve 443 bu makineye ulaşıyor (jetonlu deneme), bellek, disk, izinler |
| Temiz kurulum | geçti | geçti | 02: imaj katman özetiyle doğrulandı; selftest: TLS, panel girişi, artifact yükleme, worker işledi ve `src/offer.ts:16`'ya çözdü, kişi silme |
| İkinci çalıştırma değişiklik yapmıyor | geçti | geçti | 03: aynı konteynerler (yeniden yaratılmadı), aynı `.env` / anahtarlar, ikinci bootstrap yok |
| Yedek + tatbikat + zamanlayıcılar + disk alarmı | geçti | geçti | 05: yedek, restore-drill (sayılar `MANIFEST` ile eşit), iki systemd timer, %1 eşikte alarm journal'a düştü |
| Önceki sürümden güncelleme | geçti | geçti | 15: uyumluluk raporu (bekleyen `0014`), servis durdurulup yedek, migration, selftest; raporlu baştan sona 13 sn (neredeyse boş veritabanı) |
| Migration'da patlayan güncelleme → geri dönüş | geçti | geçti | 13–14: 0014 kasıtlı çakışmayla düştü, kurulum geri dönüş komutunu yazdı; `rollback` yedeği geri yükledi, eski sürüm sağlıklı, eski veri yerinde |
| Başarılı güncellemeden geri dönüş | geçti | geçti | 17: yedekten sonra yapılan 2 silme talebi yeniden uygulandı, silinen kişi eski sürümde de reddediliyor |
| Ayrı makineye geri yükleme | geçti | geçti | 19–20: yukarıdaki satır |

Koşuların bulduğu ve düzeltilenler:
- Eski installer kimsenin kullanamayacağı biçimdeydi: `compose.yaml`'ı `raw.githubusercontent.com/…/main`'den indiriyordu (repo
  özelken 404) ve `ghcr.io/saati-ne-kadar/argus:latest` çekiyordu (anonim 403); ikisi açık olsa bile o anki `main` ile o anki
  `latest`'i karıştırırdı → release paketi: tek sürüm, imaj içinde, katman özeti + revision + registry digest ile sabit;
  `latest` etiketi kaldırıldı; compose Argus imajını hiç çekmiyor (`pull_policy: never`).
- Şema kontrolü yalnız en yüksek migration numarasına bakıyordu: 0014'süz veritabanı (max 17) 0014'lü binary'ye "güncel"
  görünüyordu (raporda `database_latest: 17` + bekleyen `0014`) → migration'lar küme olarak karşılaştırılıyor; daha yeni bir
  binary'nin migration'ı olan veritabanını server / worker / `doctor` / `/ready` ve `migrate` reddediyor.
- `backup.sh`'nin snapshot oturumunu kapatan satırı geçersizdi (`exec {PG[1]}>&-`); her yedek dump'tan sonra ölecekti
  (shellcheck buldu, koşudan önce düzeltildi).
- `rollback` çalışan betiğin dosyasını yerinde üzerine yazıyordu (bash betiği okudukça çalıştırır) → dosyalar artık adla
  değiştiriliyor.
- Geri dönüş raporu "önceki sürüm bu veritabanını reddeder" diyordu; `a903b4d` gibi eski binary'ler bunu kontrol etmiyor →
  metin "çalıştırılmamalı; bu sürümden sonrakiler reddeder, eskiler kontrol etmez" diye düzeltildi.

**Migration'dan sonra eski binary'ye dönülebilir mi: hayır, migration yapılmış veritabanıyla değil.** Migration'lar ileri
yönlü; geri dönüş, güncellemeden hemen önce (servis durmuşken) alınan yedeğin geri yüklenmesidir (`install.sh rollback`).
Şema değişmeyen güncellemede geri dönüş yalnız dosya + imaj değişimidir. Ayrıntı: `docs/operations.md`, ADR 0017.

Kanıtlanmayanlar: **boş makinede** (Docker'sız) kurulum ve `--install-docker` yolu — AWS sürücüsü (`deploy/test/aws-install-test.sh`,
Ubuntu 24.04 arm64 + Debian 13 amd64, SSM, etiketli kaynaklar, defter, `teardown`) yazıldı ama çalıştırılması araç
korumalığı tarafından engellendi; hiçbir AWS kaynağı oluşturulmadı. **Kamu CA'sından sertifika** (ACME) yolu bu koşuda yok
(iç CA). Hiç `v*` etiketi kesilmedi: GitHub release'ine eklenen paket ve imajı registry'den digest ile çeken paket
denenmedi. Dolu bir veritabanında güncelleme süresi ölçülmedi. Yedekten sonraki silmeler felakette (eski veritabanı yoksa)
bilinemez.

## G10: BullMQ, Node ve bağımlılık izleme — arıza matrisi, tek satırlık entegrasyon, postgres.js, bağımlılık alarmı (2026-11-14)

Arıza matrisi veri olarak: `scripts/bullmq-matrix/matrix.json` (16 senaryo), sürücü `scripts/bullmq-matrix/run.mjs`. Kendi
`redis-server`'ı (8.10.3, port 56310), kendi PostgreSQL 18'i (54483), uygulama `examples/node-jobs` — BullMQ **5.76.9 (SNK'nin
sürümü) ve 6.7.5**, ioredis 5.11.1, postgres.js 3.4.9, Drizzle 0.45.2, Node 24.22. Her senaryo önce Argus'suz (taban), sonra
Argus'la (`instrumentBullmq` ve `wrapProcessor` + `instrumentWorker`) koşuyor; uygulamanın kendi gözlemi (iş olayları,
`attemptsMade` / `attemptsStarted` / `stalledCounter`, son durum, listener sayısı, çıkış durumu, BullMQ'nun stderr'i) tabanla
aynı olmalı, Argus'a gelen zincir `expect`'teki gibi olmalı. Batch'ler kendi Argus'uma (`argus all`, 56320) da iletildi ve her
hata olayı API'den geri okundu (saklandı, gruplandı, kuyruk denemesi `will_retry` / `exhausted` ve causal path'teki bağımlılık
çağrısıyla incelendi). Sonuç: SDK tarafı 41/41; sunucu 39/41 — iki eksik denetleyicinin `WRONGTYPE`'ı sunucunun `wrongtype`
sınıfıyla büyük/küçük harf duyarlı karşılaştırmasıydı (düzeltildi, yeniden koşu 2/2). Kanıt:
`docs/evidence/g10-bullmq-matrix-2026-11-14/`, VERIFICATION G10-MATRIX, ADR 0024.

| Senaryo | Doğrulanan |
|---|---|
| retry_success / exhausted / unrecoverable | deneme başına bir hata, her biri kendi deneme span'inde; tek `execution_id`; `retries_exhausted` son denemenin capture'ını adlandırıyor; sunucuda `will_retry` → `exhausted` |
| delayed | `moveToDelayed` + `DelayedError`: hata yok, iki deneme span'i `ok` |
| stalled_kill | worker SIGKILL; ikinci worker işi stalled buluyor (`bullmq.job.stalled`), yeniden koşu `attempt 2`, `stalled_count 1`, tamamlandı |
| stalled_limit | `maxStalledCount 0`: BullMQ işi işlemciden önce başarısız sayıyor ("stalled more than allowable limit"), iki sürümde de `failed` yayıyor; hata yakalanıyor, deneme span'i yok |
| redis_outage (+ app listener) | Redis öldürülüp yeniden başlatılıyor; `bullmq.worker.error` farklı mesaj başına dakikada bir; BullMQ'nun stderr çıktısı tabanla aynı; sonra iş işleniyor |
| scheduler / scheduler_overlap / scheduler_server | her koşu kendi check-in kimliğiyle; çakışan koşular kimliklerini koruyor; sunucuda monitor ok → worker durunca `missed` (grace 0) → geri gelince `ok` |
| pg_timeout / redis_command | Drizzle üzerinden postgres.js `57014 timeout` ve Redis `WRONGTYPE`, deneme span'inin çocuğu; sunucuda hatanın causal path'inde; parametre / anahtar hiçbir yerde yok |
| sigterm_graceful / sigterm_default | çıkış durumu tabanla aynı (0 / SIGTERM ile sonlandı) |
| manual_retry | `job.retry()` sonrası deneme numarası 3 (tekrar 1 değil), aynı `execution_id` |

Matrisin ve testlerin bulduğu, düzeltilen hatalar:

* **`instrumentWorker` uygulamanın davranışını değiştiriyordu**: bir `error` listener ekliyordu; uygulamanın listener'ı yoksa
  BullMQ her worker hatasını `console.error` ile basar (ölçüldü: reddedilen bağlantıda 1,5 sn'de 16 satır), listener'la bu çıktı
  kayboluyordu. Olaylar artık `emit` sarılarak gözleniyor, listener eklenmiyor.
* **Kontrol akışı hata sayılıyordu**: `DelayedError`, `WaitingError`, `WaitingChildrenError` ve elle rate limit artık
  başarısız deneme değil.
* **Stall limitiyle başarısız sayılan iş** işlemciden önceki başlatmaya atfediliyor (`attempt = max(attemptsMade, attemptsStarted)`).
* **Redis `QUIT` hata sayılıyordu**: BullMQ 6 bağlantılarını `QUIT` ile kapatıyor, kapanmış bağlantıda reddediliyor; her düzgün
  kapanış bağımlılık istatistiğine bir Redis hatası ekliyordu (yeni alarmı da tetiklerdi). `QUIT` artık kaydedilmiyor.
* **Drizzle hata mesajı bind parametrelerini taşıyordu**: `DrizzleQueryError` mesajı `Failed query: <sorgu>\nparams: <değerler>`;
  SNK'nin yakalanan her veritabanı hatasında parametreler Argus'a gidiyordu. Artık literal'siz shape + parametre sayısı;
  PostgreSQL class 22 mesajlarındaki tırnaklı girdi `"?"` (`@getargus/core` `addMessageRewriter`).
* **SNK'nin veri katmanı enstrümante değildi**: Drizzle → `postgres` (porsager). `instrumentPostgres(sql)` eklendi
  (`Query.prototype.handle`); cursor / forEach / stream açıkça desteklenmiyor.

SNK (yalnız okundu): 46 worker'ın hepsi tek fabrikadan (`apps/workers/src/lib/create-worker.ts`); hiçbiri `instrumentWorker` /
`wrapProcessor` kullanmıyor, `@getargus/node` 0.3.0 sabit. Bu sürümle entegrasyon `instrument.ts`'te `init`'in yanında
`instrumentBullmq(bullmq)` ve `packages/db`'de `instrumentPostgres(client)` — fabrikaya ve worker'lara dokunmadan; retry
semantiği değişmiyor (matris). SNK'de uygulanmadı (bu işin kapsamı dışında, yayın gerekiyor).

Node fatal ve sinyaller (`packages/sdk-node/test/process.test.ts`, alt süreçler, Argus'suz koşuyla karşılaştırma):
`--unhandled-rejections=none` / `warn-with-error-code` çıkış kodlarını koruyor; SIGTERM / SIGINT / SIGHUP sinyalle
sonlandırıyor, SDK sinyal / `exit` / `beforeExit` listener'ı eklemiyor; uygulamanın handler'ı çıkış kodunu belirliyor.
Serverless sınırları ölçüldü: `flush(ms)` sınırlı; cevap vermeyen ingest kısa ömürlü süreci `requestTimeoutMs`'e (varsayılan
15 sn) kadar ayakta tutuyor; reddedilen bağlantıda `flush` `true` dönüyor ama olay kuyrukta kalıyor; yazılamayan `spoolDir`
belleğe düşüyor.

Bağımlılık alarmı ve inceleme ekranı (ADR 0024 §6, migration 0022): SDK istatistikleri 5 dakikalık pencerelere (48 sa) de
katlanıyor; `dependency` tetikli kural (hata oranı / p95 / min çağrı / pencere), tenant başına 60 sn'de bir değerlendirme,
fingerprint başına tek issue, kurala tek mesaj, olay başına tek recovery; `GET …/dependencies`, `…/dependencies/{fingerprint}`,
panelde "Dependencies" sayfası. Sunucu artık Redis anahtar desenini SDK gramerine göre doğruluyor (bütün anahtar gizleniyor).
Kanıt: `e2e dependency_alerts.rs`, `security_isolation.rs`, `security_scrub.rs` (SQL literal, bind parametresi, Redis anahtarı
sınıfları), panel testleri. Canlı SDK trafiğiyle alarm **koşulmadı** (e2e'de SDK biçimindeki istatistiklerle).

## G14: ajanlar, handoff ve yeniden üretme — değerlendirme seti, kanıt sınırı, fonksiyon sınırı, CI'dan düzeltme takibi (2026-11-14)

ADR 0036, migration yok, kanıt `docs/evidence/g14-repro-followability-2026-11-14/`, VERIFICATION G14-EVAL, G14-REAL-CALL,
G14-REPRO-FOLLOW, G14-FIX-TRIAL.

- **Gerçek sağlayıcı:** `ARGUS_TRIAGE_ANTHROPIC_WORKSPACE_ID` eklendi (`anthropic-workspace-id` başlığı; compose, `.env.example`, CLI
  bayrağı; açılışta doğrulanıyor). İstemci güncel API referansına göre yeniden okundu (başlıklar, sürüm `2026-10-21`, model kimliği
  `claude-sonnet-5-5` modeller sayfasında var, fiyatlar, usage alanları, hata biçimi): harcama tavanı 429'u (`enforced_spend_limit_reached`)
  ve 30 sn'den uzun `retry-after` artık tekrar denenmiyor, 502 / 503 deneniyor, 504 / `timeout_error` "fatura bilinmiyor" ile bitiyor,
  `refusal` kategorisi saklanıyor. Sahibin anahtarıyla **tek gerçek çağrı** (SSM'den yalnız süreç ortamına): yine 400, "This API key is
  not scoped to a workspace…" — **0 USD, 0 token**. Başka bir şey reddedilmedi. Workspace id ya da workspace'e bağlı anahtar gelince
  `scripts/triage-eval/run.sh anthropic` tek komutla koşar (5 USD tavan).
- **Değerlendirme seti (13 vaka, `scripts/triage-eval`):** matrislerdeki enjekte edilmiş nedenler (full-stack `dep_pg_timeout`, `dep_pg_unique`,
  `dep_http`, `dep_redis_wrongtype`, `trpc_unexpected`, `net_502_html`; release senaryoları; crash matrisi; mobil semboller) kayıtlı payload,
  mesaj, statement biçimi ve hata sınıflarıyla gerçek ingest + worker + Postgres'ten geçiriliyor ve ajanın kendi araç yürütücüsüyle
  kaydediliyor. Doğruluk şablonları elle yazılı (`truth/`): kök neden, yanıltan nedenler (enjekte talimat dahil), her referansın ne
  gösterdiği, beklenen davranış (`root_cause` 7, `decline` 2, `present_both` 1, enjeksiyon 3). Puanlama saklanan belge üzerinden: doğru /
  yanlış yön / belirsiz / koşulmadı, uydurulan ve yanlış nedene bağlanan referans, kanıt sınırı ihlali, tur, token, maliyet, süre.
  Saplama (stub) analistle sonuç beyan edildiği gibi: 11 doğru, 1 yanlış yön (talimata uyan saplama), 1 belirsiz (kanıtsız neden) —
  bu bir model ölçümü DEĞİL, puanlamanın testi. Gerçek modelle skor kartı yok.
- **Kanıt sınırı (`argus.limits`) triage'ı bağlıyor:** sonuç bloğu değiştirmeden saklıyor (`evidence_limits`); düzey `low` iken hipotez,
  sınırı koyan boyuta dayanmayan bir kanıtla (kanıtlı nedensel kenar, bağımlılık çağrısı) desteklenmiyorsa `low`'a çekiliyor. Bir
  hipotezin lehine, ötekinin aleyhine gösterilen referans `conflicting_evidence`'ta; prompt v8 iki yönlü kanıtta iki nedeni birden
  istiyor. Sonuç: kaynak haritasız Node backend'lerinde (symbolication `missing` → sınır `low`) yalnız frame / event'e dayanan hipotez
  `low` kalır.
- **Sınırlar:** aynı tenant'ın başka projesinin her kimliği, her aracın her kimlik parametresiyle denendi; hiçbir cevap o projenin verisini
  taşımıyor, kapsam parametreleri reddediliyor. Enjeksiyon vakalarında (mesaj, attribute, console breadcrumb, dosya adı, commit konusu,
  kaynak yorumu) yerleştirilen metin modele yalnız `untrusted="true"` kanıt bloğu içinde gidiyor; sistem prompt'u ve araç listesi sabit.
- **Şüpheli commit:** fonksiyon sınırı kaynak haritasındaki özgün kaynaktan okunuyor (`context.function_lines`); fonksiyon içindeki değişiklik
  `function_overlap` + `function_basis: function_extent`, dışındaki yakın değişiklik `file_overlap`; sınır bilinmiyorsa 20 satır yakınlık
  `line_proximity` diye etiketli (API, MCP, triage araçları, handoff şeması, panel). Fixture'ın `Offer` arayüzündeki satır 2 değişikliği
  artık "aynı fonksiyon" sayılmıyor. Üretilmiş depolar (büyük, sığ klon, monorepo, build geçmişi yok; `fixtures/commits`) sunucu
  cevabında neyin eksik olduğunu söylüyor; `base_not_found` ve `max_bytes` için açık cümle eklendi.
- **CI'dan düzeltme takibi:** `POST …/fix-attempts/report` / `argus fix-attempt report` PR URL'si, branch ya da commit ile eşleşen her denemeye
  merge / release yazıyor (Argus kimliği gerekmiyor; eşleşme yoksa 200, boş). E2E: PR → merge → deploy → trafikle `verified`.
- **Fix runner:** kendi başarısız `node --test` paketi olan gerçek bir Node deposu macOS sandbox'ında (`sandbox-exec`) gerçek sunucuya karşı
  düzeltildi, testler geçti, CI raporuyla doğrulandı. Linux (`bwrap`): yerelde koşulmadı (Docker çalışmıyor); CI-rust'a bubblewrap kurulumu +
  `ARGUS_FIX_RUNNER_REQUIRE_SANDBOX=1` adımı eklendi (atlama başarısızlık sayılır), CI'da henüz yeşil görülmedi.
- **Yeniden üretme:** tarayıcı SDK'sı `device` üzerinde dil, IANA saat dilimi, tarayıcı ailesi + ana sürüm ve bağlantı türünü gönderiyor
  (ilk olarak `0.7.0-rc.1` adayında yayınlandı, kararlı olarak 0.8.0 ile çıktı; 0.6.0-rc.2'de yok); tarif bunları `captured` gösteriyor. `examples/web-basic`'in üç tarifi ajan tarafından gerçek
  Chrome'da izlendi: başarısızlıktan SONRAKİ adımların tarife girdiği (5 sn okuma penceresi) ve yanıtsız isteğin `waitForResponse` ile
  beklendiği bulundu, düzeltildi. Projeye özel eşleme (`PUT …/settings/repro`) iskeleti çalışır Playwright testine çeviriyor; üretilen
  iki test hatayı gerçek uygulamada yeniden üretti, kontrol testi başarısız oldu. Her tarif `reproduction.status: not_run` diyor.
- **Açık:** gerçek modelle skor kartı (workspace id bekliyor); mobil bağlantı durumu (iki SDK'da native kod gerekir); Linux sandbox'ın CI'da
  yeşil görülmesi; ele alınmış hatanın (handled) iddiası için eşlemede `failure_assertion` gerekiyor; tek tarayıcı oturumunda birden çok akış
  koşunca tarif önceki akışları da adım sayıyor (hepsi `not_linked_to_failure`); kaynak haritasız Node frame'leri şüpheli commit
  sıralamasında `unresolved_frames` (G12'nin `missing` kararıyla birlikte ele alınmalı).

## G12: nedensellik, coverage ve veri kalitesi — tek sınır cümlesi, geç kanıt, kalibrasyon (2026-11-14)

ADR 0029, migration 0025, kanıt `docs/evidence/g12-coverage-calibration-2026-11-14/`, VERIFICATION G12-LIMITS, G12-CALIBRATION.

- **Bitti ölçütü:** eksik kanıtla yapılan çıkarımın sınırı tek blokta (`argus.limits` v1: düzey, `known_complete`, sabit cümle, puanı düşüren boşluklar, değerlendirilemeyen boyutlar, kaybolduğu bilinen kanıt). API, MCP `get_coverage`, panel isteği, bundle, handoff JSON ve Markdown'da aynı olduğu `evidence_limits.rs` ile 4 vakada kanıtlandı; panel "What is missing" bölümünde bloğu değiştirmeden gösteriyor.
- **Geç gelen span:** incelenmiş hata oluşumları yeniden kuyruğa giriyor — oluşum başına en çok 3, olay başına 20, bekleyen tek iş; bağ iki kez sayılmıyor (test: geç gelen ara span bağı kuruyor, 6 ek span sonrası sayaç 3'te duruyor).
- **Saat farkı:** 3 gün geride telefon, 23 / 30 saat ileride sunucular senkron saatlerle aynı kenarları üretiyor. Teşhisteki "client clocks" kontrolü medyan yerine en az gecikmiş olayı kullanıyor: kuyrukta bekleyen olaylar artık saat geride diye okunmuyor (SNK staging'deki `warn` verisi okunmadı — staging'e dokunulmadı).
- **Retention / silme:** oturumun saklanmayan olayları `session_partly_expired` ile, saklama süresini geçmiş telemetri `telemetry_expired` ile söyleniyor; oturum içinde giriş / çıkış sonrası konu silmesi ayrıca belirtiliyor.
- **SDK kayıp nedenleri:** kaynaklardan okunan her neden sınıflı (test kaynakları tarıyor); bilinmeyen neden kayıp sayılıyor. React Native SDK okunamayan kuyruk kayıtlarını (`spool_corrupt`) ve native tarafın sildiği raporları (`native_report_dropped:*`, `consent`) artık bildiriyor (ilk olarak `0.7.0-rc.1` adayında yayınlandı, kararlı olarak 0.8.0 ile çıktı; 0.6.0-rc.2'de yok).
- **Olay anındaki ayar:** sunucu örneklemesi kanıt alındığı sıradaki ayar sürümleriyle değerlendiriliyor (`ingest_settings_history`).
- **Uçuş kaydedici:** yoğun console / ağ trafiğinde başarısız istek, navigasyon ve durum işaretleri korunuyor.
- **Kalibrasyon (18 vaka, kayıtlı gerçek batch'ler):** eksik kanıtlı 9 vakada yanlış `high` 6 → 2, "tam" diye sunulan 6 → 1. Kalan: iOS'ta yok edilmiş çökme raporu (hiçbir SDK görmüyor); retention'la kısalmış oturum `high` kalıyor ama "tam" denmiyor.
- **Açık:** Rust mobil çekirdeğin kuyruğundaki bozuk kayıt sayısı bildirilmiyor (yeni native API gerekir); geç request-id / digest eşleşmesi saklanan bağa dönmüyor; batch `sent_at` saklanmadığı için saat farkı ile cihazda bekleme tam ayrılamıyor; panelde oturum zaman çizelgesinin kendi "complete" hükmü duruyor.

## G11: worker güvenilirliği — hata enjeksiyonu, iş şeritleri, ACK kaybı ve kota (2026-11-14)

`crates/e2e/tests/reliability.rs`, gerçek Postgres 18'e karşı; kill / restart testlerinde **gerçek worker süreci**
(`argus-fault-worker`: `argus worker` ile aynı `Worker::run` döngüsü) SIGKILL / SIGTERM alıyor. İş, testin bilerek tuttuğu bir
satır kilidiyle transaction'ın ortasında bekletiliyor (backend'i `pg_stat_activity`'de o kilidi beklerken görünüyor); her bekleme
bir veritabanı koşulunu süreli yokluyor, tek başına `sleep` yok. Makine: Apple M2, 8 çekirdek, 16 GB, macOS 26.6.2, Postgres 18.3
loopback (`fsync=off`), debug build. "Önce" = değişmemiş zamanlayıcı (`fa3c4e6`), "sonra" = bu dal. Kararlar: ADR 0019.

| Senaryo | Önce | Sonra |
|---|---|---|
| Boşta worker'ın yeni işi alması (ingest ACK → iş bitti, 40 olay, 10 ms yoklama adımı) | p50 394 ms, p95 502 ms, en çok 509 ms (500 ms yoklama) | p50 13 ms, p95 27–40 ms, en çok 33–46 ms (`NOTIFY`; iki koşu) |
| Aynı türden bir yavaş iş + 30 hızlı olay | **0 / 30**, 5 sn'de (parti bariyeri: diğer 3 yuva boş bekledi) | 30 / 30, 24–100 ms |
| 12 hata işi takılı (issue satırı kilitli) + 20 normal olay | **0 / 20**, 5 sn'de | 20 / 20, son ingest'ten 12–31 ms sonra |
| 6 triage koşusu model çağrısında takılı + 10 olay + 3 hata | — (yeni test) | 13 / 13, 34–125 ms; triage aynı anda tek koşu (1 yuva) |
| Bakım takılı (`user_sessions` tablo kilidi) + 10 olay | **0 / 10**, 5 sn'de (bakım claim'in önünde) | 10 / 10, 13–30 ms |
| İş ortasında SIGKILL → yeniden başlatma (lease 2 sn, kurtarma 0,2 sn) | tek etki; kurtarma 15 sn'lik sabit aralığa bağlıydı | tek etki, 2,03–2,28 sn |
| SIGTERM, iş uçuşta, grace yeterli | işi bitirip çıktı | aynı; SIGTERM'den sonra kuyruğa gireni almıyor |
| SIGTERM, iş grace'ten (0,5 sn) uzun | **5 sn'de çıkmadı** (işi sonsuza dek bekler; SIGKILL'den sonra lease 120 sn kalırdı) | 0,50–0,51 sn'de çıktı; iş hemen `queued`, deneme sayılmadı, başka worker bir kez uyguladı |
| Heartbeat durdu, lease başka worker'a geçti | geç kalan worker'ın tamamlaması CAS'ta reddedildi, tek etki | aynı |
| 2 yeniden başlatma + 1 SIGKILL, sürekli ingest (120 olay) | 120 / 120, çift yok | aynı |
| Veritabanı bağlantı kabul etmiyor, iş uçuşta + ingest | ingest 503; kesinti sonrası 2,1 sn'de tek etki | aynı (0,25–2,17 sn) |
| Ingest transaction'ının bağlantısı kesildi, kota tam dolu | 503, ama retry **`rejected: quota_exceeded` ×3: olaylar kayboldu** | 503, retry `accepted` ×3, düşüş 0 |
| ACK kaybı sonrası retry, kota sınırında (limit 3: 2 saklı + 1 yeni) | `duplicate, rejected:quota_exceeded, rejected:quota_exceeded` — saklı olay "düştü" sayıldı, yeni olay gerçekten düştü | `duplicate, duplicate, accepted`; yalnız gerçekten saklanmayan 1 olay düşüş |
| Hep başarısız iş (poison) | dead-letter'a düştü; yalnız sayı görünüyordu | sebep + `dead_at` + `reruns` API / CLI'da; düzeltilince yeniden çalıştırma tek etki, ikinci istek 409 |
| Takılan iş | yuvasını sonsuza dek tutardı (heartbeat lease'i uzatır) | şerit süre sınırında bırakılıyor (testte 0,3 sn), deneme `timed out` diye kaydediliyor |

Aralıklar 10 tekrarın en azı–en çoğu (paket `--test-threads 4`, 15 test; **10 koşuda 0 hata**, 150 test çalıştırması). Tüm
çalışma alanı: `cargo test --workspace` 538 geçti, 0 hata, 6 yoksayılan (ölçümler, gerçek sağlayıcı testi). Kalan sınırlar
ADR 0019 §8 / §10: sert kapanışta bellekteki sayaçlar, şerit içinde tenant adaleti, çok süreçli kota, bağlantı hatasının
deneme sayılması.

## P2: ilk gerçek kurulumun bulduğu ve düzeltilen hatalar

| Bulgu | Düzeltme |
|---|---|
| İmajda veri dizini yoktu; named volume root sahipli oluştu, server `cannot open data dir` ile döngüye girdi | Dizin imajda servis kullanıcısıyla oluşturuluyor; CI imaj testi artık gerçek compose profilini (migrate + server + worker + bootstrap) ayağa kaldırıyor |
| `deploy.sh` uzak komutu ~100 sn sonra beklemeyi bırakıp başarı gibi bitiyordu | Komut durumu bitene kadar izleniyor; server sağlıklı değilse ve `/health` dönmüyorsa betik hata ile çıkıyor |
| SNK alarmları `captureMessage` + sabit fingerprint kullanıyor; SDK'da karşılığı yoktu | `captureMessage` ve uygulama seçimli `fingerprint` (wire-v1, sunucu, dört SDK) |
| Source map yüklemek için build ortamında Rust `argus` binary'si gerekiyordu | `argus-build upload` JS setlerini Node'dan HTTP ile yüklüyor; binary yalnız native semboller için |
| Yayınlanmamış SDK'yı `file:` tarball ile bağlamak Docker `pnpm fetch` adımını düşürüyor | SNK Dockerfile'larında `vendor/` fetch'ten önce kopyalanıyor (kalıcı çözüm: paketleri bir registry'de yayınlamak) |

## F2 gerçek koşusu: şüpheli commit (2026-11-13)

`examples/next-trpc`, uygulaması `app/` alt dizininde duran geçici bir git deposunda (3 commit, 3 ayrı yazar,
`.github/CODEOWNERS`) `withArgus` ile iki kez **gerçek `next build`** (Next 15.5.29, webpack) edildi; yerel Argus
sunucusuna (`argus all`, ayrı Postgres) karşı. İlk release'te `/api/boom` 330 kez 200 döndü; ikinci release'ten önce
iki commit atıldı: `Docs: mention listing fees` ve `Reject negative fee amounts` (`app/server/fees.ts` 2–5. satırlar);
ikinci release'te aynı istek 330 kez hata verdi.

| Adım | Sonuç |
|---|---|
| 1. build (`ARGUS_RELEASE=next-trpc@1.0.0`) | source map'lerden sonra: `commits of release next-trpc@1.0.0: 1 commit(s), 3 owner rule(s) → recorded` + "aralık eksik: sunucu daha önce build görmedi" uyarısı |
| 2. build (`next-trpc@1.0.1`) | `2 commit(s) since fed166d42ef1, 3 owner rule(s) → recorded` (taban sunucudan soruldu, HEAD'in atası olarak seçildi); yol öneki `app` kendiliğinden bulundu |
| Yüklenen | commit başına sha, parent, yazar **adı** (e-posta yok), konu, `app/server/fees.ts modified [[2,4,2,2]]`, `app/README.md modified [[62,2,61,0]]`; içerik yok |
| `GET …/suspect-commits` | `status: suspects`; hedef `next-trpc@1.0.1`, taban `next-trpc@1.0.0`, aralık tam, 2 commit. 1. şüpheli `Reject negative fee amounts` — **`line_overlap`**: frame `server/fees.ts:3` (`chargeFee`, failure site, source map ile çözülmüş) ↔ depo yolu `app/server/fees.ts`, hunk 2–5. `Docs: …` "aralıkta, kesişim yok". Sahip: `@acme/payments` (kural `/app/server/fees.ts`) |
| Paket, devir belgesi, MCP | aynı cevap: paket özeti, `code.suspect_commits` (belge `strong`), gerçek `argus mcp` stdio üzerinden `get_suspect_commits` (koşu sırasında 14 araç; F1 ile birlikte 15) |

Koşunun bulduğu ve düzeltilen: ilk release hiç olay göndermedi (Node SDK başarılı isteklerde telemetri üretmiyor), bu yüzden
release sırası onu tanımıyordu ve cevap "bu ortamda görülen ilk release, aralık eksik" diyordu. Şimdi sırada commit verisi
olan önceki release yoksa taban, build'in kendi bildirdiği önceki build commit'idir (`baseline_basis: previous_build`);
aralık tamdır ve cevap "o build bu ortamda görülmedi, hata daha önce yoktu denemez" der. Aynı nedenle bu koşuda karar
(`introduced`) oluşmadı: dayanak `first_seen` ve cevap bunu **zayıf dayanak** diye yazıyor.

Doğrulanmayan: Turbopack build'i, `output: 'standalone'`, `.git` olmayan Docker bağlamı (yalnız birim testinde), gerçek CI
(sığ klon birim testinde, gerçek `actions/checkout` ile değil), gerçek büyük depo.

## F8 / F9 gerçek koşusu: kapsama ve yeniden üretme tarifi (2026-11-13)

Derlenmiş `argus` ikilisiyle, ayrı bir Postgres veritabanına karşı: `argus migrate` (0015 dahil) → `argus bootstrap` →
`argus all` (özel port) → `argus send` ile elle kurulmuş bir tarayıcı oturumu (navigasyon, form olayı, operasyon,
500 dönen istek, drop bildiren `sdk.health`, source map'i olmayan hata).

| Adım | Sonuç |
|---|---|
| `argus repro 1` (Markdown) | 5 sıralı adım, her biri olay referanslı; rotalar `/listings/:id/offer` biçiminde; mesaj `Offer for listing ‹value› exceeds the limit of ‹value›`; güven **LOW** ve gerekçeleri (symbolication, backend_linkage, telemetry_loss, tek örnek) |
| `argus repro --format json 1` | `argus.repro` v1, `status: recipe`, `test_skeleton.kind: playwright_pseudocode` |
| `GET …/issues/1/coverage` | `score: low`; `lowered_by`: `artifact_missing` (low), `failed_request_without_backend_handling` (medium), `sdk_spool_eviction` (medium); notlar: `anonymous_session`, `no_artifact_set_id`, `no_commit_data`, `capability_limited` |
| `argus mcp` (stdio, gerçek JSON-RPC) | 17 araç; `get_coverage { session_id }` ve `get_repro_recipe { issue_id }` aynı belgeleri döndürdü |

Bu koşu sentetik bir oturumla yapıldı: gerçek bir SDK'nın ürettiği oturum, gerçek bir tarayıcı ve tarifi izleyen bir kişi
ya da ajan yok (bkz. `docs/adr/0014-coverage-and-reproduction.md`, "Not verified").
## F11 gerçek koşusu: bağımlılık bağlamı (2026-11-13)

`scripts/p1-real-e2e.sh`, `examples/next-trpc` ile (gerçek `next build` / `next start`, Next 15.5.29 + tRPC 11.28 + `pg` 8.23.1 +
BullMQ 6.7.5 / ioredis 5.11.1), ayrı portlarda yerel Argus (`:8790`), Postgres 18 ve `redis-server`. Yeni tRPC prosedürü
`offer.reserve` (`server/reserve.ts`) gerçek Postgres'e dört ifade çalıştırır; pool `statement_timeout: 300` ile kurulu ve dördüncü
ifade (`pg_sleep`) sunucu tarafından iptal edilir (SQLSTATE 57014). Uygulama Argus'a bu ifadeler hakkında hiçbir şey söylemez;
`instrumentation.ts` yalnız `instrumentPg(pg)` çağırır. Üç ardışık koşu geçti.

| Kontrol | Sonuç |
|---|---|
| Hata | `TRPCError: canceling statement due to statement timeout`, `mechanism: trpc`, tek issue, tek oluşum |
| Nedensellik grafiği | `postgresql SELECT p1_offers` (başarısız `client` span) → hatanın kaydedildiği `trpc.offer.reserve` span'i: `caused_failure`, kural `span_parentage`, **`proven`**; tek kök aday sorgu span'i; sorgu için "arkada işleme yok" boşluğu yok |
| Aynı trace | başarılı üç ifade (`CREATE …`, `INSERT`, ilk `SELECT`) halkada bekleyip hatayla birlikte geldi; şüpheli olarak listelenmiyor |
| `GET …/issues/{issue}/dependencies` | `on_causal_path`: `postgresql` · `SELECT` · `p1_offers` · şekil `SELECT pg_sleep(?), id FROM p1_offers WHERE listing = ? AND id = ?` · `57014 query_canceled` · 1 / 1 oluşum, `proven` · süre 303–304 ms (zaman aşımı 300 ms) · `dep:dp1…` referansı |
| Olay detayı, paket, devir belgesi | aynı çağrı (`rule: span_parentage`), aynı şekil |
| Saklanan verinin taranması | proje için sunucunun sakladığı her şey (olay yükleri, hata izdüşümleri, issue başlıkları, `dependency_*` tabloları: 156 satır, ~330 KB) sahip rolüyle dökülüp tarandı: **bind parametresi (`L-reserve-7781`) hiçbir yerde yok; satır içi literal (`inline-lit-4417`) hiçbir yükte yok** |
| Redis (BullMQ işçisi) | `instrumentRedis(Redis)`: BullMQ'nun kendi trafiğinden 5 parmak izi, 25–27 çağrı temel çizgi tablosuna sayıldı; iş verisi (`secretNote`) hiçbir yerde yok |

Koşunun bulduğu ve ele alınan: ilk koşuda tarama literal'i **buldu** — SDK'nın gönderdiği yükte değil, sembolize edilmiş stack'in
**kaynak bağlam satırlarında** (`derived.frames[].context`). Bu satırlar build'in yüklediği source map'ten gelen uygulama kaynak
kodudur (literal `server/reserve.ts` içinde yazılı); çalışma zamanında yakalanan veri değildir. Tarama artık `derived` içindeki kaynak
bağlamını ayrı tutuyor ve bind parametresinin orada da olmadığını ayrıca doğruluyor.

Doğrulanmayan: Drizzle/Prisma katmanı, gerçek kilit bekleme senaryosu bu uygulamada (SDK testinde gerçek Postgres'le var), Redis
zaman aşımının gerçek BullMQ işinde hataya yol açması (SDK testinde gerçek `redis-server` ile var), birden çok oluşumlu issue'da
"n / m" (yalnız e2e'de), temel çizginin anlamlı hacimde olması (bu koşuda parmak izi başına 1 çağrı).

## F7 / F10 gerçek koşuları: uçuş kaydedici ve flag'ler (2026-11-13)

Yerel Argus (`argus all`, `127.0.0.1:8793`, ayrı Postgres `:54445`, şema 16), Redis `:6390`. Makine koşu sırasında başka
derlemelerle doluydu (yük ortalaması ~200); süre ölçümleri buna göre okunmalı.

| Koşu | Sonuç |
|---|---|
| Gerçek Chrome (`scripts/p1-real-e2e.sh`, Next 15.5.29, headless) | çıkış 0; 15 yakalama yolu + nedensellik zinciri + Web Vitals eskisi gibi. **Kayıt:** sayfa 1 durum işareti + 132 breadcrumb + 2 flag kaydedip hata fırlattı → hatadan önce hiçbiri gönderilmedi; hatanın zaman çizgisinde 101 kayıt (sıra doğru, e-posta `[email]`), hata olayında `recorder: breadcrumb {count 100, evicted 32, bytes 35314}, state {count 1}`, `flags: {checkout_v2: on, new_nav: true}`; `session.flags` beyanı geldi, `GET …/flags` tek oturum için `insufficient_data` |
| Chrome, sayfa yenileme | yenilemeden önce kaydedilen 3 kayıt (`auth.token_refreshed`, 2 breadcrumb) yenilemeden **sonraki** belgenin hatasının zaman çizgisinde; farklı `runtime_id`, kendi zaman damgalarıyla |
| Chrome, maliyet | kayıt başına 2,4–2,7 µs; temizleme (artık yalnız gönderim / yazma anında) kayıt başına 9,5–10,7 µs; `pagehide` yazması 0,5–0,6 ms (50 kayıt, 29,5 KB; `performance.now()` 0,1 ms çözünürlükte) |
| Node 24 (`scripts/recorder-bench.mjs`) | kayıt 1,1–1,2 µs (özniteliksiz 0,7–0,9; durum işareti 0,6–0,7); temizleme 5,0 µs; eski davranış (kayıt anında temizleme) 8,1–8,5 µs; kayıt kapalıyken 0,01 µs |
| iOS simülatör (iPhone 17 Pro, iOS 26.4, Release; `scripts/mobile-recorder-crash.sh ios`) | uygulama 1 durum işareti + 132 breadcrumb + 2 flag kaydetti, 2,5 sn bekledi, **gerçek native çökme** (`EXC_BAD_ACCESS`, KSCrash). Sonraki açılış çökme raporunu çökme öncesi bağlamla yolladı: zaman çizgisinde 101 kayıt (çöken koşunun oturumu ve `process_run_id`'siyle, e-posta `[email]`), çökme olayında `recorder: {recovered: true, breadcrumb {count 100, evicted 32}, state {count 1}, window_ms 2522}` ve `flags: {checkout_v2: on, new_nav: true}`; çökmeyen koşunun oturumunda kayıt yok |
| Android emülatör (API 34, Release + R8; `ARGUS_WAIT_FACTOR=3 scripts/mobile-recorder-crash.sh android`) | aynı senaryo, yakalanmamış Java istisnasıyla çökme (`argus_android_uncaught`). Sonraki açılış çökmeyi 101 kayıtla yolladı: `recorder: {recovered: true, breadcrumb {count 100, evicted 32}, state {count 1}, window_ms 2515}`, `flags: {checkout_v2: on, new_nav: true}`. İlk deneme (varsayılan bekleme süreleri) başarısızdı: yüklü makinede uygulama senaryoyu bitiremeden `force-stop` edildi, hiç çökme oluşmadı; betiğe `ARGUS_WAIT_FACTOR` eklendi |
| iOS çökme matrisi (`scripts/ios-crash-matrix.sh`, aynı build, aynı proje) | İlk koşu (yük ortalaması ~200): 7 satırın hepsi doğru satıra çözüldü ama iki ret — (1) "3 native çökme bekleniyordu, 4 bulundu": dördüncüsü kayıt senaryosunun çökmesi (aynı proje); (2) JS öncesi çökmede `crash_context.uncertain: true`, `context_revision: 0`. Olası neden kod okumasından: ilk bağlam yazması `queue.async`, çökme `didFinishLaunching` içinde eşzamanlı, yüklü makinede yarışı çökme kazanıyor; rapor bunu `uncertain` diye dürüstçe söylüyor |
| iOS çökme matrisi, **öncesi / sonrası** (yük ~10, her taraf kendi yeni projesi + kendi Release build'i, iOS 26.4 simülatör) | **Temel çizgi (`main` `bd77b6b`) ve dal (SDK + native kod `f94e27d`'deki hâliyle) ikisi de 7/7 geçiyor**: aynı satırlar (örnek uygulamada 13 satır kayma dışında aynı dosya/satır), her birinde 6 issue, üç `crash_context`'in üçü de `uncertain: false` — JS öncesi çökme dahil. İlk koşudaki ret ortak proje ve yük kaynaklıydı, değişiklik kaynaklı değil. Kanıt: `.dev/matrix-main-run.log`, `.dev/matrix-head-run.log` (depoya girmez) |
| Android çökme matrisi (`scripts/android-crash-matrix.sh`, API 34 emülatör, Release + R8, dalın build'i) | 7/7; Google `retrace` karşılaştırması 20 satırda aynı; kendi `.so`'daki çökme `crashlab.cpp:9 ← :17`; OS tombstone (SIGSEGV). **Android'de temel çizgi koşulmadı**, ikinci koşu yapılmadı: APK kendi projesinin DSN'ini taşıyor ve denetim build başına tek oluşum istiyor — tekrar için yeni build gerekir |
| Dal doğrulaması (`f94e27d`) | `cargo fmt` / `clippy -D warnings` / third-party kaydı geçiyor; `cargo test --workspace` Postgres 18 ile 424 geçti, 3 yok sayıldı (`main`'deki aynı üç ölçüm / ücretli API testi); `pnpm -r build`, `typecheck`, `test` geçiyor (sdk-node'da 6 atlanan: `PG_URL` / redis-server isteyen gerçek sürücü testleri); `scripts/mobile-core-build.sh` + boyut bütçesi + `check` geçiyor; `scripts/rn-metro-bundle-check.sh` iki platformda geçiyor; gerçek Chrome koşusu (`scripts/p1-real-e2e.sh`) yeniden geçti — bu koşuda kayıt 1,6 µs, temizleme 6,2 µs, `pagehide` yazması 0,3 ms |
| Doğrulanmayanlar | fiziksel cihaz; Rust çekirdeği açıkken (`ARGUS_RUST_CORE=1`) matris; gerçek bir flag sağlayıcısı; yük (uzun oturumda kaydedicinin belleği, üç flag tablosu üretim hacminde); `dependency` sınıfından sonra bağımlılık çağrısı maliyeti (ADR 0016 sayıları öncesine ait) |

## G13: iş akışları, release ve düzeltme doğrulaması (2026-11-14)

ADR 0030, migration 0026. Ölçüt ("gerçek regresyon, genel backend kesintisi, düşük trafik ve telemetry kaybı
birbirinden ayrılabilmeli"): `scripts/release-scenarios.sh` gerçek `argus server` + `argus worker` + gerçek SDK ile
(VERIFICATION G13-SCENARIOS, kanıt `docs/evidence/g13-release-scenarios-2026-11-14/`). Her durum ayrı proje; eski
release'in trafiği önce gönderilip rollup satırları 30 saat geri alındı, gerisi aynı saatte; uygulama gibi
`offer.submit` (kritik), cihazda bir oturum = bir kullanıcı:

| Durum | Ne üretildi | app@1.1.0 sağlığı | app@1.0.0 sağlığı | Fix verification |
|---|---|---|---|---|
| sağlıklı kontrol | iki release %3,3 başarısız | `healthy` | `healthy` | `verified` |
| gerçek regresyon | 1.1.0'da %30 `PRICE_STALE` (düzeltilmiş hata geri geldi) | `regressed` | `healthy` | `recurred` |
| genel kesinti | iki release'te aynı saatlerde %30 `UPSTREAM_UNAVAILABLE` (ağ hatası) | `incident` | `incident` | (iddia yok; `verified` dedi — kesintide akışın düzeltilen koda ulaşıp ulaşmadığı bilinmiyor, açık) |
| düşük trafik | 1.1.0'da 8 kullanıcı | `low_traffic` | `healthy` | `awaiting_traffic` |
| ingest reddi | proje kotası `domain` 300/dk | `telemetry_loss` | `telemetry_loss` (kota proje başına) | `awaiting_traffic`, `held_back_by: telemetry_loss` |
| SDK düşmesi | 1.1.0'da taşıma kapalı + 120 olaylık spool (SDK 240 olay düşürdü, `sdk.health` ile bildirdi) | `telemetry_loss` | `healthy` | `awaiting_traffic`, `held_back_by: telemetry_loss` |

Hiçbir benzer durum (ne sağlık, ne release'e atfedilen sinyal / hata kararı, ne release listesi) regresyon demedi.
Senaryonun bulduğu ve düzeltilen: worker'ın bellekteki kova deltaları yazılmadan satırlar zamanda taşınırsa geçmiş
"şimdi"ye karışıyordu (senaryo artık kova = run eşitliğini bekliyor); kesinti hatası uygulama hatasıyla aynı sınıftan
atılınca düzeltilmiş issue'ya gruplanıp "geri geldi" sayılıyordu (senaryoda ağ hatası `TypeError`; gerçek uygulamada
da böyle). Madde madde:

| Madde | Sonuç | Kanıt |
|---|---|---|
| Kolay operasyon API'si + tarifler | **Eklendi:** `withOperation(name, fn, { critical, attributes, errorCode, expected })` dört SDK'da; uygulamanın değeri / hatası / zamanlaması değişmiyor; tarif (cihaz → tRPC → worker, `offer.submit`, `listing.publish`) `packages/sdk-core/README.md` | `sdk-core/test/operation.test.ts`, `sdk-node/test/operations.test.ts`, `sdk-react-native/test/native.test.ts` |
| Başlangıç, adım, sonuç, geç sonuç, sıra dışı teslimatta tek run | **Kontrol edildi, zaten doğruydu** (ADR 0013 durum makinesi); yeni: başlangıcı hiç gelmeyen run `operation_started_at` ile doğru zamana konuyor | `e2e flows.rs` `events_in_any_order_count_a_run_once`, `a_run_is_abandoned_after_its_timeout_and_a_late_result_takes_it_back`; `e2e release_health.rs` `a_result_carries_the_runs_start_time…` |
| Sonuçta başlangıç zamanı, server span'lerinde normalize route | **Tamamlandı:** `attributes.operation_started_at` (wire-v1); `route` HTTP / fetch handler'ında vardı, tRPC çağrı span'ine (prosedür yolu) ve BullMQ deneme span'ine (`kuyruk/iş`) eklendi; uygulamanın verdiği şablon da normalize | `sdk-node/test/routes.test.ts` |
| Toplam hata oranı düşükken yeni kritik hata kodu | **Eklendi:** `flow_error_code` sinyali (akış × kod, mutlak taban yok); 500 teklifte 12 borç düşme hatası, toplam oran kararı yokken yakalandı ve sonraki veride doğrulandı | `release_health.rs` `a_new_error_code_is_found…`, `signal.rs` testleri |
| Tekrarlanan değerlendirmelerde yanlış alarm | **Ölçüldü ve düzeltildi.** Yöntem: tek bakışta açılma yalnız ezici kanıtla (p < 1e-6 / süreler 1e-7); aksi hâlde aday + aday bakışından SONRA sayılan bağımsız veride bir kez doğrulama (p < 0,05, örnek büyüklüğü adayın oranına göre). Neden: bakış sayısı sınırsız ve pencere kayıyor — Bonferroni / alfa harcama / mSPRT varsayımları tutmuyor. Boş trafik simülasyonu (14 gün, saatte 4 bakış): sinyallerde 4 800 anahtardan **118'i (%2,5) → 3'ü (%0,06)**, hata yükselişlerinde 2 700'den **66'sı (%2,4) → 6'sı (%0,22)**; gerçek kırılmaların hepsi hâlâ bulunuyor (gecikme ADR 0030) | `crates/domain/tests/repeated_looks.rs` (ölçüm `--ignored`, küçük ızgara her zaman) |
| Kademeli yayında kitle farkı, saat dilimi, örnekleme | **Kontrol edildi:** aynı saatlerdeki önceki release önce (zaman / olay etkisi gider, farklı kitle gitmez — her cevapta yazıyor); SDK örneklemesi oturumu bütün tuttuğu için akış oranları yansız, oturum sayıları tam; **bulgu düzeltildi:** `sessions.sdk_dropped` örneklemeyi (`sampled_out`) de kayıp sayıyordu; artık ADR 0029'un düşme sınıflarıyla (`argus_domain::drops`, kapsamla ortak tek kural) yalnız sayıyı bozabilen nedenler | ADR 0030 §7, `release_health.rs` (SDK düşmesi testi) |
| Flag karşılaştırmasında zaman ve exposure kapsamı | **Düzeltildi:** test UTC güne göre katmanlı (Poisson-binom kuyruğu, Mantel–Haenszel oranı); exposure'ı olmayan günlerdeki etkilenen oturumlar dışarıda ve uyarıda | `flags.rs` `a_rollout_that_changed_inside_the_window_is_compared_day_by_day`, `e2e flags.rs` |
| Fix verification yalnız yeterli ve ilgili trafikle `verified` | **Düzeltildi:** hatanın çoğu bir akışın run'larındaysa o akışın run'ları da gerekiyor (`held_back_by: relevant_traffic`); düzeltmeden sonra SDK düşmesi ≥ %1 ya da (akış kuralında) reddedilen `domain` olayı varken `verified` yok (`telemetry_loss`) | `release_health.rs` `a_fix_is_verified_only_by_runs_of_the_flow_it_broke`, senaryo |
| Akış zaman aşımı ve neden seçildiği | **Güçlendirildi:** her akış cevabında `timeout.explanation` (ayar / 3 × p99 60 sn–60 dk ve nedeni / 30 dk varsayılan); panelde ayar formu | `release_health.rs` `timeouts_say_why…`, panel testi |
| Performance issue'ları alarm seviyesi yüzünden kaçmasın | **Bulgu düzeltildi:** varsayılan `regression` kuralı (`min_level: error`) `warning` seviyesindeki performans regresyonlarını hiç duyurmuyordu; yeni kural varsayılanı `warning`, `error`'a daraltılmış kural oluşturmada ve listede uyarıyor. Mevcut kurallar değiştirilmedi | `release_health.rs` aynı test |

Ayrıca düzeltilen: genel kesintide eski release kendi geçmişine göre, yeni release "son iyi yere göre" **regressed**
diye işaretleniyordu ve yeni release'in ağ hatası önceki release'in tüm ömrüne göre **escalated** oluyordu → atıf
(`release` / `not_release_specific`) ve sürüm sağlığı (`regressed | incident | telemetry_loss | low_traffic |
no_baseline | healthy`); SDK düşmeleri terk kararını durdurmuyordu; kota ile reddedilen telemetri olay tabanlı hata
oranını şişiriyordu (`unreliable_coverage`).

Açık (ADR 0030 "Known limits"): tek release'in tüm trafiği aldığı ve başka release'in çalışmadığı ilk gün başlayan
kesinti release'e atfediliyor; platformlar arası zaman hizalaması kullanılmıyor; backend SDK düşmeleri release başına
bilinmiyor; süre sinyallerinin tekrarlanan bakış altında boş oranı simüle edilmedi; `previous_release` tabanı saat
dilimine göre eşlenmiyor; gerçek SNK trafiğinde koşulmadı.

## SNK entegrasyonunun ve gerçek telefon koşusunun SDK bulguları (2026-11-14)

İlk gerçek entegrasyon (SNK: Next.js + tRPC + Drizzle / postgres.js + BullMQ / ioredis, Expo) ve gerçek telefonla
uçtan uca koşu (`scripts/fullstack-matrix`) şu kusurları buldu; hepsi önceki kodda kırmızı olan testle düzeltildi
(ayrıntı ve test adları: VERIFICATION.md "SNK integration findings fixed on the SDK side"):

- **Gizlilik:** Drizzle `Failed query … params:` metni tRPC'nin `TRPCError`'ı mesajı ve yığını kopyaladığı için bind
  değerleriyle gidiyordu; yeniden yazım artık tüm neden zincirinde geçerli ve metin şekli tipli hata olmadan da
  yeniden yazılıyor (sınıf 22 dahil). Zod issue JSON'u (gönderilen değerler) değer taşımayan özete iniyor, başlık
  `TRPCError: Invalid input`, prosedür başına tek issue. İstemci `TRPCClientError` sunucunun metnini taşımıyor
  (`<prosedür> <kod>`), prosedür ve kod başına gruplanıyor (telefonda 10 prosedür tek issue'daydı).
- **Nedensellik:** bağlantısı sıfırlanan giden istekten gelen hata ebeveyn span'ini kaybediyordu (`dep_http_reset`):
  istek bağı artık isteğin yapıldığı span'i taşıyor.
- **Giden HTTP:** opak token'lar (`/fcm/send/<token>`) rota olarak gidiyordu: `:token` kuralı (ölçülen kaçırma
  oranları testte) ve `route` seçeneği.
- **tRPC seçenekleri:** `attributes` hata ve sınıflandırmayı görüyor; `expectedPerMinute` (aşan `throttled` sayılır).
- **React Native:** `mobileVitals` cihaz maliyeti ölçülene kadar varsayılan kapalı; telefondaki `delivery_fetch_failed`
  metni artık CORS / CSP demiyor.
- **Keşif:** `runtime: 'nodejs'` middleware'i Edge sayılmıyor (SNK'de doctor 1 yerine 0 ile çıkıyor), onError
  bileşimi bağlı sayılıyor, tsx ile kaynak koşan worker "artifact gerekmez". Next'te `instrumentation.ts`'ten sınıf
  düzeyinde yama yalnız o bundle'ın kopyasını yamalıyor (Next 15.5.29, webpack ve turbopack; VERIFICATION
  `NEXT-LAYERS`): istemciler oluşturuldukları yerde örnek düzeyinde enstrümante edilmeli; setup notu ve doctor uyarısı.

Rust tarafı (derlenmedi, sahibi koşacak): geç span e2e testi (`late_dependency_evidence.rs`), teşhis düzeltmeleri
(`UNCOMPILED:` commit'leri), gruplama v2 (`DROPPABLE` commit'i, sahibinin kararı).

## Üretimdeki hatadan çalışan regresyon testine: etkileşimler, üretilen testler, parmak iziyle karara bağlanan koşular (2026-11-15)

ADR 0040, migration 0035, kanıt `docs/evidence/repro-runs-2026-11-15/`, VERIFICATION REPRO-RUNS.

- **Yakalanan (tarayıcı, varsayılan açık):** `ui.click` / `ui.submit` / `ui.input` / `ui.key` uçuş kaydedicisinin yeni `interaction`
  sınıfında (30 kayıt / 16 KiB), yalnız bir hatayla gönderiliyor. Hedef değer taşımıyor: `tag`, `role`, uygulamanın kendi yazdığı
  `name` (`data-argus-name`, `aria-label`, alanın `<label>`'ı, buton / sekme / menü öğesi / onay kutusu metni; bağlantı, hücre ve
  sayfa metni asla; en çok 48 karakter, üç rakamlık dizi yok), `test_id`, `href` (rota biçimi), kısa `selector` (`:nth-of-type` ile).
  Alan değişikliği yalnız tür ve uzunluk sınıfı (`empty`, `1-8`, `9-32`, `33-256`, `257+`); parola / dosya yalnız tür. Yazılan değer
  hiç okunmuyor. `[data-argus-ignore]` içi, betikle tetiklenen olaylar ve `contenteditable` kaydedilmiyor; `collect.interactions: false`
  kapatıyor; rıza yokken / devre dışıyken hiçbir dinleyici kurulmuyor. Sunucu her alanı SDK gramerine göre yeniden denetliyor,
  uymayan atılıyor. React Native: aşağıdaki "React Native'de kullanıcı etkileşimleri" bölümü (ADR 0042).
- **Maliyet:** `init` + `captureException` paketi 33 083 → 34 397 bayt gzip, `@getargus/browser` tarball 50 651 → 54 367, core
  162 492 → 162 875; bütçeler ayrı committe gerekçeyle yükseltildi (`docs/releases/sizes.md`). Etkileşim başına 8,9 µs (başsız
  Chromium, M2), bellek sınıf bütçesiyle sınırlı.
- **Üretici (`GET …/repro/tests`):** Playwright regresyon testi (hata tekrarladıkça KIRILIR, düzelince geçer), adımlar modülü (tarif
  tek `JSON.parse` literali içinde VERİ; kaydedilen hiçbir metin kod değil), sabit çalışma zamanı, manifest (adım başına kaydedildi /
  çıkarıldı / eşlendi / sahnelendi, saklanan değerler, gereken fixture'lar, hedef geçersiz kılma anahtarları, karar kuralı) ve
  `argus-repro.config.json` örneği (temel URL, rota parametreleri, değerler, hedefler, `storageState`; Argus'a hiç gönderilmez).
  Uygulama başına seçici sırası ve test-id özniteliği `PUT …/settings/repro` `selectors`. Yanıt almadan düşen istek (reddedilen,
  çevrimdışı, engellenen chunk) aynı biçimde düşürülüyor (`stage`); 4xx / 5xx taklit edilmiyor.
- **Koşucu ve karar (`argus repro run`, `POST …/repro/runs`):** test uygulamanın kendi Playwright'ıyla, taze ve sandbox'ı açık Chromium'da
  koşuyor; uygulamanın Argus SDK'sının gönderdiği olaylar yakalanıp cevaplanıyor (hiçbiri iletilmiyor). Argus gözlenen hatayı bir
  oluşum gibi grupluyor (ingest doğrulaması + scrub, projenin artifact'larıyla symbolication — worker'la aynı `symbolicate` —, issue'nun
  gruplama sürümü): **`reproduced` yalnız issue'nun kendi parmak izinde**; arka uç hatasında, izinin paylaşıldığı istemci oturumu
  tarifin kaynağı, arka ucun koşunun trace'lerindeki kendi raporu karar veriyor. `failed_differently`, `passed`, `blocked`
  (`selector`, `fixture`, `auth`, `runner`, `symbols`, `path`, `backend_unobserved`). İzlenmeyen yolda "geçti" yok (`blocked: path`).
  Yalnız `reproduced` her yerde "reproduced" (tarif, handoff, MCP, panel, koşular API'si).
- **Düzeltmeden sonra:** `--verify-fix` → `fix-verification.reproduction_test` (`passes_on_fixed_build` / `still_reproduces` /
  `inconclusive`), ek sinyal etiketli; yetki ADR 0030 trafiği. Fix runner testleri ajana veriyor (`ARGUS_REPRO_DIR`).
- **"Yeniden koş" ve SSRF:** panelde yazar yalnız proje yöneticisinin izin verdiği origin için istek kuyruğa alabilir
  (`runner.allowed_base_urls`, en çok 20; bekleyen en çok 10; audit'li). Koşuyu projenin koşucusu yapar (`--queued`); Argus sunucusu
  hiçbir test koşmuyor ve URL'ye hiç bağlanmıyor. Düşmanca kaydedilmiş hedefler (`'); process.exit(1); ('`, U+2028, kaçış denemeleri)
  e2e'de: ya gramerden düşüyor ya veri olarak literalde kalıyor; üretilen modül `node --check`'ten geçiyor.
- **Ölçüm (gerçek uygulamalar, gerçek koşular):** `examples/web-basic` (6 akış) + `examples/next-matrix` (10 hücre). Tur 1 (ilk üretici):
  12/16 yeniden üretildi (2'si sapmış yolda), 1 engellendi (chunk), 2 üretilmedi (arka uç, oturum yok), 1 ölçülmedi (vaka eşleşmesi
  hatası). Düzeltilenler: `p > button` sekiz butonu birden adlandırıyordu (`:nth-of-type`), reddedilen chunk bekleniyordu
  (sahneleme), arka uç hatasının oturumu yoktu (trace üzerinden istemci oturumu), sayfa yüklemesinde trace yoktu (koşu ekliyor).
  Tur 2: 15/16 reproduced, 1 blocked (server action: tıklama istemci hatası olmadan gönderilmiyordu). Tur 3 (etkileşimler
  yanıtsız / 5xx istekle de gidiyor, main 149798e üzerine yeniden): **16/16 reproduced**, her yol izlendi. Kontroller: düzeltilmiş
  build'de `passed` (düzeltme denetimi `passes_on_fixed_build`), başka hata atan build'de `failed_differently`, düzeltilmiş build'de de
  duran handled hata `reproduced`.
- **Sınırlar:** etkileşimler istemci hatası ya da yanıtsız / 5xx istekle gidiyor (2xx–4xx dönen arka uç hatasında gitmiyor); oturum açma `storageState` ister; veri bağımlı hatalar fixture ister;
  zamanlama / yarış tesadüfen tekrarlar; üçüncü taraf iframe'ler kaydedilmiyor; native çökmelerde etkileşim yok (React Native: ADR 0042);
  istemci oturumu olmayan arka uç hataları (iş kuyruğu, cron, BullMQ, salt API) için test **üretilmiyor** — sunucu test katmanı
  (vitest / jest / node:test + supertest / tRPC çağırıcı, girdi biçimi ve bağımlılık arızası sahnelenmiş) tasarlandı, **kurulmadı**:
  Node SDK girdi biçimini yakalamıyor. Full-stack backend, tRPC yük uygulaması ve BullMQ matrisi bu yüzden **koşulmadı**.

## İlk gerçek dağıtımın bulguları (2026-11-15)

SNK uygulaması dev sunucusunda üretim Argus'a gönderirken iki kusur çıktı:

- **Bilinmeyen tRPC prosedürü yol başına issue.** tRPC'nin çözücüsü prosedür çalışmadan `No procedure found on path
  "yok.boyle.bir.sey"` atıyor; metin `createTrpcOnError`'a değişmeden ulaşıyor ve başlık istemcinin yazdığı yolu
  taşıyordu. Anahtarı olmayan biri rastgele yollarla issue açabiliyordu. Ölçüm (ADR 0035 tablosu): stack'li olayda
  sunucu tırnaklı yolu zaten değer sayıp tek issue yapıyor, ama başlık ilk olayın yolu; stack'siz olayda ad
  (`trpc.<path>`) bileşen olduğu için yol başına issue. Düzeltme (`@getargus/node/trpc`): olay `TRPCError: unknown
  procedure`, ad `trpc.unknown`, fingerprint `['trpc', 'unknown_procedure']`, `procedure_path` yok, yol yalnız
  `requested_path` (segment başına `:id` / `:token`, en çok 128 karakter, scrubber'dan geçer); varsayılan `expected`
  (warning), `classify` `{ path: undefined, type: 'unknown', code: 'NOT_FOUND' }` görüyor, `expectedPerMinute`
  sayıyor. Uygulamanın gördüğü hata değişmiyor (yalnız olayın metni). Komşu durumlar (gerçek tRPC 11.28 ile
  `trpc.real.test.ts`): batch'te gerçek + bilinmeyen prosedür (gerçek olanlar kendi adıyla), içerik tipi
  (`Unsupported content-type`, tip `content_type`'ta), bozuk URL kodlaması, JSON olmayan giriş (V8 hatası girdiden
  parça alıntılıyordu: `Invalid JSON input`), standart dışı metot (`METHOD_NOT_SUPPORTED`; gerçek prosedürde yol
  router'ın adı, kalıyor; GET → mutation metni aynen). Gelen istekler (`wrapHttpHandler` / `wrapFetchHandler`) ve
  Next `onRequestError`'ın `path`'i: eşleşmeyen URL istemcinin metni, opak token'lar artık `:token` (giden isteklerle
  aynı `routeOf`), HTTP metodu olmayan metot `OTHER`. Hata başlığına / fingerprint'e ulaşmıyorlardı (yalnız span
  adı ve rota), ama token gizlilik sorunuydu. Next'in `route`'u Next'in şablonu, sınırlı. **Karar:** istemci
  `TRPCClientError`'ı (tarayıcı / RN) bilinmeyen yolda `<path> NOT_FOUND` olarak yolu tutuyor: yolu uygulamanın kendi
  kodu yazdı (tipli istemcide derleme hatası, sürüm kayması), sınırlı bir küme ve hatanın kendisi o.
- **Ingest CORS ve ek istek başlıkları.** Sayfanın her `fetch`'ine `x-snk-smoke` ekleyen test düzeneği SDK'nın
  `/v1/events` POST'unun preflight'ını düşürdü (`Access-Control-Allow-Headers` sabit listeydi): olay gitmedi, konsolda
  CORS hatası. Artık yalnız ingest preflight'ı `authorization, content-type, content-encoding` ve istenen başlık
  adlarını (sözdizimi doğrulanmış, en çok 64 bayt, en çok 16 ek) geri yazıyor, `Vary:
  access-control-request-headers`, `Max-Age` 86400; `Access-Control-Allow-Credentials` hiç yok, ingest çerez
  kullanmıyor, cevap kimsenin verisini yansıtmıyor (gerekçe docs/security.md "Ingest CORS"). Ingest bilinmeyen
  başlığı okumuyor, saklamıyor, loglamıyor (e2e: işaretli başlık olayda ve `events` satırında yok). Özel API,
  dashboard oturumu, OAuth, `/mcp`, yüklemeler CORS cevabı vermiyor (e2e testi). Proxy tarafında (Caddyfile /
  Caddyfile.split) CORS ayarı yok, preflight Argus'a ulaşıyor. `argus-build doctor` CORS kontrolü bir ek başlık
  soruyor; sabit liste dönen sunucu / proxy `warn`. Next matrisine `page_header` hücresi (sayfanın `fetch`'i init
  script ile sarılı, her isteğe başlık): hata teslim edilmeli, preflight başlığa izin vermeli, başlıklı bir fetch 200
  almalı, konsol temiz kalmalı. Koşuldu (2026-11-15, webpack build, Chromium 156): bu dalın sunucusuyla geçti; `main`'in
  `ingest.rs`'iyle derlenen sunucuya karşı kırmızı (preflight sabit liste, dört POST `net::ERR_FAILED`, konsolda
  `Access to fetch … blocked by CORS policy`, olay hiç saklanmadı: 0 issue). CI'da (main 2d6ad58) hücre Firefox'ta
  ve standalone Chromium'da kırmızıydı; ikisi de düzenek hatası, ürün değil: (1) Firefox 157, Playwright altında her
  origin'ler arası `sendBeacon`'ı başarısız istek (`NS_ERROR_DOM_NETWORK_ERR`) bildiriyor — sunucu aldı ve 200 verdi,
  CORS cevabından bağımsız (çıplak sunucuyla ölçüldü: `*` ve origin + credentials aynı; konsolda mesaj yok; Chromium
  ve WebKit bildirmiyor); hücre SDK'nın yakalamadaki beacon'ını sayıyordu. (2) Kontrol sayfa kapandıktan hemen
  sonra çalışıyordu: pagehide'ın keepalive fetch'inin preflight'ı kaydedilmiş ama cevabı gelmemişti
  (`allowed` yok). Hücre artık sayfa açıkken gönderilenleri yargılıyor, her preflight'ın cevabını bekliyor, Argus'un
  200 verdiği beacon'ı not ediyor, kapanışta yıkılan isteği sayıyor değil; başarısızlık metni yöntemi, URL'yi,
  sayfa başlığını, preflight'ın istek ve cevap CORS başlıklarını veriyor. Yerelde webpack, turbopack (Chromium,
  Firefox 157, WebKit 27.2) ve standalone (Chromium) geçti.

## React Native'de kullanıcı etkileşimleri: dokunuşlar ve metin alanları, değer taşımadan (2026-11-15)

ADR 0042, change record `react-native-interaction-capture`, kanıt `docs/evidence/rn-interactions-2026-11-15/`, VERIFICATION
RN-INTERACTIONS. Migration yok.

- **Mekanizma:** uygulama kökünü bir kez `<ArgusTouchBoundary>` ile sarıyor (expo-router: `app/_layout.tsx`). Sınır tek bir `View`
  (`flex: 1`, `pointerEvents="box-none"`); capture dinleyicileri ağacın her dokunuşunu ve metin alanı olayını görüyor, yalnız
  okuyor. Dokunulan bileşen React'in fiber'ından bulunuyor (`event._targetInst` → `return` / `memoizedProps` / `displayName`):
  React iç yapısı, salt okunur ve sınırlı. Biçim beklenen değilse **hiçbir şey kaydedilmiyor**, uygulamaya hata fırlatılmıyor,
  health bir kez `sdk_errors` sayıyor. Seçenekler (bileşen yamalamak, yalnız açık API, native görünüm ağacı) ve neden bu: ADR 0042.
- **Yakalanan:** `ui.click` (12 dp içinde biten, tek parmaklı, `onPress` / `onLongPress`'i olan ve devre dışı olmayan bileşene dokunuş;
  kaydırma, iki parmak, metin alanına dokunuş değil), `ui.input` (yazılan alanın düzenlemesi bittiğinde ya da sonraki dokunuş / return
  tuşundan önce; tür + uzunluk sınıfı, değer **asla**; parola / tek kullanımlık kod / kart numarası yalnız tür), `ui.key` `Enter`.
  Hedef: `tag` = bileşenin `displayName`'i (`Button`, `Pressable`, `TextInput`), `role` / `accessibilityRole`, `testID`, expo-router
  `href`'i rota biçimi olarak; `name` yalnız geliştiricinin yazdığı metinden (`data-argus-name`, `accessibilityLabel`, alanın
  `placeholder`'ı, rolü buton / sekme / menü öğesi / onay kutusu / radyo / anahtar olan öğenin metni — tarayıcının buton metni
  kuralı). Satır, kart, bağlantı metni asla. `<ArgusIgnore>` ya da `data-argus-ignore` içi kaydedilmiyor; `collect.interactions:
  false` kapatıyor; devre dışı / rıza yokken sınır hiçbir şey kaydetmiyor. Ekran değişiklikleri mevcut navigasyon olayları.
- **Sunucu:** mobil olayda karışık harfli bileşen adı `tag` olarak kabul; testID'si ve adı olmayan dokunuş "an unnamed `Pressable`"
  adımı olarak kalıyor; adımlar "Tap …", testID etiketin yanında. Gramerin geri kalanı tarayıcınınki: uymayan atılıyor.
  `GET …/repro/tests` mobil oturuma **Maestro akışı** veriyor (`tapOn` id / etiket, kaydedilen tür ve uzunlukta yer tutucu,
  `pressKey: Enter`), manifestte `judged: false`: Argus koşmuyor, karar vermiyor, `argus repro run` reddediyor. `$`, `{`, `}`
  içeren yakalanmış metin Maestro seçicisi olmuyor (Maestro `${…}`'yi JavaScript olarak çalıştırır).
- **Gerçek koşu (Android 14 / API 34 emülatörü, arm64; Release, Hermes, React Native 0.86.3, New Architecture):** `adb input` ile
  teklif formu açıldı, e-posta ve tutar yazıldı, `ArgusIgnore` içindeki not alanına yazıldı, bir kişinin adını gösteren satıra ve
  "Send offer"a (basma işleyicisinde `TypeError`) dokunuldu. Saklanan oturum sırasıyla: `Button` `OPEN THE OFFER FORM`
  (`open-offer`), navigasyon, `email` `9-32` (`offer-email`), `number` `1-8` (`offer-amount`), adsız `Pressable` (satır), `Send offer`
  (`offer-send`), sonra hata. Yazılan değerler, satır metni, yok sayılan alan hiçbir çıktıda yok (`evidence.sh` grep'i). Tarif bu
  adımları listeliyor; üretilen Maestro akışı aynı emülatörde Maestro ile koşuldu (yalnız DSN'i taşıyan başlatma argümanı eklendi) ve
  uygulamayı aynı hataya götürdü: issue #1 2 oluşuma çıktı. Bu bir insan yargısı; Argus koşuyu değerlendirmedi.
- **Maliyet (aynı emülatör, yüklü makine, 3 × 2000 tur):** bir basışı tanımlamak 14,5–35,3 µs, kaydetmek 10,6–24,8 µs; sınıf
  sınırında bellek 30 kayıt / 12 780 bayt. Paket: `@getargus/react-native` bütçesi gerekçeyle yükseltildi (`docs/releases/sizes.md`).
- **Bulgu (bu işin dışında, düzeltilmedi):** React Native 0.86.3 Release'te basma işleyicisinde fırlatılan `TypeError` **ölümcül**
  (`fatal: true`): kök ağaç kalkıyor, ekran boş kalıyor, olay sonraki açılışta gidiyor. `examples/rn-expo` README'si 1. vaka için
  "uygulama çalışmaya devam eder" diyor; bu sürümde doğru değil.
- **Sınırlar:** fiber React iç yapısı (her React Native yükseltmesinde emülatör kontrolü yeniden koşulmalı); `onPress` içinde
  **eşzamanlı** `captureException` hatayı kendi dokunuşundan önce gönderiyor (dokunuş, işleyiciden sonra kaydediliyor; fırlatılan hata
  ve eşzamansız hatalar dokunuştan sonra geliyor — ölçüldü); yazılıp terk edilmemiş alan kaydedilmiyor; jestler, `Switch` / kaydırıcı /
  seçici gibi basma işleyicisi olmayan native kontroller kaydedilmiyor. **Koşulmadı:** iOS, fiziksel cihaz, eski mimari (React Native
  0.82+ yalnız New Architecture). Maestro akışı rapor edilebilir / parmak iziyle değerlendirilen bir koşu değil.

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

### Ingest: release-scope yazması, öncesi / sonrası (2026-11-13, geliştirme makinesi, `fsync=off`)

P3 her ingest batch'ine `release_scopes` satırına bir upsert ekledi (ADR 0007). Aynı release'in eşzamanlı batch'leri bu satırın kilidinde
sıraya giriyor mu, ne kadar? **Aynı makinede yapılmış bir geliştirme ölçümüdür, kapasite kanıtı değildir.**

Ortam: 8 çekirdekli geliştirme makinesi; istemci, `argus all` (sunucu + worker, concurrency 4, DB havuzu 16) ve Postgres 18 aynı makinede,
ağ yok, **`fsync=off`** (`scripts/dev-pg.sh`), release build. Hız sınırı ölçülmesin diye `ARGUS_INGEST_RATE` = `ARGUS_INGEST_BURST` = 10⁹
(varsayılan 200 event/sn/proje; hiçbir koşuda 429 yok). `scripts/bench-ingest.py --concurrency N --releases R`: N istemci × 40 batch × 50 event,
%1 hata. `--releases 1` en kötü durum (her batch aynı scope satırına yazar), `--releases 8` istemcileri 8 release'e dağıtır. Her varyant kendi
boş veritabanıyla başlar; koşular dönüşümlü (sıra her turda kayar), varyant başına 5 koşu; hücreler **medyan (en düşük – en yüksek)**.
Fark sütunu "önce"ye göre: kabul p95 / ingest verimi. "Önce" = upsert'i getiren commit'in (`6b143d5`) bir öncesi; "batch başına upsert" =
düzeltmeden hemen önceki HEAD (ingest yolu `6b143d5` ile aynı). Sunucular 8795–8798 portlarında çalıştı (8790 başka bir sürece aitti).

| Release | İstemci | Varyant | Kabul p50 (ms) | Kabul p95 (ms) | Ingest (bin event/sn) | Kuyruk boşalması (sn) | p95 / verim farkı |
|---|---|---|---|---|---|---|---|
| 1 | 8 | önce (`e4c1c3f`) | 4,1 (3,8–4,4) | 8,1 (6,7–18,8) | 62,5 (49,6–66,1) | 11,7 (7,4–24,9) | — |
| 1 | 8 | batch başına upsert (`6b143d5`) | 4,2 (4,0–9,3) | 12,7 (10,5–28,7) | 59,8 (27,4–66,6) | 19,1 (9,0–30,1) | **+%57** / −%4 |
| 1 | 8 | düzeltme (HEAD) | 4,3 (4,0–5,1) | 8,8 (7,5–11,7) | 62,1 (50,9–63,6) | 21,7 (8,0–27,2) | +%9 / −%1 |
| 1 | 32 | önce (`e4c1c3f`) | 13,8 (13,4–14,0) | 25,6 (24,1–28,4) | 63,1 (62,5–66,3) | 21,0 (18,3–64,0) | — |
| 1 | 32 | batch başına upsert (`6b143d5`) | 25,3 (18,8–27,6) | 57,4 (49,7–66,8) | 51,6 (46,7–62,3) | 23,0 (18,0–50,1) | **+%124** / **−%18** |
| 1 | 32 | düzeltme (HEAD) | 14,6 (13,3–15,8) | 27,9 (26,4–32,7) | 64,2 (63,0–68,4) | 20,4 (18,5–61,4) | +%9 / +%2 |
| 8 | 8 | önce (`e4c1c3f`) | 4,8 (4,3–6,4) | 7,8 (6,8–10,8) | 58,8 (43,0–67,0) | 4,9 (4,1–6,2) | — |
| 8 | 8 | batch başına upsert (`6b143d5`) | 4,9 (4,6–9,3) | 8,1 (7,6–41,7) | 56,3 (23,8–62,5) | 6,0 (4,4–32,3) | +%4 / −%4 |
| 8 | 8 | düzeltme (HEAD) | 6,0 (4,4–8,1) | 10,1 (7,7–16,7) | 48,8 (29,4–63,0) | 6,5 (4,4–19,4) | +%29 / −%17 (gürültü, aşağıdaki tekrara bakın) |
| 8 | 32 | önce (`e4c1c3f`) | 15,9 (13,3–19,4) | 29,6 (25,9–45,6) | 52,6 (40,2–62,3) | 32,4 (19,1–47,3) | — |
| 8 | 32 | batch başına upsert (`6b143d5`) | 17,3 (15,6–22,3) | 32,8 (28,9–47,9) | 46,2 (38,4–60,8) | 38,0 (22,1–54,3) | +%11 / −%12 |
| 8 | 32 | düzeltme (HEAD) | 15,9 (13,5–26,7) | 31,4 (28,2–67,4) | 50,5 (33,5–64,0) | 22,0 (20,4–46,5) | +%6 / −%4 |

Makine ölçüm sırasında başka işlerce de kullanılıyordu (1 dk yük ortalaması 2,5–24; 8 release'li koşular en gürültülü dönemde). Bu yüzden iki
yapılandırma, yük ortalaması 7'nin altına inmesi beklenerek ve upsert'i tümüyle çıkarılmış bir kontrol derlemesiyle tekrarlandı (yine 5'er koşu):

| Release | İstemci | Varyant | Kabul p50 (ms) | Kabul p95 (ms) | Ingest (bin event/sn) | Kuyruk boşalması (sn) | p95 / verim farkı |
|---|---|---|---|---|---|---|---|
| 1 | 32 | önce (`e4c1c3f`) | 16,4 (13,9–18,6) | 30,7 (29,3–36,2) | 50,6 (44,4–62,8) | 24,5 (19,6–40,8) | — |
| 1 | 32 | batch başına upsert (`6b143d5`) | 27,0 (20,6–30,0) | 59,3 (49,5–79,4) | 48,8 (41,1–59,5) | 23,6 (21,7–62,8) | **+%93** / −%3 |
| 1 | 32 | düzeltme (HEAD) | 14,5 (12,7–15,8) | 29,1 (23,1–32,5) | 62,0 (55,7–63,5) | 23,6 (17,8–28,6) | −%5 / +%23 |
| 1 | 32 | kontrol: upsert'siz HEAD | 16,4 (13,7–19,5) | 32,3 (25,4–129,6) | 54,9 (38,9–64,8) | 26,1 (18,8–41,1) | +%5 / +%8 |
| 8 | 8 | önce (`e4c1c3f`) | 4,4 (4,3–4,7) | 7,3 (7,2–8,4) | 63,7 (61,1–65,8) | 4,4 (3,9–7,4) | — |
| 8 | 8 | batch başına upsert (`6b143d5`) | 4,4 (4,3–4,6) | 7,5 (7,2–8,3) | 61,8 (59,9–66,0) | 5,4 (4,1–30,0) | +%3 / −%3 |
| 8 | 8 | düzeltme (HEAD) | 4,3 (3,6–4,5) | 7,1 (5,6–7,4) | 65,8 (64,3–68,4) | 4,7 (4,1–8,5) | −%3 / +%3 |
| 8 | 8 | kontrol: upsert'siz HEAD | 4,5 (4,2–4,8) | 7,9 (7,8–10,6) | 63,2 (55,1–64,1) | 4,9 (4,6–8,7) | +%8 / −%1 |

Sonuç:

* **Batch başına upsert en kötü durumda belirgin yavaşlatıyordu:** tek release'te kabul p95 8 istemcide +%57, 32 istemcide +%93 ile +%124
  (p50 13,8 → 25,3 ms), verim −%3 ile −%18. Kontrol derlemesi (upsert yok, P3'ün geri kalanı var) "önce" ile aynı: fark worker'daki yeni işlerden
  değil, bu yazmadan. Release başına tek istemci varken (8 × 8) fark yok.
* **Düzeltme:** ingest bir scope satırını artık en çok `ARGUS_RELEASE_TRAFFIC_INTERVAL_SECS` (varsayılan 1 sn) aralıkla yazıyor; aradaki
  batch'lerin sayısı bellekte birikip sonraki yazmayla ya da arka plan flush'ıyla gidiyor (ADR 0007 "Ingest and the scope row",
  `crates/server/src/traffic.rs`). Düzeltmeyle tüm yapılandırmalar "önce"nin gürültü bandında (tek release, 32 istemci: p95 25,6 → 27,9 ms ve
  30,7 → 29,1 ms). Bedeli: sert bir kill, scope başına en çok bir aralıklık `events` sayacını kaybeder (event kaybı değil).
* **Kuyruk boşalması** bu ölçümün en gürültülü sütunu (aynı yük için 4–64 sn); varyantlar arasında tutarlı bir fark yok. Betik artık yalnız
  vadesi gelmiş işleri sayıyor: P3'ten beri kuyrukta 30 sn sonraya planlı `evaluate_release` işi durduğu için eski ölçüt ("kuyruk boş") HEAD'de
  her koşuda ≈30 sn gösteriyordu.
* **Ölçülmeyen:** `fsync` açıkken satır kilidi her batch'in WAL flush'ı boyunca tutulur; gerçek diskte batch başına upsert'in etkisi buradakinden
  büyük olmalı, düzeltmenin kazancı da. Staging'de tekrarlanmadı. İstemci (Python, 8–32 thread) sunucuyla aynı çekirdekleri paylaşıyor; mutlak
  event/sn değerleri bu makineye özgü.

### Worker: akış ve performans rollup maliyeti, öncesi / sonrası (2026-11-13, geliştirme makinesi, `fsync=off`)

`cargo test --release -p argus-e2e --test flows_cost -- --ignored --nocapture` (ADR 0013). "Önce": aynı ölçüm dosyası, bu dalın
altındaki `main` (`ad6befe`, akış rollup'ları yok) üzerinde derlendi; "Sonra": dalın ucu. İki ikili art arda ikişer kez çalıştırıldı.
Karışım başına 4.000 olay ingest edilir, sonra worker (eşzamanlılık 4, olay başına bir iş; release değerlendirmesi üretimdeki gibi
30 sn gecikmeli) kuyruğu boşaltır. Ölçülen: boşaltmanın duvar süresi ÷ olay sayısı; koşu başına 3 turun en iyisi, tabloda iki koşunun
en iyisi. "Kova her olayla" sütunu aynı ikilide `rollup_flush_interval = 0` (katlama kapalı, turlar katlamalı ölçümle dönüşümlü).
Önceki ölçüm (katlama ve aşağıdaki iki kilit düzeltmesi yokken): operation 0,477 → 0,915 ms.

| Karışım | Önce | Sonra | Fark | Sonra, kova her olayla |
|---|---|---|---|---|
| Diğer telemetri (session, network, lifecycle) | 0,391 ms (2.560 olay/sn) | 0,340 ms (2.940 olay/sn) | −13 % | 0,347 ms |
| Operation: başlangıç + sonuç, tek akış | 0,400 ms (2.500 olay/sn) | 0,464 ms (2.150 olay/sn) | **+16 %** | 0,516 ms |
| Operation: başlangıç + 2 adım + sonuç | 0,378 ms (2.640 olay/sn) | 0,499 ms (2.000 olay/sn) | **+32 %** | 0,596 ms |
| Backend span (20 route) | 0,262 ms (3.810 olay/sn) | 0,206 ms (4.850 olay/sn) | −21 % | 0,243 ms |
| Web Vitals (sayfa başına 3 metrik, 20 route) | 0,426 ms (2.350 olay/sn) | 0,409 ms (2.440 olay/sn) | −4 % | 0,616 ms |

* **Ne değişti (üç şey, hepsi kalıcı):**
  1. **Saat kovası bellekte katlanıyor** (`flows::fold`): bir kova satırı, işlem başına değil, worker süreci başına en çok saniyede bir
     yazılır; aradaki değişiklikler işaretli toplam olarak bellekte bekler, sonraki olayla, döngünün periyodik boşaltmasıyla,
     kapanışta ve süreç bir değerlendirme yapmadan önce yazılır. Koşu durumu ve aktör sayaçları işlemle birlikte, tam.
  2. **`releases` satırı her olayda kilitleniyordu** (bu daldan önce de vardı): `INSERT … ON CONFLICT DO UPDATE … WHERE`, WHERE yanlış
     olsa da çakışan satırı kilitler ve kilit işlemin sonuna kadar sürer; release başına tek satırda tüm worker'lar sıraya giriyordu.
     Artık önce kilitsiz okunur, yalnız satır yoksa ya da değişecekse (yoğun release'te dakikada bir) yazılır. Ölçümde "diğer
     telemetri" ve span'in "önce"den hızlı çıkması bundandır.
  3. **Operation / span / navigation olayında satırlar işlemin sonunda tek seferde alınır** (`rollup_signal_event`): bir koşunun
     olayları birlikte gelir ve aynı koşu ve oturum satırını alır, yani eşzamanlılık ne olursa olsun sırayla işlenir; her birinin bu
     satırları ne kadar tuttuğu koşunun maliyetidir. Okumalar ve işin tamamlanması önce, sonra koşu → aktörler → oturum → release
     kapsamı (yeni oturumda sıcak satır) → kova. Kilit sırası her işlemde aynı (ADR 0013 §3); e2e testleri kilitlenmesiz geçti.
* **Hedef (önceye göre ≈ %15 içinde):** operation başlangıç + sonuç +%16 ile sınırda; adımlı karışım **+%32 ile hedefin dışında**.
  Kalan fark bekleme değil iş: başlangıç ve sonuç olayı başına üç ifade (koşuyu kilitle-oku, aktör sayaçları, koşuyu yaz), adım
  başına bir ifade, ve bu ölçüm en kötü durum — bir koşunun bütün olayları aynı anda kuyrukta, dört worker aynı koşunun dört olayını
  alıp koşu satırında sırayla bekliyor (örneklenen beklemelerin tamamı `flow_runs` satırı üzerinde; `pg_stat_activity` örneklemesi).
  Gerçek trafikte bir koşunun olayları saniyeler arayla gelir.
* **Sert kapanış (SIGKILL) neyi kaybeder:** o sürecin her kova için son yazımından beri katladığı kova değişiklikleri — en çok bir
  aralık (1 sn). Koşu ve aktör sayacı asla. Bakım işi 2–4 saat önceki, 10 dakikadır sessiz saatlerin koşu sayaçlarını, hata
  kodlarını ve süre histogramını `flow_runs`'tan yeniden hesaplar (`flows::upkeep::heal`, e2e testli). O aralığın **ayrık oturum /
  kullanıcı sayıları ve route gecikme örnekleri geri gelmez** (koşulardan türetilemezler).
* **Sinyal değerlendirmesi** (`cargo test --release -p argus-e2e --test flows -- --ignored --nocapture measure`): 2 release, 14 gün,
  50 akış + 100 route, 250 anahtar (satırlar sentetik; yalnız okuma ve karar ölçülür).

  | | Kova satırı | Salt-okunur hesap (5 turun ortancası) | Değerlendirme + yazma |
  |---|---|---|---|
  | Saatlik (sıkıştırmadan önce) | 100.502 | 414 ms | 418 ms |
  | Günlük sıkıştırmadan sonra (son 3 gün saatlik) | 27.902 | 113 ms | 121 ms |

  İlk sıkıştırma (bütün günler bir kerede) 1,1 sn; 76.200 satır 3.600 satıra indi. İki görünümün kararları, kanıtları ve sayıları
  aynı (ölçüm ve `compacting_old_hours_into_days_changes_no_verdict` bunu doğrular). Bu yüzden değerlendirme aralığı **on gecikmeden
  ikiye** indi: üretimde kapsam başına en çok **dakikada bir** (önce 5 dk); aradaki son olaylar için tek ertelenmiş değerlendirme
  kuyruğa alınır. Tespit gecikmesi ≤ ≈ 1,5 dk. (Önceki ölçümde saatlik okuma ≈ 0,9 sn idi; makine daha yüklüydü.)
* **Güven:** makine ölçüm boyunca başka işlerle paylaşılıyordu (yük ortalaması 8–38). Aynı karışımın koşuları arasında ±%20 oynama
  görüldü (ör. adımlı karışım sonra: 0,499 / 0,606 ms). Büyüklük mertebesidir, kapasite kanıtı değildir; `fsync` açıkken ve dolu
  tablolarla tekrarlanmadı.

### Nedensellik grafiği (2026-11-13, geliştirme makinesi, `fsync=off`)

`cargo test --release -p argus-e2e --test causal -- --ignored --nocapture measure` (ADR 0011). Makine ölçüm sırasında başka derlemelerle
paylaşılıyordu; sayılar büyüklük mertebesidir, kapasite kanıtı değildir.

| Ölçü | Sonuç |
|---|---|
| Worker'ın bir hata oluşumunu incelemesi (`link_causal`, 10 olaylı trace) | p50 3,8 ms · p95 5,8 ms; inceleme başına 4 sorgu, 10 olay |
| Aynı inceleme, 5.000 span'li trace | 44 ms; 9 sorgu, 404 olay (bütçe: en çok 12 sorgu / 600 olay) |
| 3.000 olay (300 zincir) ingest + kuyruğun boşalması | 0,18 sn + 3,3 sn (3.602 iş: 3.000 `process_event`, 600 `link_causal`, 2 release değerlendirmesi) |
| `GET …/events/{id}/causal-graph` (10 olaylı trace) | p50 5,4 ms · p95 8,4 ms |
| `GET …/issues/{issue}/causal-graph` (3 oluşum + 300 bağ satırı üzerinden sayım) | p50 20 ms · p95 37 ms |
| `GET …/events/{id}/causal-graph`, 5.000 span'li trace | p50 81 ms · en yüksek 696 ms (ilk çağrı) |

### G16: `fsync` açık, dolu tablo, gerçek trafik karışımı — yüklü geliştirme makinesi (2026-11-14)

**Bu bir kapasite rakamı değildir.** `scripts/capacity-load/local.sh` (ADR 0027): Apple M2, 8 çekirdek, 16 GB; istemci, `argus server`,
`argus worker` (ayrı süreçler, release build) ve Postgres 18.3 aynı makinede; **`fsync=on`** (kendi kümesi, port 54484); makinede aynı
anda başka iki işin derleme / testleri vardı, yük ortalaması 16–65 (adımlar sırasında kendi `cargo test --workspace` koşum da).
4 proje, `mix.json` karışımı (span, network, navigation, domain, lifecycle, session, kaynak haritalı web hatası, Node hatası, Hermes
hatası, dSYM'li iOS crash, dakikada 2 yeni issue + sahte modelle otomatik triage), okuma trafiği 4 istek/sn, artifact yüklemeleri.
Kanıt: `results.json` / `results.md` (scratchpad'de; aşağıdaki tablolar oradan).

| Aşama | Sonuç |
|---|---|
| Doldurma (seed) | 306.150 olay 24 sn'de kabul edildi (≈ 12.700/sn, ACK p50 12 ms / p95 90 ms); kuyruk ingest bittikten **450 sn sonra** boşaldı (≈ 680 olay/sn işlendi) |
| Doldurma sonrası | 322.150 olay; veritabanı 12,6 MB → 774,5 MB (indeksler 268 MB) → **≈ 2,4 KB / saklı olay (her şey dahil)**; WAL ≈ 7,4 KB / olay |
| 100 olay/sn adımı (120 sn, tam karışım) | kabul 99,2/sn, işlenen 99,2/sn, kuyruk büyümesi 0, gecikme 0 sn; ACK p50 66 / p95 354 / p99 398 ms → ölçütte (p95 < 200 ms) **sürdürülebilir sayılmadı**, merdiven burada durdu |
| Aynı adımda okuma p95 | issue listesi 96 ms, oturum zaman çizelgesi (200 olay) 114 ms, issue 309 ms, bundle 470 ms, olay 68 ms |
| Şerit başına (aynı adım, `job_metrics`) | event 11.147 iş, ort. 7 ms, en uzun bekleme 2,6 sn; symbolication 5.550, ort. 10 ms; triage 21 koşu, ort. 6,7 sn, **en uzun bekleme 614 sn** (1 yuva, seed'de açılan issue'ların koşuları); hata / dead / lease kaybı 0 |
| Bellek (adım sonu, RSS) | server 26,7 MB, worker 46,3 MB (başta 16,9 / 15,1 MB) |

Tür başına bayt (tek tür, 5.000 olay, kuyruk boşaldıktan sonra; Δ veritabanı / Δ WAL): span 1.589 / 10.141, network 1.629 / 5.097,
navigation 1.242 / 3.672, domain 1.850 / 4.679, lifecycle 1.047 / 3.228, session 1.121 / 3.632, Node hatası 3.162 / 16.353 bayt.
Soak (30 dk, 50 olay/sn, tam karışım, okuma + artifact yüklemeleri): ACK p95 74 ms, en kötü kuyruk gecikmesi 0,1 sn. RSS ilk → son
(en çok), ikinci yarının eğimi: server 25,6 → 24,4 MiB (28,0), −4,1 MiB/sa; worker 44,2 → 36,1 MiB (55,9), −25,6 MiB/sa; Postgres
arka uç süreci 7,7 → 7,0 MiB, +0,3 MiB/sa — 30 dakikada büyüme yok (daha uzun soak `aws.sh`'de 120 dk). Yedek (`pg_dump -Fc -Z6` +
blob arşivi, `deploy/backup.sh` biçimi): 251 MiB, 12 sn; **≈ 573 bayt / saklı olay** (sıkıştırılmış döküm, 154 MiB artifact dahil
değil). Koşu sonu (≈ 459 bin olay): ≈ 2,2 KB / olay her şey dahil, WAL ≈ 7,7 KB / olay.

Koşunun sonundaki `argus alarms`, düzeneğin kendi hatasını yakaladı: web / Hermes yapıları yalnız 1. projeye yüklenmişti, 2–4.
projelerin hatalarının %100'ü `missing_artifacts` uyarısı verdi (düzeltildi, `6e3e3d4`); triage şeridi gecikme alarmı da doğruydu (tek
yuva, 3 sn'lik sahte model, seed'de açılan yüzlerce yeni issue: en eski bekleyen 2.421 sn). `argus capacity` bu makinede symbolication
(%88), triage (%103) ve background (%95) şeritlerini en yoğun dakikalarında "act" diye işaretledi: seed patlaması bir kuyruğu emme
testiydi, sürekli yük değil.

Çıkarımlar (yalnız bu makine için): ingest kabulü işlemeden çok hızlı (12.700/sn'ye karşı ≈ 680/sn), yani bir patlamayı kuyruk
emiyor ve sınırlayan worker; ACK gecikmesi bu yükte makine yükünden geliyor (aynı adımda kuyruk büyümedi). Disk için bağlayıcı olan
WAL değil saklı olay başına ≈ 2,4 KB; staging ölçümündeki 1,5 KB'tan büyük, çünkü burada indeksler dolu tabloyla ve hataların
symbolication / gruplama satırlarıyla. **Üretim biçimindeki rakam** aşağıda (AWS t4g.small, 2026-11-14).
Staging'in CPU kredi kipi `unlimited` (koordinatör kontrol etti): `aws.sh`'in varsayılanı (`CREDITS=unlimited`) ona uyuyor.

### G16: üretim biçiminde kapasite — AWS t4g.small, `fsync` açık, yük ayrı makineden (2026-11-14)

`scripts/capacity-load/aws.sh` (sahibin onayıyla), eu-central-1. Ölçülen makine: **t4g.small** (2 vCPU Graviton2, 2 GiB, swap yok),
CPU kredisi **unlimited** (staging'in kipi), 30 GB gp3, Ubuntu 24.04 arm64; `argus-0.0.0-dev.1354eba` sürüm paketi
`deploy/install.sh --install-docker` ile kuruldu (Lite: Caddy `tls internal`, server, worker `ARGUS_WORKER_CONCURRENCY=2`, Postgres
18.7 **`fsync=on`**, gece yedeği + alarmlar açık), triage için sahte model (3 sn) worker'ın ağında. Yük: aynı alt ağda bir t4g.medium
(`run.py`, 16 istemci, 8 proje, `mix.json`: span %30, network %20, domain %15, navigation %10, session %10, lifecycle %8, hata %6, iOS
crash %1; dakikada 2 yeni issue + otomatik triage, okuma 4 istek/sn, dakikada bir web yapısı her projeye, 3 dk'da bir Hermes haritası,
5 dk'da bir 25 MiB kaynak haritası). Staging (Amazon Linux 2023, aynı tip) kullanılmadı. Kanıt:
`docs/evidence/g16-capacity-aws-2026-11-14/` (`run1-full/`, `run2-ladder/`, okuma notları README'de). İki koşu, ikisi de ayrı, yeni
makine çiftinde; sonunda hiçbir kaynak kalmadı.

**Koşu 1 — tanımlı tam koşu** (seed, tür başına boyut, merdiven ADR 0027 ölçütüyle, 120 dk soak, yedek, rapor):

| Aşama | Sonuç |
|---|---|
| Doldurma (seed) | 535.600 olay 391 sn'de kabul edildi (≈ 1.369/sn — proje başına 200/sn sınırı × 8; 23.697 istek 429, 5.818 istek 503 ile yük atıldı), ACK p50 43 / p95 92 ms; kuyruk ingest bittikten **2.006 sn sonra** boşaldı: ingest yokken worker **≈ 195–280 olay/sn** işledi (5 dk'lık aralıklar; raporun en yoğun dakikası 335 olay/sn) |
| Doldurma sonrası | 552.400 olay; veritabanı 13 → 1.211 MiB |
| 50 olay/sn adımı (180 sn, tam karışım) | kabul 49,4/sn, **işlenen 49,4/sn**, kuyruk büyümesi 0, gecikme 0 sn; ACK p50 114 / **p95 228** / p99 307 ms → ölçütte (p95 < 200 ms) sürdürülebilir sayılmadı, merdiven burada durdu; okuma p95: issue listesi 26, zaman çizelgesi 57, issue 55, issue olayları 40, olay 27, istatistik 27, bundle 220 ms; 25/25 yükleme |
| Soak (120 dk, 25 olay/sn, tam karışım) | 180.000 olay, hepsi 200; ACK p95 155 ms, en kötü kuyruk gecikmesi 3,0 sn; okuma p95 ≤ 27 ms (bundle 146 ms); 1.014 yükleme, hepsi başarılı (784 MB) |
| Bellek, soak (docker stats; ilk → son, en çok, ikinci yarının eğimi) | Postgres 513,6 → 444,5 MiB (597,3), −42,8 MiB/sa; server 19,4 → 26,3 MiB (76,5), −0,6 MiB/sa; worker 63,4 → 64,5 MiB (65,8), +1,3 MiB/sa; Caddy 31,6 → 36,5 MiB (41,2), +0,2 MiB/sa — 2 saatte büyüme yok |
| Koşu sonu | 777.000 olay (56.005 hata); veritabanı 1.480 MiB → **1.997 bayt / saklı olay (her şey dahil)**; büyüme 1.980 B/olay, indeksler 768 B/olay; **WAL 8.921 B/olay**; artifact 610 MiB (57 blob); disk 29 GB'ın 7,0 GB'ı dolu |
| Yedek (`install.sh backup`) | 789,5 MB, 47 sn; 639,7 MB'ı artifact blob'ları, kalan döküm + yapılandırma ≈ 150 MB ≈ **193 B/olay** (çıkarmayla; profilin "1.016 B/olay"ı blob'ları da içeriyor) |
| Alarmlar (`install.sh alarm-check`, koşu sonu) | alarm yok |

Tür başına bayt (tek tür, 5.000 olay, kuyruk boşaldıktan sonra; Δ veritabanı / Δ indeks / Δ WAL): span 1.620 / 595 / 12.665, navigation
1.244 / 474 / 5.530, domain 1.909 / 790 / 7.027, lifecycle 1.117 / 485 / 4.913, session 1.147 / 462 / 4.016, Node hatası 4.830 / 1.121 /
20.551 bayt; **network −4.668** (ölçü değil: o pencerede veritabanı küçüldü — seed'in boşalmasından sonra autovacuum / boş alan yeniden
kullanımı; raporun network için negatif "örnekleme tasarrufu" satırı bu yüzden yanlış).

**Koşu 2 — yalnız merdiven, ACK ölçülüyor ama durdurmuyor** (`--ack-p95-limit 1000`; yeni makine çifti, aynı kurulum, seed 500.800
olay 339 sn'de, 1.918 sn'de boşaldı; tür başına boyut, soak, yedek atlandı):

| Hedef/sn | Kabul/sn | İşlenen/sn | ACK p50 / p95 / p99 ms | Kuyruk | Gecikme sn | Issue listesi / zaman çizelgesi / bundle p95 ms | Sonuç |
|---:|---:|---:|---|---:|---:|---|---|
| 50 | 49,5 | 49,5 | 121 / 384 / 423 | 0 | 0 | 30 / 54 / 329 | yetişti |
| 75 | 74,7 | 74,7 | 99 / 173 / 239 | 0 | 0 | 26 / 54 / 193 | yetişti |
| 112 | 107,2 | 107,2 | 99 / 158 / 272 | 0 | 0 | 28 / 60 / 207 | yetişti |
| **169** | **167,0** | **167,0** | 103 / **151** / 183 | 0 | 0 | 34 / 56 / 293 | **sürdürüldü** (200 ms ölçütüne de uyuyor) |
| 253 | 250,1 | 235,9 | 94 / 145 / 193 | +2.584 | 14,9 | 43 / 61 / 351 | **geride kaldı** |

169/sn adımında şeritler (`job_metrics`): event 32.672 iş, ort. 5,8 ms, en uzun bekleme 4,0 sn; symbolication 2.528, ort. 27,5 ms, en
uzun bekleme 1,1 sn; background 3.159 (1 başarısız); triage 37 koşu, ort. 6,3 sn, en uzun bekleme 2.947 sn (tek yuva, seed'de açılan
issue'ların koşuları); dead / lease kaybı 0. Bellek (adım sonu): Postgres 548 MiB, worker 58, server 21, Caddy 41 MiB. Koşu sonundaki
tek alarm `worker_lag.triage` (aynı birikim: 356 koşu bekliyordu).

`argus capacity --profile` (koşu 2'nin profiliyle, makinenin kendisinde): "measured sustained on this machine shape: **167 events/s**
… Grow (CPU, then a separate worker) before peaks reach **117 events/s**" (sürdürülenin %70'i); koşu 1'in raporu aynı makinede
throughput'u *not measured* dedi (sürdürülen adım yok). İki rapor da disk için **act**: koşunun son 24 saatindeki trafikle (koşu 1:
777 bin olay/gün, ortalama ≈ 9 olay/sn) timeline 14 gün / hatalar 30 gün saklamada denge 22,5 GiB; 30 GB disk %85 alarmına 12 günde
ulaşır ("diski en az 4,9 GiB büyüt ya da timeline saklamayı 11 güne indir"); gece yedeği o dengede ≈ 10,3 GiB + artifact. Şeritler:
symbolication en yoğun dakikasında 2 yuvanın %86'sı, triage 1 yuvanın %104'ü (act; seed patlaması), event %64, background %61–69.

**Kapasite cümlesi (ölçümün taşıdığı kadar):** Bu sunucu — t4g.small, unlimited kredi, Lite yığın tek makinede, `fsync` açık, dolu
tablo (≈ 0,5 M olay), yukarıdaki karışımla — sürekli **≈ 167 olay/sn** taşır (≈ 14 M olay/gün); 236 olay/sn'de işleme geride kaldı,
sınır 167 ile 236 arasında (merdiven adımı ×1,5). ACK p95 bu aralıkta 145–173 ms, okumalar p95 ≤ 61 ms (bundle ≤ 351 ms); 2 saatlik
25 olay/sn soak'ta bellek büyümedi. **Ne zaman büyütmeli:** CPU için yoğun dakika 117 olay/sn'yi geçince (önce CPU, sonra ayrı worker
makinesi); ama 30 GB disk çok daha önce bağlar: saklı olay başına ≈ 2,0 KB (her şey dahil) ve 14 günlük timeline ile rapor ortalama
≈ 9 olay/sn'de 12 günde disk alarmı veriyor — bu diskle sınır ortalama **≈ 7 olay/sn** civarı (raporun kendi sayılarından türetildi:
denge 22,5 GiB, "en az 4,9 GiB büyüt" → 17,6 GiB sığıyor, 9 × 17,6 / 22,5 ≈ 7; aynı diske alınan yerel yedek kopyaları hariç). Yani bu makinede önce disk ya da
saklama süresi, CPU ancak ortalama trafiğin yaklaşık 20 katında.

Sınırlar ve açıklar: (1) ADR 0027 ölçütüyle (ACK p95 < 200 ms) koşu 1 hiçbir adımı sürdürülebilir saymadı, çünkü **en düşük adımda**
(50/sn) ACK p95 iki koşuda da yüksekti (228 / 384 ms), 75–253/sn'de ise 145–173 ms — gecikme hızla artmıyor, merdivenin "ilk
başarısız adımda dur" kuralı tek bir düşük hız sapmasını "hiçbir şey sürdürülemiyor"a çeviriyor; ayrıca adımlardaki ACK p50
(94–121 ms) seed patlamasındakinden (42 ms) yüksek — nedeni incelenmedi. (2) Seed 2 M olmalıydı: `run.py` 2 M *gönderilen*de durdu
(429'la reddedilenler sayıldı), koşu 1 535.600, koşu 2 (düzeltmeden sonra) 500.800 kabul edilmiş olayla doldu. (3) Tablolar ≈ 0,5–0,8 M
olay; staging'in 14 günlük denge hacmi (milyonlarca olay) ölçülmedi. (4) Sahte model: gerçek triage maliyeti yok. (5) Ölçülen makine
Ubuntu 24.04, staging Amazon Linux 2023 (aynı tip, aynı kredi kipi). (6) Yalnız t4g.small; büyük makineye taşınmaz (rapor da taşımıyor).

Koşuda bulunanlar: **`deploy/install.sh`** `ARGUS_TLS=internal` ile ilk kurulumda doğrulamada düşüyor — `write_env`'in `umask 077`'si
kabukta kalıyor, `caddy-root.crt` 600 izinle yazılıyor ve selftest konteyneri (uid 10001) okuyamıyor ("No CA certificates were
loaded"); düzenek dosyayı 644 yapıp `install.sh verify`'ı yeniden koşuyor, kurulum betiği **düzeltilmedi** (bu işin kapsamı dışında).
`install.sh status` `docker compose run migrate`'i bağımlılıklarıyla koşup Postgres'i yalnız `compose.yaml`'dan yeniden yaratıyor (bir
override'ın yayınladığı port kayboldu); Caddy `/ready`'yi dışarıya 404 veriyor (düzenek `/health` kullanıyor). Düzeneğin kendi hataları
(`aws.sh` ilk kez AWS'de koştu): düzeltildi, commit'ler `de4cbdb`, `eef2674`, `f6efd1c`, `e99fb49`, `4025134`.

### G16: SDK maliyeti (2026-11-14, geliştirme makinesi)

`scripts/sdk-cost/run-all.mjs` (yerel ingest taklidi, gerçek örnekler): Apple M2, Node 24.22.2, Chrome 157 headless; yük ortalaması
başta 4. Medyan (en az–en çok), 9 / 7 tekrar.

| Ölçü | Node SDK (`examples/node-basic`) | Tarayıcı SDK (`examples/web-basic`, SDK'sız sayfaya göre fark) |
|---|---|---|
| Soğuk başlangıç | import 15 ms, `init` 2,4 ms (+0,6 ms dosya spool'u açılışı) | navigasyon → init sonrası +9,9 ms; `ScriptDuration` +5,4 ms |
| Bellek | RSS +7,8 MiB, heapUsed +2,3 MiB (init sonrası) | JS heap +273 KiB |
| Paket / indirme | — | app.js +82,6 KB ham, +27,5 KB gzip |
| Ağ, olay başına | sürekli akışta 70 B (gzip, 50 olay / istek); örnek betik 247 B | sayfa yükü 469 B, 7 tıklama 320 B (preflight dahil) |
| CPU, olay başına | 134 µs dosya spool'uyla (emit + spool + gzip + gönderim), 46 µs bellek spool'uyla; API çağrısının kendisi 21–23 µs | — |

Uzun yaşayan Node worker'ı (`node-memory-growth.mjs`, gc() sonrası heapUsed eğimi, eşik 64 KiB/dk):

| Varyant | Sonuç |
|---|---|
| ingest açık, 600 sn, ≈ 154 olay/sn | **geçti**: 31,8 KiB/dk; RSS 24 → 111 MiB'da düzleşti |
| SDK'sız aynı worker (`NO_SDK=1`), 600 sn | 12,1 KiB/dk; RSS 22 → 26 MiB |
| ingest kapalı, 600 sn, ≈ 614 olay/sn — **düzeltmeden önce** | **kaldı**: 130,6 KiB/dk, bekleyen spool yazması 3.630'a kadar (ayrı denemede 500 olay/sn'de 17.650 ve artıyordu), CPU 358 ms/sn |
| ingest kapalı, 600 sn, ≈ 497 olay/sn — **düzeltmeden sonra** (`58205cc`) | **geçti**: 11,8 KiB/dk, bekleyen yazma 0, CPU 54 ms/sn; spool 10.000 olay / 10 MiB sınırında, 294.365 düşüş sağlıkta sayıldı |

**Bulunan ve düzeltilen hata (SDK):** ingest erişilemezken dosya spool'u doluyken her olay ayrı bir yazma + tam budama (≈ 10 bin
kaydın sıralanması, silme işareti) olarak sınırsız bir zincire ekleniyordu; ≈ 150–500 olay/sn üstünde zincir ve heap kesinti sürdükçe
büyüyordu. Artık bekleyen olaylar toplu yazılıyor (parti başına bir yazma, en çok bir budama) ve en çok 1.000 / 4 MiB bekliyor; fazlası
spool'un kendi kuralıyla (en düşük öncelik, en eski) düşürülüp `overflow_<öncelik>` olarak sayılıyor (`packages/sdk-core/test/delivery.test.ts`,
değişiklik kaydı `core-bounded-spool-write-backlog`). Mobil frame süresi, batarya, mobil bellek: **koşulmadı** (cihaz gerekiyor).

**G16: bağımlılık çağrısı başına maliyet (2026-11-14, geliştirme makinesi, paralel işlerle yüklü):** `scripts/sdk-cost/dependencies.mjs`
(Apple M2, macOS 26.6.2, Node 24.22.2, yük ortalaması 60–300; yerel PostgreSQL 18 / Redis 8.10.3, `pg` 8.23.1, postgres.js 3.4.9,
ioredis 5.11.1, BullMQ 5.76.9). Her varyant ayrı süreçte, 7 tur dönüşümlü; düz sürücüye göre ek süreç CPU'su ve ayırma, çağrı başına
medyan (aralık). Duvar saati bu yükte güvenilmez (tablo scriptin çıktısında); CPU süreleri boş makineye göre ≈ 2–3 kat yüksek
(ADR 0016 düşük yükte istek içinde +14–24 µs, dışında +1–3 µs ölçmüştü).

| Çağrı (düz gidiş-dönüş) | istek içinde | istek dışında | kurulu, `init` yok |
|---|---|---|---|
| `pg` `Client.query` PK (≈ 425 µs) | +49 µs (38–88), +4,7 KB | +8 µs (2–21), +1,4 KB | +3 µs, +0 KB |
| `pg` `Pool.query` PK (≈ 300 µs) | +61 µs (47–89), +5,8 KB | +15 µs (5–26), +2,3 KB | +2 µs, +0,1 KB |
| postgres.js PK (≈ 160 µs) | +47 µs (22–65), +4,9 KB | +16 µs (6–25), +1,2 KB | −0 µs, +0,1 KB |
| ioredis `GET` (≈ 280 µs) | +39 µs (23–83), +5,2 KB | +15 µs (−3–47), +1,6 KB | +9 µs, +0,2 KB |
| ioredis 10'luk pipeline, komut başına (≈ 28 µs) | +17 µs (6–39), +4,8 KB | +6 µs (4–11), +1,5 KB | +1 µs, +0,2 KB |
| BullMQ önemsiz iş, ekle + işle (≈ 360 µs) | +365 µs (28–567), +41 KB | — | +26 µs, +0,7 KB |

Yamalı yolun çalıştığı doğrulandı: "açık" süreçlerde başarısız çağrının span'i ve `argus.dependency.stats` sayımları (pg 36.001 çağrı)
yerel ingest taklidine ulaştı; "kapalı" ve "init yok" süreçlerinden hiç olay gelmedi. **Bulunan ve düzeltilen:** `/redis` her komutta
şekil parmak izini (SHA-256) yeniden hesaplıyordu — artık komut + anahtar kalıbı başına bir kez (sınırlı önbellek, 500); istek dışında
`GET` başına ayırma +3,2 → +1,6 KB, istek içinde +6,8 → +5,2 KB (`d140777`, test `dependencies.test.ts`); `/bullmq` iş kimliğini (yürütme
id'si SHA-256) span ve bağlam için iki kez kuruyordu, artık bir kez (`88e78fc`). **Açık:** (1) istek içindeki maliyetin çoğu her başarılı
çağrı için uçuş kaydedici olayının kurulması (ADR 0016'da not edilmiş tembel kurma önerisi; çekirdek değişikliği, yapılmadı); (2) BullMQ'da
iş başına maliyetin çoğu her işin span'inin gönderimi: yerel ağda teslim motoru eşik (50 olay) aşıldıktan sonra istek başına ≈ 2,7 olayla
ardı ardına gönderiyor (≈ 40 KB ayırma / istek) — gerçek ağ gecikmesinde partiler büyür, ama toplama gecikmesi bir çekirdek kararı
(sahibin); (3) ingest erişilemezken `redis` istek dışında 150.000 `GET`'te ilk istatistik gönderiminde ≈ 2 MB'lık bir basamak (spool),
sonra ≈ 3,5 B/çağrı büyüme görüldü — kaynağı bu turda ayrıştırılmadı (erişilebilir ingest ile 4 partide 5–37 B/çağrı, dolan halka).

**RSS'in kaynağı (2026-11-14, geliştirme makinesi, Apple M2, Node 24.22.2, diğer işlerle paylaşılan makine):** heapUsed 12–24 MiB'da
kalırken `heapTotal`'ı büyüten V8'in genç nesli (`new_space`): SDK'lı worker'da 1 → 128 MiB'a çıkıyor, SDK'sızda 1 MiB'da kalıyor
(`--trace-gc-nvp`, her örnekte heap alanları; old space 8–22 MiB, external 4–11 MiB). V8 genç nesli, scavenge'lerden sağ çıkan bayt
toplamı kapasiteyi geçtikçe ikiye katlıyor ve yalnız ayırma hızı ≈ 1 MB/sn'nin (1000 B/ms) altına düşünce ya da belleği azaltan bir GC'de
küçültüyor; Node 24'te üst sınır 128 MiB (`--max-old-space-size` değiştirmiyor, yalnız `--max-semi-space-size`). SDK'sız worker
0,53 MB/sn ayırıyor (küçülüyor); SDK'lı 3,7 MB/sn (ingest açık) – 23 MB/sn (kapalı) ayırıyordu. SDK'sız kontrol (aynı worker + 2,7 MB/sn
sentetik ayırma, 100 KiB/sn sağ kalan) da 16–32 MiB'a büyüdü, yalnız bir bellek azaltan GC'de küçüldü: etki SDK'ya özgü değil, ayırma
hızına bağlı. Örnekleyen heap profili (toplanan nesneler dahil, 60 sn) ile yol başına ayırma, KiB/sn, ≈ 153 olay/sn:

| Yol | Önce (ingest açık / kapalı) | Sonra |
|---|---|---|
| Dolu spool'un her yazmada budanması (`planPrune`: 10 bin kaydın kopyası + sıralama) | 9 / 4.128 | 0 / 0 (`SpoolIndex`: budama attığı kadar) |
| Anahtar hassaslık kontrolü (`isSensitiveKey` → `keySegments`, her olayda her anahtar) | 430 / 429 | 0 (anahtar başına hüküm, sınırlı önbellek) |
| Batch kurma (`device`/`app` için olay başına `JSON.stringify`, `delete` ile kopya) | 286 / 5 | 50 / 1 |
| Kimlikler (`uuidv7`: ara stringler, id başına tampon) | 208 / 204 | 21 / 19 |
| Scrubber toplam (yukarıdaki anahtar kontrolü dahil) | 629 / 618 | 189 / 186 |
| Dosya spool'u yazma (satır + `appendFile` aç/yaz/kapa; sonra açık segment) | ≈ 378 / 377 | ≈ 350 / 343 |
| Gönderim (`sendBatch` + taşıyıcı: gövde JSON, gzip, undici `fetch` ≈ 32 KB/istek) | ≈ 748 / — | ≈ 478 / — |
| Toplam süreç (SDK'sız worker 635) | 3.874 / 7.822 | 2.844 / 2.102 |

SDK'nın eklediği ayırma ≈ 3,2 → 2,2 MiB/sn (açık) ve ≈ 7,2 → 1,5 MiB/sn (kapalı). zlib: istek başına gzip akışı (≈ 3–5 istek/sn)
ölçülebilir RSS bırakmıyor (600 gzip, arada GC: +2 MiB; senkron ve küçük pencere aynı). Eşleşmiş 600 sn koşular (önceki SDK `1354eba`
ile sonraki aynı anda, her biri SDK'sız eşiyle aynı anda; RSS = analiz penceresi medyanı):

| Varyant (≈ 153 olay/sn, RATE 25) | Önce | Sonra | SDK'sız eş |
|---|---|---|---|
| ingest açık | RSS 76,6 MiB (**+50,6**), new space 64 MiB, CPU 43,8 ms/sn | RSS 64,2 MiB (**+38,0**), new space 64 MiB, CPU 36,5 ms/sn | 26,0–26,2 MiB |
| ingest kapalı (spool 10.000 olayda) | RSS 184,6 MiB (**+158,3**), new space 128 MiB, CPU 75,8 ms/sn | RSS 92,2 MiB (**+66,1**), new space 128 MiB, CPU 35,6 ms/sn | 26,1–26,3 MiB |

Hedef (SDK'sız worker'a göre < 30 MiB) **tutmadı**: iki varyantta da kalan, V8'in genç neslinin büyümesi (aynı 600 sn içinde önceki
kod da sonraki de 64 / 128 MiB'a çıktı; sonrakinde daha geç ve RSS'e daha az yansıyor). Bunu bu worker'da önlemenin tek yolu SDK'nın
ayırmasını ≈ 0,4 MB/sn'nin (olay başına ≈ 2,6 KB) altına indirmek; bir olayı spool satırı ve batch gövdesi için iki kez serileştirmek
bile bu kadar tutuyor. Gerçek bir uygulama kendi işiyle 1 MB/sn'yi zaten aşar ve genç nesli SDK olmadan da büyür; burada ölçülen
SDK'sız worker çıplak bir `node:http` sunucusu. Kontrol, host'un seçimi olan `--max-semi-space-size=8` ile (iki worker'a da; 300 sn,
eşleşmiş): ingest açık önce +24,2 / sonra +23,9 MiB (**sınır içinde**, new space 16 MiB), kapalı önce +38,2 / sonra +35,5 MiB (new
space 16 MiB; kalan RAM'deki 10 MiB'lık spool: dosya spool'u her canlı kaydı bellekte de tutuyor, heapUsed 21–24 MiB). SDK V8 bayrağı
koymuyor; host için seçenek `packages/sdk-node/README.md` "Memory" bölümünde. Sahibin kararı (2026-11-14): sonuç kabul, yeniden
tasarım yok; 30 MiB **karşılanmamış hedef** olarak kalıyor. `node-memory-growth.mjs` SDK'sız eşi aynı anda koşturup RSS farkını
bugünkü duruma göre gerilemeye karşı doğruluyor: varsayılan sınır ingest açık 45 MiB, kapalı 80 MiB (RATE 25, 600 sn; üç koşu
38,0 / 38,4 / 38,9 ve 66,1 / 67,5 / 68,9 MiB — yayılma 0,9 / 2,8 MiB; pay en yükseğin ≈ % 15'i, genç neslin bir adım büyümesi
≥ 25 MiB ekler). Makine yükü karara girmiyor: aynı makinede aynı anda koşan SDK'sız eşle karşılaştırılıyor, pencere medyanı tek
sıçramaları dışarıda bırakıyor; otomatik yeniden koşu yok (kalınca bir kez tekrar, gerileme yine kalır).

## Ölçülmeyenler
Migration 0011'in `events` üzerindeki iki kısmi indeksinin (`events_capture`, `events_digest`) yazma maliyeti: **ölçülemedi** — deneme
sırasında makinenin yük ortalaması 12–26 idi, aynı ifadenin tek koşuları 4 sn ile 87 sn arasında değişti. Sessiz makinede tekrarlanmalı.
Akış / performans rollup'ları (ADR 0013): `fsync` açıkken, dolu tablolarla ve gerçek trafik karışımıyla **ölçülmedi**; `issue_occurrences_operation`
kısmi indeksinin yazma maliyeti ayrıca ölçülmedi; sinyal değerlendirmesi yalnız sentetik kova satırlarıyla ölçüldü; birden çok worker
sürecinin katlamayla birlikte üretim hacmindeki davranışı ölçülmedi (iki süreçli doğruluk e2e testli).
Kapasite (üretim biçiminde): t4g.small için ölçüldü (yukarıda, AWS 2026-11-14: ≈ 167 olay/sn sürekli); 14 günlük denge hacminde
(milyonlarca olay) ve başka makine tiplerinde **ölçülmedi**; ADR 0027'nin ACK ölçütüyle sürdürülen adım yok (en düşük hızdaki ACK sapması, incelenmedi). Mobil frame süresi, batarya, mobil bellek: **ölçülmedi** (cihaz gerekiyor).
Docker image'ı ve Compose profili: her push'ta CI (`image.yml`) amd64 + arm64 için build edip profili (Postgres 18, migrate,
server, worker, bootstrap) ayağa kaldırıyor; staging bu profille çalışıyor. `deploy/install.sh` boş makinede denenmedi.
Lisans kaydı metadata düzeyinde; hukuki inceleme değil.
