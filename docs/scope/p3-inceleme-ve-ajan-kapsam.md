# P3 — İnceleme, etki ve ajan (kapsam)

Durum: **sürüyor** — D1, D2, D3, D5, F1, F2, F4 ve F5 tamam (API + MCP; panel ekranı D4'te). D3'ün gerçek sağlayıcı yolu anahtar olmadığı için denenmedi. Karar tarihi 2026-11-13. P2.5 ve P2'nin kalanı ile birlikte yürür.

Hedef: Argus hatayı göstermekle kalmaz; neyin bozduğunu, kimi etkilediğini ve düzelip düzelmediğini söyler.

## Dış değerlendirmenin "belirsiz / kısmi" bulduğu noktalar

Her biri için önce mevcut durum denetlenir (kod + test), README'de kanıtıyla yazılır, eksik kapatılır.

| Konu | Değerlendirme | Yapılacak |
|---|---|---|
| Etkilenen kullanıcıları bulma | Kısmi kanıt | ✅ D2. Önceden yalnız issue başına iki ayrık sayı vardı (`sessions_affected`, `subjects_affected`; pencere yok, eksik veri beyanı yok). Şimdi kullanıcı / oturum / kritik akış etkisi, issue ve release düzeyinde, alt sınır etiketiyle |
| Regresyon tespiti | Belirsiz | ✅ D1. Önceden: issue bazında `resolved → regressed` + elle çağrılan `releases/compare`. Şimdi worker her release için kararı kendisi üretip saklıyor |
| Düzeltme doğrulaması | (README'de yoktu) | ✅ D5. Önceden yalnız "tekrar görülürse `regressed`" vardı; "yeterli trafik geldi, görülmedi" durumu yoktu |
| Ajana kod değişikliği önerme | Kısmi | Kaynak referanslı inceleme paketinden yama önerisi (öneri; uygulama P4 çalıştırıcısında). D3 hipotez üretir, yama önermez |
| İnceleme merkezli panel | Belirsiz | Issue listesi yerine bağlantılı zaman çizgisi, release ve kod kanıtı öne çıkar |

## İşler

| # | Öncelik | İş | Kabul |
|---|---|---|---|
| D1 ✅ | P1 | Otomatik regresyon tespiti | Yeni release'in başlattığı ve geri getirdiği hatalar, o release görüldükten sonra elle sorgu olmadan listelenir; yanlış pozitifi sınırlayan eşik ve gözlem penceresi belgelidir |
| D2 ✅ | P1 | Etki analizi | Bir hata için: etkilenen kullanıcı, oturum, ve işaretlenmiş kritik akış (operation) sayıları; örneklemeli veride sayının güven aralığı ya da "alt sınır" olduğu açıkça belirtilir |
| D3 ✅ | P1 | Ajan kök neden hipotezleri | Ajan olası nedenleri kanıt referanslarıyla (olay, frame, commit, release) sıralar; kanıtsız iddia çıktıya giremez; bütçe tavanı zorunlu |
| D4 | P2 | İnceleme öncelikli arayüz | Issue sayfası tek ekranda zaman çizgisi + release + kod kanıtını bağlar |
| D5 ✅ | P2 | Düzeltme doğrulaması | "Şu release'te düzeltildi" işaretinden sonra hatanın o release ve sonrasında görülüp görülmediği izlenir; yeterli trafik gelmeden "doğrulandı" denmez |

## Tamamlananlar (D1, D2, D5)

Kurallar, eşikler ve gerekçeleri: `docs/adr/0007-release-regressions-impact-fix-verification.md`. Kanıt: `crates/e2e/tests/insight.rs`
(8 test, gerçek ingest + worker) ve `crates/domain/src/regression.rs` birim testleri. README'de "What Argus answers" tablosu.

**D1 — otomatik regresyon tespiti.** `GET …/releases/{release}/regressions`, MCP `get_release_regressions`.
- Release sırası: ortam + platform başına sunucunun release'i ilk gördüğü an (semver değil; gerekçe ADR'de).
- Karar worker'da, olaylar geldikçe üretilir ve saklanır (`release_scopes`, `release_issues`; olay başına tablo taraması yok,
  release başına 30 sn'de en fazla bir değerlendirme): `introduced`, `regressed`, `escalated`, aday olarak `first_seen_unconfirmed`.
- Eşikler: iki tarafta da en az 30 oturum (oturum yoksa 300 telemetri olayı); `introduced` için p < 0,05, `escalated` için en az
  5 etkilenen birim + oran ≥ 2× + p < 0,01. Hacim yetmiyorsa karar verilmez (`insufficient_data` / `no_baseline`) ve cevap bunu söyler.
- `regression` alarm kuralı: geri gelen hata için bir kez (eskisi gibi, durum geçişinde), oranı artan hata için release başına bir kez.

**D2 — etki analizi.** `GET …/issues/{issue}/impact`, issue detayı, inceleme paketi, release regresyon özeti; MCP `get_issue_impact`.
- Zaman penceresinde ayrık kullanıcı (subject), oturum ve operasyon sayıları; ilk/son görülme; release kırılımı.
- Kritik akışlar adıyla ve sonuç dağılımıyla (`ok` / `error` / `cancelled` / `unknown`) listelenir. Bunun için SDK artık
  `startOperation(ad, attrs, { critical: true })` işaretini olayın `attributes.critical` alanında gönderiyor (önceden yalnız cihazda kalıyordu).
- `coverage` her sayıyı `exact` ya da `lower_bound` diye etiketler, `warnings` nedenini yazar.

**D5 — düzeltme doğrulaması.** `GET …/issues/{issue}/fix-verification`, `GET …/fix-verifications`; MCP `get_fix_verification`.
- `awaiting_traffic` → `verified` ya da `recurred`; taban kaydı olmayan çözümler `not_tracked`.
- "Yeterli trafik": düzeltmeyi taşıyan release'lerde (adı verilen ve ondan sonra görülenler), düzeltme öncesi oranla üç tekrar
  beklenecek kadar oturum/olay, en az 30 oturum. Bu sayıya ulaşılmadan `verified` denmez; düzeltme öncesi oran bilinmiyorsa hiç denmez.

**Sınırlar (bilerek açık bırakılanlar)**
- İstatistik, nedensellik değil: `introduced` "ilk kez burada gözlendi ve önceki sürümlerde görülecek kadar trafik vardı" demektir.
  Kademeli yayın farklı kullanıcı kitlesine ulaşır; eşikler bunu düzeltmez.
- Paydalar saklanan telemetridir. Oturumsuz (backend) kapsamda payda telemetri olayıdır; iki release arasında örnekleme/kota ayarı
  değişirse oran kayar (cevap uyarır). Hata kotası hata düşürdüyse sayılar alt sınırdır.
- Kullanıcı sayısı doğrulanmamış `subject_id` beyanlarının sayısıdır; anonim oturumlar bu sayıya girmez.
- Operasyon adı ve sonucu yalnız zaman çizgisi saklandığı sürece (14 gün) ve örneklenip atılmadıysa bilinir; `critical` işareti
  bu değişiklikten önceki SDK sürümlerinde yoktur.
- Karar 30 sn + kuyruk gecikmesiyle gelir; release ilk görüldükten 14 gün sonra dondurulur. Özetler 90 gün saklanır.
- Eşikler sabittir (proje bazında ayarlanamaz). Yük testi yapılmadı. Panel ekranı yok (D4).

## Tamamlanan: D3 — bütçeli triage ajanı

Tasarım, tehdit modeli, bütçe kuralları ve sağlayıcıya ne gönderildiği: `docs/adr/0008-triage-agent.md`. Kanıt:
`crates/e2e/tests/triage.rs` (8 test; gerçek Postgres + worker, sahte sağlayıcı) ve `crates/server/src/triage/` birim testleri.

- **Varsayılan kapalı, proje bazında.** `GET/PUT …/settings/triage`: `enabled`, `monthly_budget_usd_cents` (aylık kesin tavan),
  `max_rounds` (ilk tur + en fazla 2 araştırma turu), `min_level`, `triggers` (`new_issue`, `regression`), `model`
  (varsayılan `claude-sonnet-5-5`). Sunucuda `ARGUS_TRIAGE_ANTHROPIC_API_KEY` yoksa açılamaz (`triage_not_configured`).
- **Yalnız kanıt.** Model, MCP köprüsünün arkasındaki aynı okuma fonksiyonlarını kullanır (paket, olay, oturum zaman çizgisi,
  etki, release regresyonları, düzeltme doğrulaması); yalnız o projeyi ve o issue'yu görür. Yazma aracı yoktur.
- **Olay içeriği güvenilmez veridir.** Yakalanan metin modele yalnız etiketli kanıt blokları içinde gider; "önceki talimatları
  yok say" diyen bir hata mesajı ne araç listesini ne kuralları değiştirir (iki ayrı testle kanıtlı).
- **Denetlenebilir çıktı** (sürümlü JSON): sıralı hipotezler; her birinde ifade, güven (`low | medium | high`, yüzde yok),
  destekleyen ve çelişen kanıt referansları, eksik veri, önerilen sonraki kontroller; ya da açıkça `no_hypothesis`.
  Referansı o çalıştırmada Argus'un döndürdüğü bir şeye çözülmeyen iddia hipotez olarak saklanmaz. Durum hiçbir zaman
  "kök neden bulundu" değildir.
- **Yarışılamayan bütçe.** Her model çağrısından önce en kötü durum maliyeti transaction içinde ayrılır (proje + takvim ayı,
  UTC); sığmayan çağrı yapılmaz, çalıştırma `budget_exhausted` olur. Çağrıdan sonra gerçek kullanım (sağlayıcının bildirdiği
  token sayısı × fiyat tablosu) düşülür. Her çalıştırma `triage_runs` tablosunda: token, maliyet, tur, sonuç, model, süre.
- **API + MCP.** `GET …/issues/{issue}/triage` (son sonuç + çalıştırma geçmişi + ay içi harcama ve kalan bütçe),
  `POST …/issues/{issue}/triage` (elle çalıştırma; admin; bütçeye tabi), issue detayı ve inceleme paketinde özet;
  MCP `get_issue_triage`. Triage alarm göndermez, issue durumunu değiştirmez.

**Sınırlar (bilerek açık bırakılanlar)**
- **Gerçek sağlayıcı yolu denenmedi: API anahtarı yoktu.** Anthropic istemcisi yerel bir HTTP sunucusuna karşı (istek biçimi,
  başlıklar, yeniden deneme, hata işleme) ve belgelenen yanıt biçimine karşı test edildi; gerçek API'ye karşı değil.
  Anahtar varken çalışan test: `cargo test -p argus-server -- --ignored real_api`. O geçene kadar istemci doğrulanmamış sayılır.
  Gerçek model çıktısı hiç değerlendirilmedi; hipotez kalitesi bilinmiyor, RFC §18'deki değerlendirme seti yok.
- Sunucu referansın *var olduğunu* doğrular, iddiayı *desteklediğini* değil. Prompt enjeksiyonu azaltılmıştır, çözülmemiştir:
  model gösterilen kanıt hakkında ne yazacağı konusunda yine yönlendirilebilir; yapamayacağı şey eylemde bulunmak, proje
  dışını okumak ya da referanssız iddia saklatmaktır.
- Rezervasyon kasıtlı olarak fazla tahmin eder (girdi için 3–4 kat); küçük bütçenin son kısmı kullanılamaz.
- Commit kanıtı artık var (F2: `get_suspect_commits` aracı ve `commit:<sha>` referansı); diff gövdesi yine yok, ajan
  yalnız hangi commit'in hangi satır aralığını değiştirdiğini görür. Aynı kanıt için önbellek yok. Ani artış (spike) tetikleyicisi yok. Tur sınırı çalıştırma başınadır; tekrar geri gelen issue yeniden çalışır.
- Triage açılınca model sağlayıcısı alt işleyen olur ve veri yurtdışına aktarılır (RFC §20); karar işletmecinindir.
- Panel ekranı yok (D4).

F6 ve F12 ile ilişki: saklanan belgenin biçimi F6'nın istediği biçimdir (adaylar, destekleyen kanıt, çelişkiler, eksik veri);
F6 kanıtı genişletir (commit, nedensellik grafiği), sözleşmeyi değil. F12 geçerli: ajanın yazma yetkisi ve yama önerisi yok.

## Tamamlanan: F12 — ajan devir sözleşmesi, F3 bağlantısı ve E2 — düzeltme çalıştırıcısı

Tasarım, tehdit modeli, doğrulanan ve doğrulanmayanlar: `docs/adr/0010-handoff-and-fix-runner.md`. Sözleşme:
`docs/protocol/handoff-v1.md` + `handoff-v1.schema.json`. Kullanım: `docs/fix-runner.md`. Kanıt: `crates/e2e/tests/handoff.rs`
(3 test; gerçek Postgres + worker, gerçek source map), `crates/fix-runner/tests/runner.rs` (12 test; gerçek git deposu, sahte ajan).

**E2 ile F12'nin uzlaşması:** Argus sunucusu depo yazma yetkisi tutmaz ve kod değiştirmez. Sunucu belgeyi verir ve
geri bildirileni kaydeder; kodu, kullanıcının kendi makinesinde/CI'ında kendi kimlik bilgileriyle çalışan ayrı bir program değiştirir.

- **Devir belgesi (F12).** `GET …/issues/{issue}/handoff` (`?format=markdown`), MCP `get_issue_handoff`, `argus handoff <issue>`.
  Sürümlü tek belge (`argus.handoff` v1): issue kimliği ve durumu; kanıt (frame başına `resolved / as_reported / unresolved`,
  kısa zaman çizgisi, release aralığı ve kararları, `exact / lower_bound` etiketli etki sayıları); varsa triage hipotezleri
  ("hypothesis, needs verification" etiketiyle); bakılacak kod konumları ve şüpheli kapsam; regresyon testi beklentisi
  (beklenen / gerçekleşen, olaydan bilinen girdiler, bilinmeyenler); kısıtlar (Argus'un bilemeyeceği şeyler açıkça yazılır);
  doğrulama sözleşmesi (ADR 0007: hangi release'ler, ne kadar trafik, durumlar) ve düzeltmenin nasıl geri bildirileceği.
  Source map yoksa belge `weak` olur, kaynak konumu önermez ve bunu ilk uyarıda söyler. Yakalanan metin `untrusted.fields`
  ile işaretlidir; Markdown'da kapatılamayan çit içinde durur.
- **Düzeltme denemeleri (F3 bağlantısı).** `POST/GET …/issues/{issue}/fix-attempts`, `PATCH …/fix-attempts/{id}`
  (`opened → merged | abandoned`; release adı verilince issue o release'te çözüldü sayılır ve D5 doğrulaması bu denemeye bağlanır).
  Issue'da ve doğrulama cevabında görünür: "PR #12 merged in release R → awaiting traffic → verified / recurred".
  Yeni anahtar türü `fix`: okuma + deneme bildirme, başka hiçbir şey. Tenant yalıtımlı (RLS), denetim kaydı var, tekrar gönderim güvenli.
- **Çalıştırıcı (E2).** `argus-fix-runner`, ayrı ikili (başka hiçbir Argus crate'ine bağlı değil). Devir belgesini alır; ayrı bir git
  worktree + yeni dal açar; yapılandırılmış ajan komutunu işletim sistemi kum havuzunda (macOS `sandbox-exec`, Linux `bwrap`),
  süre sınırı ve izinli ortam değişkenleriyle çalıştırır; yol izin listesi + kaldırılamayan yasak liste (CI tanımları, git iç
  dosyaları), dosya/satır sınırı uygular; projenin testlerini koşturur; yalnız geçerse commit atar, isteğe bağlı olarak dalı iter ve
  kullanıcının kendi `gh`'ı ile **taslak** PR açar; denemeyi Argus'a kaydeder. Asla merge etmez, force-push yapmaz, varsayılan dala
  itmez, kirli çalışma ağacında çalışmaz. Commit'e ulaşmayan çalıştırma geride worktree, dal ya da geçici dizin bırakmaz.
  `argus-fix.toml`, `--dry-run`, ayrı çıkış kodları (0–7), isteğe bağlı yoklama (`poll`, varsayılan kapalı).
  Gerçek ajan bağdaştırıcısı: Claude Code (`claude -p --restricted`).

**Sınırlar (bilerek açık bırakılanlar)**
- **Claude Code bağdaştırıcısı yalnız oyuncak bir depoda, ucuz modelle iki kez gerçek çalıştırıldı** (biri kum havuzu içinde): dosyayı
  düzeltti, test ekledi, belgeye gömülü talimatı yok saydı. Gerçek bir projede, gerçek Argus sunucusuyla uçtan uca çalıştırılmadı;
  düzeltme kalitesi ölçülmedi.
- **Linux `bwrap` yolu hiç çalıştırılmadı** (geliştirme makinesi macOS). Her çalıştırmanın başındaki öz-sınama yanlış bayrakta
  çalıştırıcıyı durdurur; yine de Linux'ta test koşulana kadar doğrulanmamış sayılır. Windows desteklenmez.
- **Gerçek `gh` ve gerçek uzak depo hiç kullanılmadı:** taslak PR adımı, argümanları kaydeden bir vekil komutla; itme yerel çıplak depoya test edildi.
- Kum havuzu yazmayı ve ağı sınırlar, okumayı değil; ajan ağa çıkabiliyorsa (barındırılan model) veri sızdırma kanalı ajanın kendi
  araç izinlerine kalır. Testleri geçen ince bir arka kapıyı çalıştırıcı yakalayamaz: her fark insan tarafından incelenmelidir.
- Argus depoyu görmez: "merge edildi", "şu release'te" bildirenin beyanıdır (denetim kaydında kimin bildirdiği yazar).
- Commit kanıtı F2 ile geldi (`code.suspect_commits`, `code.owners`); build commit verisi yüklemediyse belge
  `no_commit_data` der ve şüpheli kapsam yine yalnız stack frame'lerden gelir. Blame ve diff gövdesi yok.
- Başarısız çalıştırma Argus'a kaydedilmez; yoklama durumu yerel dosyadadır (geçici CI'da önbelleğe alınmalı).
- Panel ekranı yok.

## Tamamlanan: F1 — nedensellik grafiği

Kurallar, reddedilen çıkarımlar, depolama/hesaplama kararı ve ölçüm: `docs/adr/0011-causal-graph.md`. Kanıt:
`crates/e2e/tests/causal.rs` (7 test + 1 ölçüm; gerçek ingest, worker, Postgres/RLS) ve `crates/server/src/causal/` birim testleri
(kural başına olumlu + olumsuz durum).

- **Kenar = kanıt.** `GET …/issues/{issue}/causal-graph`, `GET …/events/{event_id}/causal-graph`, MCP `get_causal_graph`.
  Her kenarın türü (`triggered`, `enqueued`, `retried`, `part_of`, `observed_in`, `caused_failure`, `same_error_observed`,
  `preceded`), dayanağı (eşleşen kimlikler), onu üreten kural ve gücü var: `proven | inferred | correlation_only`. Güç, kuralın
  sabit özelliğidir; hiçbir adım yükseltemez. Kural tablosu tek modülde (`causal/rules.rs`) ve her cevapta (`data.rules`).
- **Zaman sırası neden değildir.** Cihaz ve sunucu saatleri hiç karşılaştırılmaz; çalışma zamanları arası yön yalnız
  bağlantılardan gelir (trace parent, geri yansıyan request id, capture id, digest). Aynı çalışma zamanının yan yana
  kaydettiği, hiçbir kimliğin bağlamadığı iki hata `preceded` / `correlation_only` olur ve hiçbir analiz bu kenarı yürümez.
  Saat kayması raporlanır (`clock_skew`), kenar üretmez, silmez, ters çevirmez (testli).
- **Kök adayı ve sonuçlar.** Odak hatadan yukarı doğru kanıtlı en erken hata(lar) (`root_candidates`, yol ve zincirin neden
  orada bittiği ile), aşağı doğru sonuçlar (bir backend hatası ve ürettiği UI hataları tek küme, yönüyle), ve kanıtlı bağı
  olmayan yakın hatalar ayrı listede (`also_happened_unproven`). İşin kökeni (istek → işleme → kuyruk işi) ayrı: `origin`.
- **Issue'lar arası birikim.** Worker her hata oluşumunu gruplandıktan kısa süre sonra (varsayılan 30 sn) sınırlı bir
  komşulukta inceler ve hata→hata bağlarını saklar (`causal_links`, `causal_occurrences`; yalnız kimlik + kural adı).
  "A issue'su incelenen m oluşumun n'inde B'nin sonucu (trace ile kanıtlı)" ham olay taranmadan sayılır. Sayılar alt sınırdır.
- **Dürüst boşluklar.** Karşılığı olmayan istek ("backend işlenmesi yok: enstrümante değil ya da telemetri düştü"),
  alınmamış span, eksik parent, üreticisi bilinmeyen iş, belirsiz request id, düşen telemetri, kesilen trace/graf:
  `warnings`, `data.graph.gaps` ve `coverage.hops` içinde. Çıktı sınırlı (varsayılan 200, en çok 500 düğüm), kesinti işaretli.
- **Paket, devir belgesi, triage.** İnceleme paketinde `causal`, devir belgesinde `evidence.causal` (güç etiketli kök adayları +
  sonuç listesi). Triage ajanı aynı okuma yolunu yedinci araç olarak kullanır; hipotezler `edge:` referansı gösterebilir,
  `correlation_only` kenar destek sayılmaz ve yalnız ona dayanan hipotez saklanmaz.

**Sınırlar (bilerek açık bırakılanlar)**
- **Tarayıcı / mobil hatası, onu doğuran isteğe yalnız nesne kimliğiyle bağlanır** (ADR 0011 ek 1): SDK hatayı isteğin
  `trace_id` + `span_id`'siyle damgalar; `fetch`'in reddettiği hata, yanıtı / XHR'ı tutan hata, tRPC hatası ve
  `linkErrorToResponse` kapsanır. Yanıtı tutmayan elle üretilmiş hata, `response.clone()`, iptal edilen istek bağlanmaz ve
  `preceded` (korelasyon) olarak kalır — zamana bakarak bağ kurulmaz.
- **BullMQ `execution_id` artık rakam içermeyen bir özet** (`ex1…`); temizleyici onu değiştiremez. Eski SDK'ların
  `<id>@<ms>` biçimi onda bir `[card]` olmaya devam eder; motor bunu kimlik saymaz ve söyler (`job_identity_redacted`).
- Bağ, iki hata ve aradaki span'ler inceleme anında (30 sn + kuyruk) gelmişse saklanır; geç gelen telemetri (çevrimdışı
  cihaz) sonradan yeniden incelenmez. Graf ise her okunduğunda yeniden hesaplanır, geç gelen veriyi görür.
- Zaman çizgisi saklama süresi (14 gün) dolunca yalnız hatanın kendisi kalır; graf tek düğüm olur ve bunu söyler.
- Next.js digest'i hatayı tanımlar, oluşumu değil: aynı digest'li birden çok sunucu raporu varsa bağ `inferred`.
- Örneklenip atılan span'ler: hata olayının taşıdığı span/parent kimliğiyle bir sıçrama kurtarılır, daha uzunu kopar.
- Yük testi yok; ölçümler geliştirme makinesinde (`fsync=off`). Yeni iki kısmi indeksin ingest'e etkisi ayrıca ölçülmedi.
- Panel ekranı yok (D bölümü). CLI komutu yok (`argus` üzerinden okuma: API/MCP).

## Tamamlanan: F2 — şüpheli commit ve kod sahipliği

Tasarım, gizlilik seçimleri, puanlama kuralları, doğrulanan ve doğrulanmayanlar: `docs/adr/0012-suspect-commits.md`.
Sözleşme: `docs/protocol/commits-v1.md`. Kanıt: `crates/e2e/tests/commits.rs` (8 test; gerçek ingest + gerçek source map),
`packages/build-tools/test/commits.test.ts` (22 test; gerçek geçici git depoları), `crates/server/src/commits/` birim testleri.

**Temel kısıt:** Argus sunucusu depoyu görmez ve depo kimlik bilgisi tutmaz (ADR 0010). Gerçekleri, checkout'a sahip olan
build hattı gönderir; sunucu yalnız bunları çözülmüş stack ile karşılaştırır.

- **Build tarafı.** `argus-build commits --release <r>` ve `withArgus` (yükleme yapan build'de varsayılan açık,
  `uploadCommits: false` ile kapanır): release'in build edildiği commit ve bir önceki build'den bu yana commit'ler —
  sha, parent'lar, yazar **görünen adı** (`identity`: `none | name | name+email`, varsayılan `name`; e-posta varsayılan
  olarak gitmez), zaman, konu satırı (gövde varsayılan kapalı), değişen dosya yolları, değişiklik türü (yeniden adlandırmada
  eski yol) ve **değişen satır aralıkları**. Dosya içeriği ve diff gövdesi hiç gitmez; protokolde bunun alanı yoktur.
  Ayrıca o commit'teki `CODEOWNERS` kuralları. Yalnız Node + yereldeki `git` (argüman dizisiyle, kabuk yok). Sınırlar:
  200 commit, commit başına 300 dosya, dosya başına 100 hunk, 4 MiB; kesilen her şey işaretlenir. Sığ (shallow) klonda
  hata vermez, aralığı "eksik" diye bildirir. Merge commit'leri, yeniden adlandırma, monorepo alt dizini (`--path-prefix`).
- **Sunucu.** `POST/GET /v1/releases/{release}/commits` (upload anahtarı), tekrar gönderim güvenli, bir release = bir
  commit (farklı commit `409`), doğrulanmış ve boyut sınırlı; dört tablo FORCE RLS altında (migration `0012`); saklama
  release özetleriyle aynı (90 gün).
- **Sıralama.** Hata hangi release'te çıktı: ADR 0007 kararı (`regressed` → `introduced` → `escalated`); karar yoksa
  ilk görüldüğü release ve cevap bunun **zayıf dayanak** olduğunu söyler. Taban: aynı ortam + platformda ondan önceki,
  commit verisi olan en yakın release; sırada böyle bir release yoksa (ilk kurulum, ya da hiç olay göndermemiş temiz bir
  önceki release) build'in kendi bildirdiği önceki build commit'i (`previous_build`) ve cevap bunu söyler. Aradaki commit'ler güç etiketiyle sıralanır: `line_overlap` (değişen satırlar
  frame'in satırını içeriyor) > `function_overlap` (20 satır yakınlık; fonksiyon sınırı bilinmediği açıkça yazılır) >
  `file_overlap` > `in_range_only` (şüpheli değil, "aralıkta, kesişim yok" diye listelenir). En üst frame en ağır basar.
  Her şüpheli kanıtıyla gelir (hangi frame, hangi hunk, ne tür kesişim); olasılık gibi görünen sayı yoktur. Bir commit'in
  satır aralığı, sonraki commit'lerin diff'leri üzerinden (merge ve yeniden adlandırma dahil) hatalı build'in satır
  numaralarına taşınarak karşılaştırılır.
- **Sahiplik.** Hatalı build'in `CODEOWNERS` kurallarından en üst frame dosyalarının sahipleri (son eşleşen kural;
  dizgiler olduğu gibi, kimse çözümlenmez) ve bilinen aralıkta dosyayı / satırı son değiştiren commit (blame değildir).
- **Boş ya da zayıf cevap nedenini söyler:** release için commit verisi yok; aralık eksik (sığ klon, ilk build, arada
  verisi olmayan release); frame'ler çözülmemiş (source map yok → eşleştirilecek dosya/satır yok); karar yok; iki release
  aynı commit'ten; geri alma (rollback); ya da tam aralıkta "hiçbir kod değişikliği hata yoluyla kesişmiyor" (yapılandırma,
  veri, bağımlılık olabilir).
