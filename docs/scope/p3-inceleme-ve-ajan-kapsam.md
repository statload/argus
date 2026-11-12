# P3 — İnceleme, etki ve ajan (kapsam)

Durum: **planlandı**. Karar tarihi 2026-11-13. P2.5 ve P2'nin kalanı ile birlikte yürür.

Hedef: Argus hatayı göstermekle kalmaz; neyin bozduğunu, kimi etkilediğini ve düzelip düzelmediğini söyler.

## Dış değerlendirmenin "belirsiz / kısmi" bulduğu noktalar

Her biri için önce mevcut durum denetlenir (kod + test), README'de kanıtıyla yazılır, eksik kapatılır.

| Konu | Değerlendirme | Yapılacak |
|---|---|---|
| Etkilenen kullanıcıları bulma | Kısmi kanıt | Kullanıcı / oturum / kritik akış bazlı etki hesabı; issue ve release düzeyinde |
| Regresyon tespiti | Belirsiz | Release karşılaştırmasından otomatik "bu sürüm şunları başlattı / geri getirdi" sonucu |
| Ajana kod değişikliği önerme | Kısmi | Kaynak referanslı inceleme paketinden yama önerisi (öneri; uygulama P4 çalıştırıcısında) |
| İnceleme merkezli panel | Belirsiz | Issue listesi yerine bağlantılı zaman çizgisi, release ve kod kanıtı öne çıkar |

## İşler

| # | Öncelik | İş | Kabul |
|---|---|---|---|
| D1 | P1 | Otomatik regresyon tespiti | Yeni release'in başlattığı ve geri getirdiği hatalar, o release görüldükten sonra elle sorgu olmadan listelenir; yanlış pozitifi sınırlayan eşik ve gözlem penceresi belgelidir |
| D2 | P1 | Etki analizi | Bir hata için: etkilenen kullanıcı, oturum, ve işaretlenmiş kritik akış (operation) sayıları; örneklemeli veride sayının güven aralığı ya da "alt sınır" olduğu açıkça belirtilir |
| D3 | P1 | Ajan kök neden hipotezleri | Ajan olası nedenleri kanıt referanslarıyla (olay, frame, commit, release) sıralar; kanıtsız iddia çıktıya giremez; bütçe tavanı zorunlu |
| D4 | P2 | İnceleme öncelikli arayüz | Issue sayfası tek ekranda zaman çizgisi + release + kod kanıtını bağlar |
| D5 | P2 | Düzeltme doğrulaması | "Şu release'te düzeltildi" işaretinden sonra hatanın o release ve sonrasında görülüp görülmediği izlenir; yeterli trafik gelmeden "doğrulandı" denmez |

## P4'ten öne alınanlar

| # | İş | Not |
|---|---|---|
| E1 | Mobil için Rust çekirdek | Kuyruk, temizleme ve teslimat mantığının tek uygulaması; iOS ve Android'e bağlanır |
| E2 | Otomatik düzeltme çalıştırıcısı | Ajanın önerdiği yamayı yalıtılmış ortamda uygular, testleri koşturur, PR açar; kendi başına merge etmez |

Kapsam dışı (bugün değil): ClickHouse, hosted çok kiracılı sürüm, mobil mağaza yayını.
