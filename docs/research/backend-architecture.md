# Backend architecture

What the research says about the shape of the API: how tenants share one PostgreSQL database,
how the tenant hierarchy scopes data, what POS vendors keep online-only, and how money, time
and reports are stored. Sync has its own file (`sync.md`), and so do identity and device trust.

How to read this file. Each bullet under "Findings" is a sourced fact: the link and the check
date at the end of the bullet cover every sentence in it. "Search snippet" means only a
search-engine summary of the page was seen. A bullet that starts with "Assessment" is a
judgement, not a sourced fact. The stack picks, including the tenant isolation mechanics, are in
`../stack.md` (layer 10).

## Tenancy in PostgreSQL

### Findings

- AWS prescriptive guidance for SaaS on managed PostgreSQL has a page that recommends row-level security for pooled (shared) tenant data (search snippet). ([AWS Prescriptive Guidance: row-level security recommendations](https://docs.aws.amazon.com/prescriptive-guidance/latest/saas-multitenant-managed-postgresql/rls.html), checked 2026-12-09)
- By default the table owner bypasses RLS policies unless the table is altered with FORCE ROW LEVEL SECURITY, and the guidance is to connect as a non-owner role so policies apply (search snippets). ([AWS Prescriptive Guidance](https://docs.aws.amazon.com/prescriptive-guidance/latest/saas-multitenant-managed-postgresql/rls.html), [Encore: Postgres RLS for multi-tenant](https://encore.dev/articles/postgres-row-level-security-multi-tenant), checked 2026-12-09)
- Crunchy Data says RLS policies can key off the connecting user and that RLS "can also be handy to ensure data safety for multi-tenant applications" (search snippet). ([Crunchy Data: Row Level Security for Tenants in Postgres](https://crunchydata.com/blog/row-level-security-for-tenants-in-postgres), checked 2026-12-09)
- `set_config` with `is_local` set to true lasts only until the end of the current transaction. A plain SET lasts for the session, so on a pooled connection it carries over to the next user of that connection. ([PostgreSQL: system administration functions](https://www.postgresql.org/docs/19/functions-admin.html), [PostgreSQL: SET](https://www.postgresql.org/docs/19/sql-set.html), checked 2026-12-10)
- PgBouncer in transaction pooling mode returns the server connection to the pool when the transaction finishes. ([PgBouncer configuration](https://www.pgbouncer.org/config.html), checked 2026-12-09)
- PgBouncer's feature table marks SET/RESET and LISTEN as "Never" supported in transaction pooling, allows NOTIFY, and does not mention `set_config` or SET LOCAL. ([PgBouncer features](https://www.pgbouncer.org/features.html), checked 2026-12-10)
- A guide for an RLS tenancy library says to set the tenant per transaction with SET LOCAL or `set_config(..., true)`, and that a session-level setting is safe behind a pool only with explicit cleanup (search snippets). ([django-rls-tenants: connection pooling](https://dvoraj75.github.io/django-rls-tenants/guides/connection-pooling), [Heroku: PgBouncer best practices](https://devcenter.heroku.com/articles/best-practices-pgbouncer-configuration), checked 2026-12-09)

### Assessment

- Assessment: for thousands of mostly tiny tenants, a shared schema with `tenant_id` on every table and forced RLS is the cheapest model. Schema-per-tenant means thousands of schemas to migrate on every release. Database-per-tenant multiplies pools and backups.
- Assessment: put `tenant_id` first in every primary key or unique index, so one large tenant can later move to its own database.
- Assessment: a pooled design makes single-tenant restore hard. Keep a per-tenant export job (`COPY ... WHERE tenant_id = $1` per table) instead of relying on point-in-time recovery for one tenant.
- Assessment: the main noisy-neighbour risk is one tenant's heavy report. Per-tenant rate limits, a `statement_timeout` and rollup tables cover it.
- Assessment: a CI test should fail when a tenant table lacks `tenant_id`, a policy or FORCE ROW LEVEL SECURITY, next to a two-tenant suite that tries every access path.

## Tenant hierarchy and scoping

### Findings

- Shopify POS numbers offline orders with a register-ID prefix plus a receipt number, for example `#1-1005`. ([Shopify Help: POS offline features](https://help.shopify.com/en/manual/sell-in-person/shopify-pos/selling-offline/offline-features), checked 2026-12-09)
- Toast uses one wired device per location as a "local hub" that relays orders between devices on the same network and to the cloud. ([Toast: offline mode with local sync](https://doc.toasttab.com/doc/platformguide/platformOfflineModeLocalSync.html), checked 2026-12-09)
- majoo markets stock transfers between locations as part of its inventory module. ([majoo: minimarket and grosir](https://majoo.id/bisnis/aplikasi-kasir-dan-point-of-sale-minimarket-dan-grosir), checked 2026-12-09)

### Assessment

- Assessment: scope by the decided levels. Tenant (billing account) holds the catalogue, categories, roles, staff, customers and promotions. Legal entity (optional) holds a tax number and PKP status, for groups with several tax numbers. Outlet holds a time zone, address, business-day cut-off, receipt header and footer, stock, shifts and tender list. Device holds a device key and its own receipt and order number sequence.
- Assessment: every row carries `tenant_id`, and outlet-scoped rows also carry `outlet_id`. That allows partial sync per outlet and outlet-scoped role memberships.
- Assessment: a user is global (one login), and memberships grant a role per tenant with an optional list of outlets.
- Assessment: settings are layered tenant, then outlet, then device, and the lowest defined level wins.
- Assessment: prices start as one tenant-level price per item. Per-outlet price overrides are a later addition.

## What POS vendors keep online-only

### Findings

- Loyverse stores offline sales on the device marked "Unsynced" and syncs them when the connection returns. Sign-out is blocked while receipts are unsynced, refunds need the internet, and offline sales are not visible in the back office until synced. ([Loyverse Help: offline use of POS](https://help.loyverse.com/help/offline-work-of-pos), checked 2026-12-09)
- Shopify POS offline allows cash and custom payments and manual discounts. Login, creating products, customer search or edit, gift cards, exchanges, returns, voids, discount codes and automatic discounts do not work offline. Signing out or turning the device off "might cause loss of offline orders". ([Shopify Help: POS offline features](https://help.shopify.com/en/manual/sell-in-person/shopify-pos/selling-offline/offline-features), checked 2026-12-09)
- Toast offline does not offer gift cards, loyalty, customer credits, online reports, or logging in and out. ([Toast: offline mode with local sync](https://doc.toasttab.com/doc/platformguide/platformOfflineModeLocalSync.html), checked 2026-12-09)
- Square offline card payments must be uploaded within 24 hours (Reader, Stand) or 72 hours (Register, Terminal, Handheld), and pending offline payments are lost on logout, app deletion or factory reset (search snippets). ([Square: offline payments time limits](https://squareup.com/help/us/en/article/8106-offline-payments-time-limits), [Square Developer: offline payments](https://developer.squareup.com/docs/mobile-payments-sdk/ios/offline-payments), checked 2026-12-09)

### Assessment

- Assessment: vendors keep the offline surface narrow. Sales and cash work offline, while anything that needs global state (refunds, customer edits, gift cards, login) waits for the connection. The owner's decision to keep refunds, catalogue edits and staff management online-only follows the same pattern.
- Assessment: the device outbox is the only copy of an unsynced sale, so the API must accept pushes from a device whose tenant has lapsed or whose credential is revoked, and the owner needs an alert when a device has been silent too long.

## Money, quantities and time

No source covers these points. Every line is an assessment.

- Assessment: store money as `BIGINT` whole rupiah, never as a float. NUMERIC with a bounded scale is the fallback if another currency is ever needed.
- Assessment: store quantities for kg or litre as `NUMERIC(12,3)` on the server and `rust_decimal` in Rust. `../stack.md` notes that decoding a NUMERIC wider than about 28 digits into Decimal fails, so keep columns bounded.
- Assessment: round each tax or service amount per bill, not per line, and record any cash rounding as its own amount.
- Assessment: store timestamps as `timestamptz` in UTC. Each outlet has an IANA zone (`Asia/Jakarta` for WIB, `Asia/Makassar` for WITA, `Asia/Jayapura` for WIT) and a business-day cut-off such as 04:00.
- Assessment: compute `business_date` once at ingest and store it, so reports group by a stored column. Keep both the device time and the server receive time on each sale.

## Reports and live dashboards

### Findings

- axum has built-in SSE support (`axum::response::sse`). ([docs.rs: axum sse](https://docs.rs/axum/latest/axum/response/sse/index.html), checked 2026-12-10)
- PgBouncer marks LISTEN as "Never" in transaction pooling, so a listener needs a direct or session-mode connection. ([PgBouncer features](https://www.pgbouncer.org/features.html), checked 2026-12-10)

### Assessment

- Assessment: keep OLTP in PostgreSQL plus daily rollup tables per tenant, outlet and business date, and per product per day. Never query raw sales on each dashboard refresh.
- Assessment: live dashboards use SSE while the owner app is open, and FCM push for events that matter when it is closed (shift closed, low stock, a device silent too long).
- Assessment: a columnar store pays off only when cross-tenant analytics or long raw scans dominate. Rollups are likely enough for years at this scale.

## Security baseline

- Assessment: `device_id`, `tenant_id` and `outlet_id` come from the verified credential, never from the request body.
- Assessment: keep an append-only audit table (who, which device, tenant, action, before and after) for price changes, voids, refunds, role changes and auth events, written in the same transaction as the change.
- Assessment: alert on unsynced-sale age per device, because a wiped device loses whatever it had not pushed.