- **Yüzeyler.** `GET …/issues/{issue}/suspect-commits`, `GET …/releases/{release}/commits`, inceleme paketinde özet,
  devir belgesinde `code.suspect_commits` + `code.owners` (şema ekleyici biçimde büyüdü, `schema_version` 1 kaldı), MCP
  `get_suspect_commits`, triage ajanının araç setinde aynı araç ve `commit:<sha>` referansı.
- **F3 ile bağ.** Bildirilen düzeltme denemesinin commit'i sonraki bir release'in commit aralığında görülürse deneme
  `observed` diye işaretlenir; düzeltme doğrulaması `fix_release_basis: observed | reported` der. Gözlem denemenin
  durumunu değiştirmez, issue'yu kendiliğinden çözmez.

**Sınırlar (bilerek açık bırakılanlar)**
- Kesişim nedensellik değildir: en üstteki şüpheli "ilk bakılacak yer"dir. Commit'i olmayan nedenler (yapılandırma, veri,
  altyapı, build sırasında çözülen bağımlılık) ve aralıktan eski commit'ler görülmez.
- Fonksiyon sınırı bilinmez; `function_overlap` yalnız 20 satır yakınlıktır.
- Satır karşılaştırması yalnız hedef release'in (ya da aynı commit'ten build edilmiş bir release'in) örnek olayıyla yapılır;
  saklanan örnek başka release'tense kesişim dosya düzeyinde kalır.
