# İş sırası (canlı)

Tek kaynak: sıradaki iş bu listenin ilk açık maddesidir. Bir madde ancak kabul ölçütü gerçek ortamda ya da
testle kanıtlanınca kapatılır; geçici çözüm kapatma sayılmaz, "bilinen sınır" olarak yazılır.

Değişmez kurallar: SNK'yi (saatinekadar) çökertme ve yavaşlatma; prod deploy'u gece tetikleme; mobil mağazaya
hiçbir şey gönderme; npm yayını 2FA ister, sahibi uyanıkken çıkar (bekleyenler aşağıda); ClickHouse ve hosted
sürüm kapsam dışı; panel görünümleri en sona.

## A. Ana plan (P2 / P2.5)

- [ ] A1. **Yayınlanacak sürüm: altı paketin hepsi 0.5.0** (main'de, testler yeşil; `core` 0.4.0 npm'de ama diğerleri 0.3.0'da kaldı). 2FA onayı sahibinden: her paket ayrı onay istiyor. Kalıcı çözüm A10 (Trusted Publisher)
  - **0.4.0 olarak derlenen `react-native` yayınlanmamalı:** Metro altında isteğe bağlı modüller yüklenmiyor (0.2.0'dan beri; npm'deki 0.3.0 da etkili). Düzeltme main'de; `core` + `react-native` + `expo` birlikte 0.5.0 olarak çıkmalı, diğerleri de aynı sürüme alınır
- [ ] A2. SNK web: 0.4.0'a geçiş, tarayıcı DSN'i çalışma zamanında (`ARGUS_BROWSER_DSN`), artifact set kimliği otomatik, örnekleme oranı; dev'de gerçek tarayıcıda doğrulama (A1'e bağlı)
- [ ] A3. SNK kotası **ayarlandı** (sunucuda: telemetri 6.000/dk, ağ olayları 3.000/dk, hata 1.200/dk; crash hiç düşmez). Dayanak: günlük ~10 bin ziyaretçi tahmini ≈ ortalama 420 olay/dk, 10 kat tepe payı. Açık kalan: web tarayıcı örnekleme oranı (`sampleRate`, `webVitals.sampleRate`) — A2 ile birlikte
- [ ] A4. #924 (web) merge; dev deploy doğrulaması. **#923 (workers) merge edildi (2026-11-13) ve dev'e çıktı: deploy + smoke yeşil, workers main sürümünde `ARGUS_DSN` ile çalışıyor.** #924, A2'yi (0.4.0) bekliyor
- [ ] A5. SNK admin ve ajans entegrasyonu (web deseni)
- [ ] A6. SNK mobil: kod entegrasyonu taslak PR #927'de (typecheck, 1538 test, mobil kapıları, `expo export` iki platformda, Android prebuild + Gradle yapılandırması geçti). **Hiçbir cihazda denenmedi; iOS hiç derlenmedi.** Merge için kalan: aşağıdaki SDK düzeltmeleri yayınlanıp PR sadeleşecek, sonra cihazda doğrulama. Mağazaya gönderim yok
  - SDK (entegrasyonun bulduğu, düzeltiliyor): Metro altında isteğe bağlı modüller yüklenmiyor; expo ↔ react-native tip uyuşmazlığı; native crash raporları `beforeSend`e uğramıyor; MMKV tabanlı kalıcı kuyruk yok
- [ ] A7. Sentry'nin SNK'den tamamen kaldırılması (paketler, `withSentryConfig`, CSP, gizlilik metni); `SENTRY_ENVIRONMENT` / `SENTRY_RELEASE` adları başka yerlerde yük taşıyor, dokunulmaz
- [ ] A8. Prod için Argus DSN ve env hazırlığı (deploy sahibi yapar)
- [ ] A9. Tek komut sunucu kurulumu boş makinede (repo herkese açılınca)
- [ ] A10. npm Trusted Publisher kaydı (sahibi npm sitesinde)
- [x] A11. Küçükler: izleyici "düzeldi" bildirimi (`notify_recovery`, kural başına isteğe bağlı); alarm kuralı düzenleme (`PATCH …/alert-rules/{id}`: aç/kapat, hedef, secret yenileme); yeni ingest yazmasının hız ölçümü (tek release'te kabul p95 iki katına çıkıyordu → scope satırı ingest'ten en çok saniyede bir yazılıyor, `STATUS.md` "Ölçümler"); node testlerindeki tek seferlik düşme (zamanlayıcı sırasına bağlı `rejection-late-handled` senaryosu düzeltildi). Bilinen sınır: düşme yük altında 50 turda yeniden üretilemedi, neden CPU açlığı benzetimiyle gösterildi; ölçüm `fsync=off` geliştirme makinesinde

