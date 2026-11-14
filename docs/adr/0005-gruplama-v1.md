# ADR 0005 — Gruplama v1 ve issue yaşam döngüsü

Durum: kabul · 2026-11-12 · RFC §16 · Kod: `crates/domain/src/fingerprint.rs`, `crates/storage-postgres/src/errors.rs`

> **2026-11-14: stack'li hatalar için kimlik kuralı ADR 0035 (gruplama v2) ile değişti.** v1 kuralları dondurulmuş olarak
> (`compute_version(…, 1)`) duruyor; sürüm proje başına seçiliyor, yeni proje v2 ile başlıyor; v1 issue'larının v2'ye geçişi
> (devam / bölünme, durum aktarımı) ADR 0035'te. Aşağıdaki diğer kurallar (provisional, occurrence, durumlar, observation) geçerli.

- Fingerprint deterministik ve sürümlü (`GROUPING_VERSION = 1`): hata tipi + seçilmiş (öncelikle in-app) frame imzaları;
  stack yoksa `error_code` + route/ad + mesaj şablonu. Satır numarası imzaya girmez. Embedding kimliğin parçası değil.
- Mesaj şablonu: UUID, hex, URL, tırnaklı metin, ondalık ve ≥5 haneli sayılar yer tutucuya çevrilir; kısa sayılar (HTTP 404/500) korunur.
- Symbolicate edilmemiş frame'lerden üretilen fingerprint **provisional**'dır. Artifact gelince event yeniden işlenir; fingerprint
  değişirse occurrence yeni issue'ya **taşınır**, sayaçlar aynı transaction'da uzlaşır; boşalan provisional issue hedefe alias olur.
- Occurrence `(project, event_id)` ile anahtarlıdır: retry ve reprocess sayıyı artırmaz.
- Durumlar `new → acknowledged → resolved`, sistem `regressed` yapar: occurrence çözümden sonra olmuşsa **ve** release'i fix release'inden
  eski değilse (release sırası = sunucunun ilk gördüğü an). Eski offline build'den gelen geç upload regression değildir.
- Android/iOS `observation` sınıfı kayıtlar (OS kill, low-memory, zaten yakalanmış crash'in exit kaydı) issue üretmez.

Açık: manuel merge/split ve audit'i, sürüm yükseltmede eski olayları yeniden gruplama aracı (kullanıcı tanımlı `fingerprint` artık var: wire-v1).