- Yalnız build'in gönderdiği kadar: bu özellikten önceki release'ler için geri doldurma yok, sunucu depodan çekmez.
  `withArgus` release adı (`ARGUS_RELEASE`) ve git checkout ister; `.git` olmayan Docker build'i bir şey göndermez ve bunu söyler.
  Native build'ler (EAS / Gradle / Xcode) için kanca yok: CI adımı olarak `argus-build commits`.
- Bir gerçek koşu yapıldı (`docs/STATUS.md`, "F2 gerçek koşusu": `examples/next-trpc`, iki gerçek `next build`, geçici git
  deposu). Gerçek dünyada denenmeyenler: gerçek CI checkout'u, uzun ömürlü dallı büyük monorepo, octopus merge, git < 2.30, Windows yolları, GitLab
  `CODEOWNERS` bölümleri (atlanır ve sayılır), yük. En üst şüphelinin gerçekten neden olma sıklığı ölçülmedi.
- Yazar adı katkıda bulunanların kişisel verisidir; varsayılan `name`. Commit konu satırları ve yollar da hassas olabilir.
- Panel ekranı yok (D bölümü).

## Tamamlanan: F8 — iz bütünlüğü ve kapsama puanı, F9 — yeniden üretme tarifi

Kurallar, tavan tablosu, gizlilik seçimleri, doğrulanan ve doğrulanmayanlar: `docs/adr/0014-coverage-and-reproduction.md`.
Sözleşme: `docs/protocol/repro-v1.md` + `repro-v1.schema.json`. Kanıt: `crates/e2e/tests/coverage.rs` (5 test) ve
`crates/e2e/tests/repro.rs` (4 test; gerçek ingest, gerçek source map, worker, Postgres/RLS), `crates/server/src/coverage/`
ve `crates/server/src/repro/` birim testleri (boyut başına + puanlama kuralları; adım damıtma + gizlilik).

