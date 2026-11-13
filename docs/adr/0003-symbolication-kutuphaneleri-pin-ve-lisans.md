# ADR 0003 — Symbolication kütüphaneleri: exact pin, lisans, doğruluk kapısı

Durum: kabul · 2026-11-12 · RFC §10 "P0-A pin görevi"

## Karar
| Crate | Pin | Lisans (crate metadata) | Paket içi LICENSE |
|---|---|---|---|
| `sourcemap` | `=9.3.2` | BSD-3-Clause | var, hash `THIRD_PARTY.md`'de |
| `symbolic` | `=13.9.0` (features: debuginfo, symcache, demangle) | MIT | **facade crate LICENSE dosyası taşımıyor** — dağıtım öncesi upstream metniyle eşlenecek |
| `proguard` | `=5.10.5` | **BSD-3-Clause** (RFC'de "doğrulanmadı" idi; crate metadata + paket içi LICENSE ile doğrulandı) | var |

`Cargo.lock` sabit; `scripts/third-party.py` her bağımlılık değişiminde `THIRD_PARTY.md`'yi (sürüm, checksum, SPDX, pinlenen
crate'lerin feature listesi ve LICENSE hash'leri) yeniden üretir. Bu metadata düzeyinde bir kayıttır, hukuki inceleme değildir.

## Doğruluk kuralları
- Artifact eşleşmesi **tam kimlikle**: `artifact_set_id` + dosya adı (JS), debug id (native), `artifact_set_id` (R8). Yakın sürüm tahmini yok.
- Eksik/yanlış artifact kaynak satırı üretmez: frame ham kalır, durum `missing_artifact` / `invalid_artifact`.
- JS: en yakın token başka bir generated satırdaysa eşleşme sayılmaz. R8: frame `r8-map-id-…` taşıyorsa mapping'in `pg_map_id`'si uyuşmalı.
- Native: `relative = instruction_addr − image_addr`; çöken frame dışındaki frame'lerde `−1`; arm64e PAC maskesi.
- Kendi kodumuz: artifact seçimi, kanonik frame dönüşümü, cache, hata durumları. Retrace/unwind algoritması yazılmadı.

## Fixture ve referanslar (`fixtures/`)
| Yol | Referans | Durum |
|---|---|---|
| JS minified + map | Node'un minified bundle için bastığı gerçek stack | geçiyor |
| Native arm64 Mach-O + DWARF, inline dahil | Apple `atos -i` çıktısı | geçiyor; ayrıca gerçek KSCrash 2.6.1 raporu + uygulama dSYM'i iOS simülatöründe geçiyor |
| R8 mapping, inline dahil | elle yazılmış mapping (birim/e2e) + **gerçek R8 8.12 build'i, Google `retrace` çıktısıyla birebir** (`scripts/crash-matrix/run.py`, Android `native` hücresi) | geçiyor |
| Hermes bytecode + composed map | gerçek Expo 57 / RN 0.86 Release build'i (iOS simülatör) | geçiyor (`scripts/ios-crash-matrix.sh`); repoda statik fixture yok, doğrulama build alınarak yapılıyor |

## Yükseltme prosedürü
Pin değişikliği = fixture suite + `scripts/third-party.py` + lisans farkı incelemesi. Fixture uyuşmazlığında özel parser'a sessiz geçiş yok.
