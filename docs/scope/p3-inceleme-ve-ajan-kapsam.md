# P3 — İnceleme, etki ve ajan (kapsam)

Durum: **sürüyor** — D1, D2, D5 tamam (API + MCP; panel ekranı D4'te). Karar tarihi 2026-11-13. P2.5 ve P2'nin kalanı ile birlikte yürür.

Hedef: Argus hatayı göstermekle kalmaz; neyin bozduğunu, kimi etkilediğini ve düzelip düzelmediğini söyler.

## Dış değerlendirmenin "belirsiz / kısmi" bulduğu noktalar

Her biri için önce mevcut durum denetlenir (kod + test), README'de kanıtıyla yazılır, eksik kapatılır.

| Konu | Değerlendirme | Yapılacak |
|---|---|---|
| Etkilenen kullanıcıları bulma | Kısmi kanıt | ✅ D2. Önceden yalnız issue başına iki ayrık sayı vardı (`sessions_affected`, `subjects_affected`; pencere yok, eksik veri beyanı yok). Şimdi kullanıcı / oturum / kritik akış etkisi, issue ve release düzeyinde, alt sınır etiketiyle |
| Regresyon tespiti | Belirsiz | ✅ D1. Önceden: issue bazında `resolved → regressed` + elle çağrılan `releases/compare`. Şimdi worker her release için kararı kendisi üretip saklıyor |
| Düzeltme doğrulaması | (README'de yoktu) | ✅ D5. Önceden yalnız "tekrar görülürse `regressed`" vardı; "yeterli trafik geldi, görülmedi" durumu yoktu |
| Ajana kod değişikliği önerme | Kısmi | Kaynak referanslı inceleme paketinden yama önerisi (öneri; uygulama P4 çalıştırıcısında) |
| İnceleme merkezli panel | Belirsiz | Issue listesi yerine bağlantılı zaman çizgisi, release ve kod kanıtı öne çıkar |

## İşler

| # | Öncelik | İş | Kabul |
|---|---|---|---|
| D1 ✅ | P1 | Otomatik regresyon tespiti | Yeni release'in başlattığı ve geri getirdiği hatalar, o release görüldükten sonra elle sorgu olmadan listelenir; yanlış pozitifi sınırlayan eşik ve gözlem penceresi belgelidir |
| D2 ✅ | P1 | Etki analizi | Bir hata için: etkilenen kullanıcı, oturum, ve işaretlenmiş kritik akış (operation) sayıları; örneklemeli veride sayının güven aralığı ya da "alt sınır" olduğu açıkça belirtilir |
| D3 | P1 | Ajan kök neden hipotezleri | Ajan olası nedenleri kanıt referanslarıyla (olay, frame, commit, release) sıralar; kanıtsız iddia çıktıya giremez; bütçe tavanı zorunlu |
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

## P4'ten öne alınanlar

| # | İş | Not |
|---|---|---|
| E1 | Mobil için Rust çekirdek | Kuyruk, temizleme ve teslimat mantığının tek uygulaması; iOS ve Android'e bağlanır |
| E2 | Otomatik düzeltme çalıştırıcısı | Ajanın önerdiği yamayı yalıtılmış ortamda uygular, testleri koşturur, PR açar; kendi başına merge etmez |

Kapsam dışı (bugün değil): ClickHouse, hosted çok kiracılı sürüm, mobil mağaza yayını.

## Özellik listesi (ana plan bittikten sonra)

Karar 2026-11-13: ana plandaki fazlar (ClickHouse ve hosted sürüm hariç) bitmeden başlanmaz. Panel görünümleri en sona kalır.
Çoğu sıfırdan değildir; "Mevcut" sütunu üzerine kurulacağı altyapıdır.

| # | Öncelik | Özellik | Mevcut | Kabul |
|---|---|---|---|---|
| F1 | P0 | Nedensellik grafiği | Oturum, trace, backend korelasyonu | Hangi istek hangi backend işlemini tetikledi, hangi hata diğerinin sonucu: kanıtlı kenarlar. Zaman sırası tek başına "neden" sayılmaz; kanıtsız ilişki "korelasyon" diye etiketlenir |
| F2 | P0 | Şüpheli commit ve kod sahipliği | Kesin build artifact + kaynak satırı | Hatanın çıktığı release ile öncesi arasında ilgili fonksiyonu değiştiren commit'ler, blame ve release diff kanıtıyla sıralı |
| F3 | P0 | Düzeltme doğrulama motoru | D5 (yapıldı) | PR merge + yeni release sonrası ölçüm; yeterli trafik yoksa "fixed" değil "insufficient evidence". D5 üzerine PR/commit bağlantısı eklenir |
| F4 | P0 | İş akışı etki analizi | Domain zaman çizgisi, D2 | Çökme olmayan ama akışı bozan hatalar: ödeme / teklif akışında takılan kullanıcılar, öncesi-sonrası tamamlama oranı |
| F5 | P1 | Otomatik regresyon tespiti | D1 (yapıldı) | Hata oranına ek olarak gecikme ve iş akışı başarısızlık oranı; sürüm benimsenme oranı hesaba katılır; anlamlı artışta otomatik issue |
| F6 | P1 | Kanıta dayalı kök neden sıralaması | Kaynak gösteren inceleme paketi | Tek ve kesin görünen neden yerine: adaylar, destekleyen kanıt, çelişkiler, eksik veri |
| F7 | P1 | SDK uçuş kaydedici | Halka tampon (breadcrumb), spool | Cihazda son kritik olaylar sınırlı halkada; hata anında öncesi bağlam. Normalde düşük maliyet |
| F8 | P1 | İz bütünlüğü ve kapsama puanı | coverage / warnings / truncated | Paketin ne kadarının gerçekten gözlendiği: eksik backend span, çevrimdışı olay, düşen telemetri, eşleşmeyen artifact ayrı ayrı |
| F9 | P1 | Yeniden üretme tarifi | Oturum zaman çizgisi + domain olayları | Cihaz, release, flag, durum ve eylem sırasından test tarifi. Deterministik replay garantisi verilmez |
| F10 | P2 | Feature flag / deney korelasyonu | Domain bağlamı (flag yakalama yok) | Kullanıcının flag ve varyantı yakalanır; yalnız belirli varyantta çıkan hatalar ayrılır |
| F11 | P2 | Sorgu ve bağımlılık hata bağlamı | Backend işlemleri / span'ler | Postgres sorgu parmak izi, Redis zaman aşımı, kuyruk tekrar denemesi, dış servis hatası aynı incelemede; ham SQL parametresi ve hassas veri toplanmaz |
| F12 | P2 | Ajan devir ve doğrulama sözleşmesi | Salt-okunur MCP | Issue, kanıt, ilgili kod, etki alanı ve test beklentisi tek tip sözleşmeyle. Kod değiştirme yetkisi Argus'ta değil, kodlama ajanında |