- **Kapsama modeli (F8).** `GET …/issues/{issue}/coverage`, `GET …/events/{event_id}/coverage`,
  `GET …/sessions/{session_id}/coverage`, MCP `get_coverage`. Sekiz bağımsız boyut, her birinde durum
  (`complete | partial | missing | unknown | not_applicable`), kanıt ve "sonuçlar için ne anlama gelir" cümlesi:
  `symbolication` (çalışma zamanı başına), `backend_linkage` (nedensellik grafiği motorunun kendi kenar ve boşlukları —
  ikinci bir hesap yok), `telemetry_loss` (SDK'nın nedene göre bildirdiği düşmeler, pencere içindeki sunucu kota /
  örnekleme düşmeleri, oturumun örneklenip örneklenmediği), `delivery` (geç teslim, sonraki çalıştırmanın getirdiği çökme
  raporu, belirsiz çökme bağlamı, kırpılan saat), `timeline_window` (saklama süresi, sınır, halka tampon), `identity`
  (anonim / kimlikli, silinen özneler; kimlik hiç yazılmaz), `build_identity` (release, artifact seti, commit verisi),
  `instrumentation` (çalışma zamanının göremediğini söylediği şeyler).
- **"İletilmedi" ile "karşılığı yok" ayrı boşluklardır.** Kimlikleri gönderilmiş ama backend'de karşılığı olmayan
  başarısız istek `failed_request_without_backend_handling`; kimlikleri hiç gönderilmemiş (`trace_propagated: false`,
  ADR 0011 ek 1) başarısız istek `failed_request_not_propagated`. İkisi de `medium` tavanı koyar (ikisinde de hatanın
  arkasında ne olduğu bilinmiyor), çözümleri farklıdır. Tarif, SDK'nın hataya damgaladığı isteği (`linked_by: error_span`)
  "hatanın geldiği istek" olarak öne alır.