## B. P3 / P4'ten öne alınanlar

- [x] D1 regresyon, D2 etki, D5 düzeltme doğrulaması (API + MCP)
- [x] B1. D3 ajan kök neden hipotezleri (bütçe tavanlı): API + MCP, sahte sağlayıcıyla uçtan uca testli (`crates/e2e/tests/triage.rs`), ADR 0008
  - Bilinen sınır: **gerçek Anthropic API'sine karşı hiç çalıştırılmadı (anahtar yoktu)**; istemci yalnız yerel HTTP sunucusuna karşı testli. Anahtar gelince: `cargo test -p argus-server -- --ignored real_api`, ardından gerçek bir issue üzerinde bir çalıştırma ve maliyet kaydının sağlayıcı faturasıyla karşılaştırılması
  - Bilinen sınır: hipotez kalitesi ölçülmedi (değerlendirme seti yok); panel ekranı yok (D bölümü)
- [x] B2. E1 mobil için Rust çekirdek — `crates/mobile-core` (MIT), karar ve sayılar `docs/adr/0009-mobile-rust-core.md`. **Varsayılan KAPALI**; `@getargus/expo` eklentisinde `rustCore: true` ile açılır
  - Çekirdekte tek uygulama: temizleme (wire-v1 §10), olay sığdırma ve sınırlar, kalıcı kuyruk (sıra, TTL, boyut tavanı, düşürme önceliği, aynı olay kimliğinin yerinde güncellenmesi), batch kurma, teslimat durumu (geri çekilme, devre kesici, olay bazında sonuçlar), yerel rapordan `crash` olayına dönüşüm. Çökme yakalama Rust'ta değildir (KSCrash / Java işleyicisi); çekirdek ağ çağrısı yapmaz
  - TypeScript SDK ile birebir aynı davranış, ortak örnek kümesiyle kanıtlı: `fixtures/conformance` (2283 örnek), hem `cargo test` hem vitest tarafından koşulur; bir taraf değişirse diğeri kırılır
  - Paketleme: iOS XCFramework + Android `.so` (3 ABI) `scripts/mobile-core-build.sh` ile tekrarlanabilir biçimde üretilir, `@getargus/expo` paketinin içinde gider (uygulamada Rust gerekmez), depoya girmez; CI her değişiklikte, yayın iş akışı etiketli commit'ten derler. Açmayan uygulamaya sıfır bayt eklenir
  - Açıkken: yerel kod ile JS **tek kuyruğu** paylaşır; `beforeSend` kancası olmayan uygulamada çökme raporu bir sonraki açılışta JS başlamadan önce çekirdekte temizlenip kuyruğa alınır; kancası olan uygulamada rapor eskisi gibi JS'ten geçer
  - Gerçek ortam: iOS simülatör (26.4) ve Android emülatör (API 34), Release build — çökme matrisi çekirdek açık ve kapalı aynı sonucu veriyor; çevrimdışıyken uygulama öldürülünce kuyruk korunuyor; ACK kaybında tek kayıt (Android); dolu kuyrukta önce düşük öncelikli olaylar düşüyor (`scripts/mobile-core-device-check.sh`)
  - **Bilinen sınırlar:** teslimatı hâlâ JS başlatır — çekirdekteki teslimat durum makinesi test edildi ama yerel koddan sürülmüyor (JS hiç açılmadan gönderim için ingest anahtarının yerel yapılandırmaya girmesi gerekir; ayrı karar). JS olayları kuyruğa girmeden önce TypeScript ile temizlenir (ikisi eşit kanıtlı). Fiziksel cihazda denenmedi. Varsayılanı açmak ayrı bir karar
  - **Yayın notu (A1):** `@getargus/expo` artık derlenmiş çekirdek olmadan paketlenmez (`prepack`). Elle yayından önce `scripts/mobile-core-build.sh` çalıştırılmalı (rustup, Xcode, Android NDK 27.1); etiketle yayında iş akışı kendisi derler. Paket 106 KB → 2,2 MB
