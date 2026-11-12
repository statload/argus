# ADR 0002 — Ingest ve teslim sözleşmesi

Durum: kabul · 2026-11-12 · Normatif metin: `docs/protocol/wire-v1.md`

## Karar
- **En az bir kez teslim + sunucu dedup.** SDK `event_id`'yi bir kez üretir, ACK gelene kadar aynı kimlikle yeniden dener.
- **ACK yalnız commit sonrası.** Event + `event_dedup` + (hata ise) `error_events` + işleme job'u tek transaction; tek SQL ifadesi.
- **Event başına sonuç:** `accepted | duplicate | rejected | retryable`. Bozuk bir event batch'i reddettirmez.
- **Dedup anahtarı** `(tenant, project, event_id)`, partition'lı `events` tablosunun dışında, 8 gün (istemci retry TTL'i 7 gün).
- **Sıra:** credential → kota → boyut/decompression limiti → şema → redaction → kimlik → transaction → ACK.
- **Scrubbing iki kez:** SDK'da spool'dan önce, sunucuda kalıcı yazımdan önce (aynı kurallar, ortak fixture'lar).
- **İşleme idempotent:** occurrence event kimliğiyle anahtarlı; rollup'lar `processing_ledger` ile bir kez; job tamamlanması
  efektlerle aynı transaction'da ve lease CAS'i ile.

## Kanıt
`crates/e2e/tests/p0a.rs`: ACK kaybı retry'ı, claim sonrası worker ölümü + zombi worker, poison job dead-letter.
`crates/e2e/tests/product.rs`: limitler, gzip bomb, derin JSON, 429, tombstone.

## Açık
- (A) event başına job ↔ (B) batch başına job benchmark'ı yapılmadı (RFC §11 ölçüm listesi).
- Performans hedefleri (kabul p95 < 200 ms, lag < 10 sn) **ölçülmedi**.