- **Puan bir tablo araması ve bir minimumdur.** Her boşluğun bir kodu ve sabit bir tavanı var (`data.rules`); puan
  (`high | medium | low`) bildirilen boşlukların en düşük tavanıdır. `score.lowered_by` puanı düşürenleri en kısıtlayandan
  başlayarak, `score.notes` düşürmeyenleri listeler. `low` yalnız hatanın koddaki yeri bilinmiyorsa (olay yok, çözülmüş
  in-app frame yok); `medium` olanın bir kısmının gözlenmediği biliniyorsa; gerisi nottur. Ağırlık, ortalama, ayar yok.
- **Tek uygulama, her yüzey.** İnceleme paketinde `coverage.model` (+ uyarılar), devir belgesinde `coverage.completeness`;
  devir belgesinin `strength` düzeyi artık aynı işlevden **türetilir** (ayrı karar yok). `get_event` ve oturum zaman
  çizgisi eski anahtarlarını korur, satırın kendi karar verebildiği boyutları ve tam cevabın yolunu ekler. Triage ajanı
  modeli paketten görür (`PROMPT_VERSION` 4); çıktı doğrulaması, destekleyen referansı `missing` bir boyuta dayanan
  `high` güveni `medium`'a indirir (`frame:` / `source:` → symbolication, `edge:` / `trace:` → backend_linkage,
  `session:` → timeline_window, `commit:` / `artifact_set:` → build_identity).
- **Tarif (F9).** `GET …/issues/{issue}/repro[?session=&format=json|markdown]`, `GET …/sessions/{session_id}/repro`, MCP
  `get_repro_recipe`, `argus repro <issue>`. Sürümlü belge (`argus.repro` v1): ortam (platform, işletim sistemi / cihaz
  sınıfı, release, kesin build; flag, yerel ayar, saat dilimi, tarayıcı için "yakalanmadı" yuvaları), önkoşullar
  (giriş yapılmış / anonim — kim olduğu asla; giriş rotası, önceki gezinme), navigasyon / yaşam döngüsü / domain / ağ
  olaylarından damıtılmış **sıralı adımlar** (her adımda kaynak olay referansı; art arda tekrarlar ve yoklamalar
  birleştirilir; bir istek yalnız nedensellik grafiği iki tarafta da hatasız tamamlandığını gösterdiğinde ve hata ile
  hiçbir kimlik paylaşmadığında "kanıtlanabilir ilgisiz" diye atılır, aksi halde tutulur ve etiketlenir), gözlenen
  hata, türetilebiliyorsa beklenen davranış, soyut veri gereksinimleri, birden çok hatalı oturum varsa ortak / tesadüfi
  adımlar, "bilinmeyenler" listesi, güven düzeyi ve gerekçeleri, web için Playwright tarzı TODO'lu sözde kod, mobil
  için elle denetim listesi. Zaman çizgisi çok inceyse cevap gerekçesiyle `no_usable_recipe`.
- **Gizlilik.** Tarife hiçbir attribute **değeri** girmez: yalnız rota biçimleri (yeniden normalleştirilir), olay
  adları, yöntem, host, durum kodu ve hassas olmayan attribute anahtar adları. Kopyalanan her metin ingest kurallarıyla
  yeniden temizlenir, tek satıra indirilir, işaretleme karakterlerinden arındırılır; istisna mesajında rakam içeren her
  sözcük `‹value›` olur. Yakalanan metinden üretilen alanlar `untrusted.fields` içinde listelenir.
- **Devir belgesi.** `test_expectations.reproduction` tarifi kopyalamaz; durumunu, güvenini, adım sayısını ve yolunu verir.

**Sınırlar (bilerek açık bırakılanlar)**
- **Tarif gerçek bir kişi ya da ajan tarafından izlenmedi; iskelet hiç çalıştırılmadı.** Bütün oturumlar testte elle
  kurulmuş JSON; tarifin hatayı gerçekten üretip üretmediği ölçülmedi. Deterministik replay değildir ve öyle demez.
- **Yük ölçümü yok.** Paket artık ikinci bir nedensellik komşuluğu yüklüyor, devir belgesi iki kez değerlendiriyor;
  süreler ölçülmedi. Migration `0015`'in (health raporları için kısmi indeks) ingest'e etkisi ölçülmedi.
- **Puan kuralları bir yargıdır**, yalnız iç tutarlılığı testli. Gerçek projelerde `medium`'un ne sıklıkta çıkacağı
  bilinmiyor. `high` "bilinen boşluk yok" demektir, "eksiksiz" değil: kimsenin bildirmediği kayıp görülemez.
- **SDK health raporu yoksa `telemetry_loss` ve `instrumentation` `unknown` kalır** (not; puanı düşürmez). SDK yalnız
  sayaç değişince ve en çok beş dakikada bir rapor gönderdiği için kısa oturumlar sessizdir. Gerçek SDK raporlarıyla
  denenmedi.
- Sunucu örneklemesi projenin **şimdiki** ayarlarıyla değerlendirilir; kota düşmeleri oturuma atfedilemez.
- Flag, yerel ayar, saat dilimi, tarayıcı adı/sürümü, ağ durumu değişiklikleri ve halka boyutu SDK tarafından
  gönderilmiyor: tarifte "yakalanmadı" yuvaları, kapsamada varsayılan halka boyutu (100) var. SDK değişiklikleri ayrı iş.
- Beklenen davranış önce aynı oturumdaki önceki tamamlanmadan, yoksa akış istatistiklerinden (F4: aynı ortam + platform,
  7 tam gün, en az 20 tamamlanan koşu ve yerleşenlerin en az yarısı) türetilir; ikisi de yoksa "türetilemez" der.