- [x] B3. E2 otomatik düzeltme çalıştırıcısı + F12 devir sözleşmesi + F3'ün PR → release → doğrulama bağlantısı: `argus-fix-runner` (ayrı ikili), `GET …/handoff`, MCP `get_issue_handoff`, `argus handoff`, düzeltme denemeleri API'si, `fix` anahtar türü; ADR 0010, `docs/protocol/handoff-v1.md`, `docs/fix-runner.md`. Testler: `crates/e2e/tests/handoff.rs`, `crates/fix-runner/tests/runner.rs`
  - Bilinen sınır: **gerçek bir projede uçtan uca çalıştırılmadı.** Claude Code bağdaştırıcısı yalnız oyuncak depoda iki kez gerçek çalıştı; `gh` ve gerçek uzak depo hiç kullanılmadı (vekil komut + yerel çıplak depo)
  - Bilinen sınır: **Linux `bwrap` kum havuzu hiç çalıştırılmadı** (yalnız macOS `sandbox-exec` testli); Linux CI'da `cargo test -p argus-fix-runner` koşulmalı
  - Bilinen sınır: merge ve release bildirimi elle / CI adımıyla (`argus fix-attempt update`); Argus depoyu görmediği için beyanı doğrulamaz. Panel ekranı yok (D bölümü)
- [x] B4. Mobil performans ölçümü — web'deki Web Vitals'ın karşılığı. `@getargus/react-native` iki `navigation` olayı yollar:

## C. Özellik listesi (A ve B bittikten sonra) — `p3-inceleme-ve-ajan-kapsam.md` F1–F12

Sıra: F1, F2, F3, F4 (P0) → F5–F9 (P1) → F10–F12 (P2).

- [x] F1. Nedensellik grafiği: kanıtlı kenarlar (`proven | inferred | correlation_only`), kök adayları / sonuçlar / kanıtsız yakın hatalar, issue'lar arası birikim (worker `link_causal` işi), dürüst boşluklar; `GET …/issues/{issue}/causal-graph`, `GET …/events/{event_id}/causal-graph`, MCP `get_causal_graph`, paket ve devir belgesinde özet, triage aracında `edge:` referansı; ADR 0011, migration 0011. Testler: `crates/e2e/tests/causal.rs`, `crates/server/src/causal/`
  - Çözüldü (ADR 0011 ek 1): **tarayıcı ve mobil SDK hatayı, onu doğuran isteğin `trace_id` + `span_id`'siyle damgalıyor** (yalnız nesne kimliğiyle: `fetch`'in reddettiği hata, `Response`/XHR'ı tutan hata, tRPC `meta.response`, `linkErrorToResponse`, `captureException(err, { response })`; zamana göre asla). Tarayıcı hatası → istek → sunucu işleme → sunucu hatası zinciri `proven`; gerçek Chrome koşusu bunu doğruluyor (`scripts/p1-real-e2e-check.py`). Her istek artık kendi span'i; yayılmayan istek `trace_propagated: false` taşır
    - Kalan sınır: `response.clone()`, yanıtın gövdesinden üretilip yanıtı tutmayan hata (ör. `res.json()` sonrası düz `new Error`), ortak `AbortSignal` nedeni ve iptal edilen istek bağlanmaz; bunlar `preceded` kalır. React Native gerçek cihazda/Hermes'te koşulmadı (yalnız XHR-üstü-fetch sahtesiyle testli)
  - Çözüldü (ADR 0011 ek 1): **BullMQ `execution_id` artık temizleyiciye takılamıyor** — `ex1` + 32 harf (kuyruk adı, iş kimliği ve oluşturma zamanının özeti; rakam yok). `job_id` ve kuyruk adı uygulama metni olarak temizlenmeye devam eder, kimlik onlara bağlı değil. Monitor `check_in_id` / `monitor` ve `app.build` gibi protokol kimlikleri için temizleyicide kapalı, konumsal istisna listesi (wire-v1 §10, §10.1 kimlik tablosu)
    - Kalan sınır: 0.5.0 ve öncesi SDK'ların `<id>@<ms>` biçimi onda bir hâlâ `[card]` olur; motor bunu `job_identity_redacted` diye söylemeye devam eder (eski veri ve yükseltilmemiş SDK'lar için). Kimlik biçimi değiştiği için yükseltme anında süren bir işin denemeleri iki ayrı yürütme gibi görünür
  - Bilinen sınır: issue'lar arası sayılar alt sınırdır — bağ, inceleme anında (30 sn + kuyruk) iki hata ve aradaki span'ler gelmişse saklanır; geç gelen telemetri yeniden incelenmez. Zaman çizgisi süresi (14 gün) dolan olay için graf tek düğümdür
  - Bilinen sınır: yük testi yok, iki yeni kısmi indeksin ingest maliyeti ayrıca ölçülmedi; panel ekranı ve CLI komutu yok (D bölümü)
