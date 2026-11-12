# ADR 0004 — Tenant izolasyonu: credential + uygulama kontrolü + FORCE RLS

Durum: kabul · 2026-11-12 · RFC §20

## Karar
- Tenant her zaman **credential'dan** çözülür; istemci/model tenant alanı güvenilmez. URL'deki proje yalnız o tenant içinde aranır;
  başka tenant'ın kaydı ile olmayan kayıt aynı 404 cevabını alır.
- Runtime rolü `argus_app`: owner/superuser/BYPASSRLS değil. Tenant tablolarında `ENABLE + FORCE ROW LEVEL SECURITY`,
  politika `tenant_id = current_setting('app.tenant_id')`. Her tenant işlemi `Db::tenant_tx` içinde; `set_config(..., true)` transaction-local.
- Credential çözümü tenant bilinmeden yapılır → `argus_resolve_api_key` SECURITY DEFINER fonksiyonu (`api_keys` bu yüzden FORCE değil).
- `jobs` tablosu RLS'siz altyapı tablosudur (payload yalnız kimlik taşır); worker job'un tenant'ına `tenant_tx` ile girer.
- Event partition'ları migration rolüne aittir, `argus_app`'e doğrudan grant yoktur; erişim RLS'li parent üzerinden.
- Anahtar türleri: `ingest` (public, yalnız proje+kota), `upload`, `read`, `admin`. Dashboard: HttpOnly SameSite=Strict cookie + CSRF header.

## Kanıt
`product.rs::tenant_isolation_holds_at_api_and_database_level` (API 404 eşitliği, WHERE'siz sorguda 0 satır, cross-tenant INSERT reddi,
test rolünün RLS'e tabi olduğu), `credentials_and_key_kinds_are_enforced`, `dashboard_login_cookie_and_csrf`. `argus doctor` rolü kontrol eder.

## Açık
Pentest, abuse/load testi ve hosted SaaS auth tasarımı yapılmadı; satış öncesi ayrı kapı (RFC §22).