- Sunucu tarafı hatalar için (oturum yok) tarif üretilmez; nedensellik grafiğine yönlendirilir.
- Rakam içermeyen serbest metin (istisna mesajındaki bir ad, kullanıcı verisi gömülmüş bir olay adı) tanınamaz ve
  tarifte kalabilir; alan "güvenilmez" diye işaretlidir.
- Panel ekranı yok (D bölümü). Kapsama için CLI komutu yok (API / MCP).
## Tamamlanan: F11 — sorgu ve bağımlılık hata bağlamı

Tasarım, normalleştiricinin garantileri ve bilinen boşlukları, örnekleme ve hacim kuralları, ölçüm, doğrulanan ve
doğrulanmayanlar: `docs/adr/0016-dependency-context.md`. Sözleşme: `docs/protocol/wire-v1.md` §3 "Dependency calls".
Kanıt: `packages/sdk-node/test/{sql-normalize,dependencies,dependencies.real}.test.ts` (71 test; gerçek PostgreSQL,
gerçek `redis-server`, yerel HTTP sunucusu), `crates/e2e/tests/dependencies.rs` (5 test), `crates/server/src/dependencies/`
birim testleri (12), gerçek koşu (`scripts/p1-real-e2e.sh`).

- **SDK (Node), bağımlılık başına açılır, kütüphaneye bağımlılık yok.** `@getargus/node/pg` (`pg` sürücüsü: Pool ve
  Client; Drizzle/Knex/TypeORM bunun üstünde çalışır), `/redis` (`ioredis`; BullMQ'nun bağlantıları dahil), `/http`
  (global `fetch` + `http(s).request`). Her çağrı, içinde çalıştığı istek/iş span'inin çocuğu olan bir span'dir.
- **Gönderilen:** sorgunun literalsiz **şekli** (`SELECT … FROM offers WHERE id = ? AND status = ?`) ve parmak izi
  (`dp1` + 32 harf), fiil, tablolar, satır sayısı, transaction içinde mi, havuz bekleme süresi, SQLSTATE
  (`23505`, `57014`, `40001`, `55P03`), ihlal edilen kısıtın adı; Redis komut adı + anahtar **kalıbı**
  (`cart:8812:items` → `cart:*`); HTTP metot, host, normalleştirilmiş rota, durum, hata sınıfı (zaman aşımı / bağlantı /
  5xx). **Asla gönderilmeyen:** bind parametreleri, sonuç satırları, Redis değerleri ve diğer argümanlar, anahtarın
  kendisi, HTTP sorgu dizgisi / başlıklar / gövdeler, hata **mesajı** (yalnız kod ve sınıf).
- **Şekil süzülmez, kurulur.** Çıktı yalnız değer taşıyamayan token sınıflarından (anahtar sözcük, tanımlayıcı,
  operatör, noktalama) ve literal/yer tutucu yerine `?`'den oluşur. Literalin nerede bittiğinden emin olunamayan her
  yerde durulur (kapanmamış dizge, düz dizgede ters bölü — `standard_conforming_strings` bilinemez). DML olmayan
  ifadeler yalnız ilk sözcükleriyle gönderilir (`SET …`). Sunucu şekli göstermeden önce **yeniden** denetler; ham SQL
  gönderen bir istemcinin şekli gösterilmez ve kataloğa yazılmaz.
- **Örnekleme.** Başarısız veya yavaş çağrı (pg 500 ms, Redis 100 ms, HTTP 1 sn) her zaman gönderilir — parmak izi ve
  süreç başına dakikada en çok 30. Başarılı çağrı halkada bekler, yalnız aynı trace'in hatasıyla birlikte gider
  (ya da `sampleRate`); istek dışında olay üretmez. Saklanan span'ler bu yüzden yanlı bir örnektir: **temel çizgi
  span'lerden değil, SDK'nın her çağrıyı saydığı dakikalık histogramdan** (`argus.dependency.stats`) gelir.
- **Yeni nedensellik kuralı yok.** Başarısız sorgu span'i, hatanın ortaya çıktığı span'in doğrudan çocuğudur: mevcut
  `span_parentage` kuralı `caused_failure` kenarını `proven` çizer. Tek ekleme: `db.system` taşıyan başarısız bir çağrı
  için "arkada işleme yok" boşluğu bildirilmez.
- **Sunucu.** Worker, `link_causal` işinin kurduğu grafın üstünde her oluşum için nedensel yoldaki çağrıları ve yalnız
  aynı trace'te olanları saklar (migration 0017: `dependency_occurrences`, `dependency_examinations`,
  `dependency_calls`, `dependency_rollups`). Okuma: "10 incelenen oluşumun 9'u `SELECT … FROM offers …` üzerindeki
  `57014 query_canceled` çağrısını izliyor", süre ve o parmak izinin 14 günlük p50/p95'i (release'e göre ayrık), kuyruk
  denemeleri (yeniden deneme mi, son deneme mi; `retries_exhausted` olayı varsa kanıtlı, yoksa sayaç tahmini).
- **Yüzeyler.** `GET …/issues/{issue}/dependencies`, olay detayında `data.dependencies`, paket `data.dependencies`,
  devir belgesi `evidence.dependencies`, MCP `get_dependency_context`, triage aracı (dokuzuncu araç, istem sürümü 5,
  `dep:<parmak izi>` referansı — kapsama modelinde `backend_linkage` boyutuna dayanır), yeniden üretme tarifinde
  `failure.dependency_calls[]` (nedensel yoldaki başarısız çağrılar, şekliyle).
- **Temizleyici değişmedi.** Parmak izi yalnız harf, şekilde tırnak ve tanımlayıcı dışı rakam yok: hiçbir kural
  eşleşmez. `crates/mobile-core` ve `fixtures/conformance` dokunulmadı.
- **Ölçüm** (geliştirme makinesi, yerel Postgres, `scripts/bench-dependency-overhead.mjs`): istek içindeki başarılı
  sorgu başına yaklaşık 14–24 µs CPU (makine yüküne göre; halka için bir olayın kurulup temizlenmesi), istek dışında
  1–3 µs.

Sınırlar (ayrıntı ADR 0016):

- Tanımlayıcılar yazıldığı gibi kalır: uygulamanın değerden ürettiği bir tanımlayıcı (kiracı başına tablo adı) şeklin
  parçasıdır. Redis anahtarının **ortasındaki** bir ad varsayılan kalıpta kalır (`user:alice:profile` → `user:alice:*`;
  `keyPattern: 'hash'`).
- Yalnız Node; yalnız PostgreSQL sözdizimi. `postgres` (porsager), `pg-cursor`, `pg-query-stream`, `pg-native` yamalanmaz
  (`traceQuery` ile elle). Drizzle/Prisma'nın kendisi denenmedi (altındaki sürücü denendi). Redis Cluster yönlendirmesi
  gerçek kümede denenmedi.
- Halka küçük (100) ve süreçte ortak: yoğun sunucuda bir isteğin başarılı çağrıları hatasından önce düşebilir
  (başarısız çağrı etkilenmez).
- Temel çizgi istatistiğe bağlı: ilk dakikasından önce çıkan süreç `flushDependencyStats()` çağırmazsa katkı vermez;
  yüzdelikler histogram kovasında ara değerdir. Sayılar inceleme anındaki veriden: alt sınır.
- `57014` her iptaldir; `timeout` etiketi sunucunun İngilizce mesajına bakar. "Yavaş" sabit eşiktir, temel çizgiye göre değil.
- Panel ekranı, CLI komutu ve bağımlılık hata oranına alarm kuralı yok.

## Tamamlanan: F4 — iş akışı etki analizi ve F5 — hata sayısının ötesinde regresyon