- [x] F2. Şüpheli commit ve kod sahipliği: build hattı commit verisini yükler (`argus-build commits`, `withArgus`; sha, parent, yazar adı, konu, değişen yollar ve satır aralıkları — içerik yok; `CODEOWNERS` kuralları), sunucu depoyu hiç görmeden release'ler arasındaki commit'leri hata yoluyla kesişime göre sıralar (`line_overlap` > `function_overlap` > `file_overlap`), sahipleri ve boş/zayıf cevabın nedenini söyler. `GET …/issues/{issue}/suspect-commits`, `GET …/releases/{release}/commits`, paket + devir belgesi, MCP `get_suspect_commits`, triage aracı; düzeltme denemesinin commit'i release'te görülünce `observed`. ADR 0012, `docs/protocol/commits-v1.md`. Testler: `crates/e2e/tests/commits.rs`, `packages/build-tools/test/commits.test.ts`
  - Bilinen sınır: kesişim nedensellik değildir; fonksiyon sınırı bilinmediği için `function_overlap` 20 satır yakınlıktır; tam blame yok ("bilinen aralıkta son değiştiren")
  - Bilinen sınır: yalnız build'in gönderdiği veri — sığ klon / ilk build / verisi olmayan release aralığı eksik bırakır (cevap söyler); eski release'ler için geri doldurma yok; native build kancası yok (CI adımı)
  - Bilinen sınır: **gerçek bir büyük depoda denenmedi** (yalnız geçici git depoları + `examples/next-trpc` ile bir gerçek çalıştırma); GitLab `CODEOWNERS` bölümleri yorumlanmaz; panel ekranı yok (D bölümü)
  - Yayın: `@getargus/build-tools` değişti (0.5.0 içinde birikiyor, A1)

## D. En son

- [ ] Panel: regresyon, etki, düzeltme doğrulaması, kota ekranları; inceleme öncelikli issue sayfası (D4); triage ayarları, issue sayfasında hipotezler ve bütçe; issue sayfasında devir belgesi (güç, kod konumları, test beklentisi) ve düzeltme denemeleri (PR → release → doğrulama satırı), `fix` anahtarı oluşturma; issue ve olay sayfasında nedensellik grafiği (kök adayları, sonuç kümesi, güç etiketli kenarlar, boşluklar; `correlation_only` kenarlar görsel olarak ayrı), issue listesinde "şunun sonucu" rozeti
- [ ] Panel (F2): issue sayfasında şüpheli commit listesi (güç etiketi + kanıt: frame, hunk, dosya), aralık durumu (tam / eksik ve nedeni), sahipler; release sayfasında build'in yüklediği commit'ler; düzeltme denemesinde `observed` rozeti