Model, terk kuralı, testler, eşikler ve simülasyonla ölçülen yanlış pozitif oranları, kilit sırası, bilinen sınırlar:
`docs/adr/0013-business-flows-and-performance-regressions.md`. Kanıt: `crates/e2e/tests/flows.rs` (12 test + 1 ölçüm; gerçek ingest,
worker, Postgres/RLS), `crates/domain/src/{flow,signal}.rs` ve `crates/storage-postgres/src/flows/evaluate.rs` birim
testleri (her karar kuralı + sabit tohumlu simülasyon). Ölçüm: `docs/STATUS.md`, "Worker: akış ve performans rollup maliyeti".

- **Akış = operation adı.** `startOperation(name)` ile gelen her operation bir akışın bir koşusudur (bir `operation_id`,
  bir platform). Worker her olayı işlerken saatlik rollup'lara yazar: başlayan, tamamlanan, başarısız (hata koduna göre),
  iptal, **terk** (akışın zaman aşımı içinde sonuç gelmedi), sonuç başına ayrık oturum ve kullanıcı, tamamlananların süre
  histogramı. Olay başına sabit sayıda ifade (koşu olayı 3, adım 1, span 1; ek okuma yok); `events` taranmaz. Olaylar hangi sırayla ve
  kaç kez gelirse gelsin koşu bir kez sayılır (durum makinesi `argus_domain::flow::transition`).
- **Terk kuralı.** Zaman aşımı: akış için proje ayarı (`PUT …/flows/{name}/settings`) → yoksa akışın kendi p99'unun 3 katı
  (60 sn … 60 dk, 30 tamamlanmış koşudan sonra) → yoksa 30 dk. Yalnız zaman aşımı terk ettirir; oturumun bitmesi ya da
  uygulamanın arka plana geçmesi ettirmez. Sonuç geç gelirse terk geri alınır (`late_results`).
- **Takılan kullanıcılar.** `GET …/flows/{name}`: tamamlanmayan oturum / kullanıcı sayısı, en yeni başarısız / terk edilmiş
  koşular, her birinin durduğu son adım (`op.track`), koşunun içinde yakalanan hatalar (`operation_id` ile) ve o hataların
  **kanıtlı** nedenleri (ADR 0011, `proven`). Aynı oturumdaki diğer hatalar yalnız sayılır, koşuya atfedilmez.
- **Öncesi / sonrası.** `GET …/issues/{issue}/flow-impact` (hatanın yakalandığı akışlar ve her birinin issue ilk
  görülmeden önceki / sonraki tamamlama, başarısızlık, terk oranı ve p50 / p95 süresi; release karışımı; issue'nun ilk
  release'i aynı saatlerde diğerlerine karşı) ve `GET …/releases/{release}/flow-impact` (release'in her akışı tabanına
  karşı). Her karşılaştırma ADR 0007 disipliniyle: en az hacim, fark için test, "yetersiz veri" birinci sınıf cevap.
- **Akış düzeyinde issue.** Başarısızlık ya da terk oranı tabanının anlamlı biçimde üstüne çıkan akış, akış + neden sınıfı
  başına TEK issue açar (izleyicilerdeki gibi mevcut issue düzeneğiyle: issue listesi, alarm, MCP). İstisna atılmasa da
  ("ödeme adımı herkese reddedildi döndü") görünür. Oran düzelince veri issue'yu kendisi çözer; yeniden bozulursa aynı
  issue `regressed` olur. Release'ten bağımsız bozulma da yakalanır (taban: aynı release'in önceki günleri).
- **F5 — aynı motor, yeni sinyaller.** `evaluate_release` işi artık release başına şunları da değerlendirir: akış başarısızlık
  ve terk oranı (Fisher kesin testi, p < 0,001; en az 30 yerleşmiş oturum, en az 1 puan artış ve 2 kat ya da 10 puan),
  süreler — akış, backend route'u (`server` / `consumer` span), Web Vitals (LCP, INP, CLS), mobil (soğuk açılış, ekran
  geçişi) — histogramlar üzerinde Mann–Whitney + tabanın p95'ini aşan pay (her biri p < 0,0005; en az 200 örnek, yüzdelik
  %25 ve mutlak taban kadar artmış olmalı). Simülasyon: değişmeyen 80.000 oran çiftinde 55, 10.000 süre çiftinde 3 yanlış karar.
- **Benimsenme.** Release'in kapsamdaki payı (son 24 saatin yeni oturumları; oturum yoksa olaylar) her kararın kanıtında.
  Hacim yetmiyorsa karar yok ve nedeni söylenir (`awaiting_adoption`). Kademeli yayında yeni release, önceki release'in
  **aynı saatlerdeki** trafiğiyle karşılaştırılır (`concurrent`); yoksa önceki release'in 14 günü, o da yoksa release'in
  kendi önceki günleri. Kendisi bozuk bir release sağlık ölçütü sayılmaz.
- **Alarm.** `regression` kuralları, (sinyal, anahtar, release) ve olay başına bir kez (`release_signals.alerted_at`).
  Sonraki bir release tabana dönünce önceki release'in kaydı `superseded` olur, issue çözülür.
- **Dürüst sayılar.** Sunucu örneklemesinde oranlar `estimate`, sayılar `lower_bound`; kota olay düşürdüyse tamamlama
  `lower_bound`, terk `upper_bound` ve terk için karar verilmez (`unreliable_coverage`).
- **Yüzeyler.** `GET …/flows`, `GET …/flows/{name}`, iki `flow-impact` ucu, `…/releases/{release}/regressions` içinde kapsam
  başına `adoption` + `signals`, `GET …/releases` içinde rozet verisi, inceleme paketinde ve devir belgesinde `flow_impact`
  özeti, MCP `list_flows` / `get_flow_impact` (21 araç), triage ajanında on birinci araç ve `telemetry_loss` boyutuna dayanan `flow:<ad>` referansı (prompt sürümü 7).

**Sınırlar (bilerek açık bırakılanlar)**
- İstatistik, nedensellik değil. Eşzamanlı taban günün saatini ve ortak arızayı eler; farklı kullanıcı kitlesine yapılan
  kademeli yayını elemez.
- Akış başına tek "başarısızlık" sınıfı: hata kodları kanıttır (baskın kod başlıkta), kod başına ayrı karar yok. Toplam oran
  eşiğin altında kalırken ortaya çıkan yeni bir kod karar üretmez.
- `release` taşımayan olaylar sayılır ve okunur ama değerlendirilmez. Saatlik kova: "eşzamanlı" ve "release'ten önce" tam saattir.
- Aynı anahtar her değerlendirmede yeniden sınanır (tekrarlı bakış düzeltmesi yok); histerezis ve etki tabanı tek korumadır.
  Süre örnekleri oturum içinde bağımsız değildir.
- Kota düşüşleri proje düzeyinde sayılır (hangi akışın olayı düştüğü bilinmez; en kötüsü varsayılır). SDK'nın bildirdiği
  düşüşler yalnız okuma cevaplarını etiketler.
- Route başına tek dağılım (durum kodu / metot ayrımı yok); kapsam ve saat başına 100 anahtar, fazlası `(other)`.
- **Maliyet — çözüldü, ölçüldü.** Saat kovası değişiklikleri worker süreci başına bellekte katlanıp kova başına en çok saniyede
  bir yazılır; her olayda kilitlenen `releases` satırı yalnız değişince kilitlenir; operation olayının satırları işlemin sonunda
  alınır. Operation olayı 0,40 → 0,46 ms (+%16; ilk sürümde 0,92 ms), span ve Web Vitals öncekinden ucuz; adımlı karışım +%32
  (en kötü durum: bir koşunun bütün olayları aynı anda). Sert kapanış bir saniyelik kova değişikliğini kaybeder; koşu sayaçları
  bakımda koşulardan onarılır, o aralığın ayrık oturum / kullanıcı sayıları onarılamaz. Üç günden eski günler güne sıkıştırılır
  (kararlar aynı): değerlendirme 414 → 113 ms, aralık 5 dakikadan 1 dakikaya indi, tespit gecikmesi ≤ ≈ 1,5 dk.
- Geriye dönük doldurma yok: akışlar migration'dan itibaren sayılır. Yük testi yok; maliyet tek geliştirme makinesinde ölçüldü.
- Triage aracı ve yeni prompt gerçek modele karşı çalıştırılmadı (anahtar yok; ADR 0008 sınırı). Panel ekranı yok (D bölümü).
- **SDK işareti:** `@getargus/core` operation'ın başlangıç ve sonuç olayına `attributes.operation_event` koyar, adımlara koymaz;
  işaretli koşuda `x.completed` adlı adım asla sonuç sayılmaz. Eski SDK'lar için adlandırma kuralı kalır. Hâlâ yararlı olacaklar
  ADR 0013'ün sonunda: sonuç olayında başlangıç zamanı, her backend entegrasyonunda `server` span'inde `route`.

## P4'ten öne alınanlar

| # | İş | Not |
|---|---|---|
| E1 | Mobil için Rust çekirdek | Kuyruk, temizleme ve teslimat mantığının tek uygulaması; iOS ve Android'e bağlanır. **Yapıldı, varsayılan kapalı** (`rustCore: true` ile açılır): `crates/mobile-core`, ADR 0009, TypeScript ile eşitliği 2283 örnekle kanıtlı, simülatör ve emülatörde doğrulandı. Sınırlar: teslimatı hâlâ JS başlatır, fiziksel cihazda denenmedi (`backlog.md` B2) |
| E2 ✅ | Otomatik düzeltme çalıştırıcısı | Ajanın önerdiği yamayı yalıtılmış ortamda uygular, testleri koşturur, PR açar; kendi başına merge etmez. **Yapıldı** (kullanıcının çalıştırdığı ayrı program; sınırlar yukarıda, ADR 0010) |

Kapsam dışı (bugün değil): ClickHouse, hosted çok kiracılı sürüm, mobil mağaza yayını.

## Özellik listesi (ana plan bittikten sonra)

Karar 2026-11-13: ana plandaki fazlar (ClickHouse ve hosted sürüm hariç) bitmeden başlanmaz. Panel görünümleri en sona kalır.
Çoğu sıfırdan değildir; "Mevcut" sütunu üzerine kurulacağı altyapıdır.

| # | Öncelik | Özellik | Mevcut | Kabul |
|---|---|---|---|---|
| F1 ✅ | P0 | Nedensellik grafiği | Oturum, trace, backend korelasyonu | Hangi istek hangi backend işlemini tetikledi, hangi hata diğerinin sonucu: kanıtlı kenarlar. Zaman sırası tek başına "neden" sayılmaz; kanıtsız ilişki "korelasyon" diye etiketlenir. **Yapıldı** (API + MCP + paket + devir belgesi + triage aracı; sınırlar yukarıda, ADR 0011) |
| F2 ✅ | P0 | Şüpheli commit ve kod sahipliği | Kesin build artifact + kaynak satırı | Hatanın çıktığı release ile öncesi arasında ilgili fonksiyonu değiştiren commit'ler, blame ve release diff kanıtıyla sıralı. **Yapıldı** (build commit verisini yükler, sunucu depoyu görmez; fonksiyon yerine satır + 20 satır yakınlık, tam blame yerine "bilinen aralıkta son değiştiren"; sınırlar yukarıda, ADR 0012) |
| F3 | P0 | Düzeltme doğrulama motoru | D5 (yapıldı), düzeltme denemeleri (yapıldı: PR/commit → release → doğrulama bağlantısı, ADR 0010) | PR merge + yeni release sonrası ölçüm; yeterli trafik yoksa "fixed" değil "insufficient evidence". Kalan: merge ve release'in depodan/CI'dan otomatik bildirimi (bugün elle ya da CI adımıyla `argus fix-attempt update`). F2 ile: bildirilen commit bir release'in commit aralığında görülürse `observed` diye işaretlenir |
| F4 ✅ | P0 | İş akışı etki analizi | Domain zaman çizgisi, D2 | Çökme olmayan ama akışı bozan hatalar: ödeme / teklif akışında takılan kullanıcılar, öncesi-sonrası tamamlama oranı. **Yapıldı** (API + MCP + paket + devir belgesi + triage aracı; akış başına tek başarısızlık sınıfı, saatlik kova, geriye dönük doldurma yok; sınırlar yukarıda, ADR 0013) |
| F5 ✅ | P1 | Otomatik regresyon tespiti | D1 (yapıldı) | Hata oranına ek olarak gecikme ve iş akışı başarısızlık oranı; sürüm benimsenme oranı hesaba katılır; anlamlı artışta otomatik issue. **Yapıldı** (aynı `evaluate_release` motoru; akış oranları, akış / route süreleri, web ve mobil vitaller; kademeli yayında eşzamanlı karşılaştırma; tekrarlı bakış düzeltmesi yok; sınırlar yukarıda, ADR 0013) |
| F6 | P1 | Kanıta dayalı kök neden sıralaması | Kaynak gösteren inceleme paketi | Tek ve kesin görünen neden yerine: adaylar, destekleyen kanıt, çelişkiler, eksik veri |
| F7 ✅ | P1 | SDK uçuş kaydedici | Halka tampon (breadcrumb), spool | Cihazda son kritik olaylar sınırlı halkada; hata anında öncesi bağlam. Normalde düşük maliyet. **Yapıldı** (sınıf başına sayı + bayt bütçesi, temizleme bellekten çıkarken; hata olayında `recorder` dökümü; mobilde native çökmeden sonra geri okunur, tarayıcıda sayfa yenilemesini aşar; sınırlar ADR 0015) |
| F8 ✅ | P1 | İz bütünlüğü ve kapsama puanı | coverage / warnings / truncated | Paketin ne kadarının gerçekten gözlendiği: eksik backend span, çevrimdışı olay, düşen telemetri, eşleşmeyen artifact ayrı ayrı. **Yapıldı** (sekiz boyut + tablodan türetilen `high / medium / low` puanı; API + MCP + paket + devir belgesi + triage doğrulaması; sınırlar yukarıda, ADR 0014) |
| F9 ✅ | P1 | Yeniden üretme tarifi | Oturum zaman çizgisi + domain olayları | Cihaz, release, flag, durum ve eylem sırasından test tarifi. Deterministik replay garantisi verilmez. **Yapıldı** (`argus.repro` v1: sıralı adımlar + kanıt, soyut veri gereksinimleri, güven düzeyi, test iskeleti; flag SDK'da yakalanmadığı için "yakalanmadı" yuvası; sınırlar yukarıda, ADR 0014) |
| F10 ✅ | P2 | Feature flag / deney korelasyonu | Domain bağlamı (flag yakalama yok) | Kullanıcının flag ve varyantı yakalanır; yalnız belirli varyantta çıkan hatalar ayrılır. **Yapıldı** (`setFlags` / `watchFlags` / OpenFeature kancası; hata + oturum başına beyan; "yalnız / çoğunlukla şu varyantta" cümlesi sayılarıyla, neden değil; payda bilinmiyorsa `exposure_unknown`; API + MCP + paket + devir belgesi + triage aracı; sınırlar ADR 0015) |
| F11 ✅ | P2 | Sorgu ve bağımlılık hata bağlamı | Backend işlemleri / span'ler | Postgres sorgu parmak izi, Redis zaman aşımı, kuyruk tekrar denemesi, dış servis hatası aynı incelemede; ham SQL parametresi ve hassas veri toplanmaz |
| F12 ✅ | P2 | Ajan devir ve doğrulama sözleşmesi | Salt-okunur MCP | Issue, kanıt, ilgili kod, etki alanı ve test beklentisi tek tip sözleşmeyle. Kod değiştirme yetkisi Argus'ta değil, kodlama ajanında |
