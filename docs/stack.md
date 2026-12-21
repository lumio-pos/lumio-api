# Stack

The owner fixed the backend stack on 10 December 2026. Every component below was checked that
day against its current release and against the hosting decision: one Azure VM with 1 vCPU and
1 GB RAM (owner decision Q16). PostgreSQL runs on that same VM. Q numbers refer to the owner's
numbered list of 24 product questions, which `open-questions.md` explains.

The owner decided the same day that identity is built in-house, which is what layers 4 and 12
assume. Decided by the owner on 11 December 2026 (Q15): cashier devices sync through a custom
operation log built in this API on the same VM, and PowerSync is not used. So no sync service runs
beside the API, and the layers and the memory budget below stay as they are. `research/sync.md`
holds the evidence and the conditions for looking at the choice again. The other answers of that
day (the release split, staff PINs, role templates, retail scope) do not change the stack, and
neither do the answers of 17 December 2026 (no supervisor approvals, staff in several outlets,
the PBJT rate, discounts).

The choices inside these layers that stay open are in `open-questions.md`, under "The team
decides". The proposed answers that the owner's sessions build on since 19 December 2026 are in
`contract/questions.md`.

The layers 13, 15, 17 and 18 hold choices the session settled on 19 December 2026 (`CLAUDE.md`,
"Decided on 19 December 2026"). The owner can overturn each of them.

A sentence marked "assessment" is a judgement, not a sourced fact. Memory figures are estimates.
Nothing here was measured on the VM. All versions and sources were checked on 10 December 2026,
except where a line names 19 December 2026.

## The stack at a glance

| # | Layer | Pick | Version checked |
|---|---|---|---|
| 1 | Language and web framework | Rust with axum | axum 0.8.9 (2026-04-14, MSRV 1.80, newest and newest stable on crates.io) |
| 2 | Async runtime | tokio, LTS line | tokio 1.53.x LTS (latest patch 1.53.3, supported until September 2027). The newest stable is 1.54.1 (2026-10-21, MSRV 1.85). 1.54.0 is yanked. |
| 3 | HTTP middleware, rate limiting and sync ingest budget | tower, tower-http, an in-house keyed limiter | tower 0.5.3, tower-http 0.7.1 (2026-08-31). No governor. |
| 4 | Sessions and tokens | opaque tokens for every credential, own session table for the web, jsonwebtoken only for device-key proofs and the FCM assertion | jsonwebtoken 12.0.0 (2026-11-13, MSRV 1.88). Alternatives: tower-sessions 0.15.0 (2026-02-01), tower-sessions-sqlx-store 0.16.0 (2026-11-11, on sqlx ^0.9), axum-login 0.19.0 (2026-11-21). |
| 5 | Secrets | outside the repo and the binary | not verified |
| 6 | OpenAPI and client code | utoipa with utoipa-axum | utoipa 6.0.0 (2026-09-22, MSRV 1.88), utoipa-axum 0.3.0 (2026-09-22, requires utoipa ^6.0.0 and axum ^0.8.4) |
| 7 | Database engine and version | PostgreSQL 18 on the same VM | PostgreSQL 18.7 (2026-11-12, supported until 2030-11-14) |
| 8 | Database access layer | SeaORM 2 on SQLx 0.9 | sea-orm 2.0.4 (2026-09-27, MSRV 1.94.0), sqlx 0.9.1 (2026-11-18, MSRV 1.94.0) |
| 9 | Migrations | sqlx migrate, a separate deploy step | sqlx and sqlx-cli 0.9.1 |
| 10 | Tenant isolation mechanics (row-level security, per-transaction settings, database roles, pooling) | forced RLS, non-owner app role, TenantTx, no pooler | not verified (practice, not a versioned component) |
| 11 | Background jobs and scheduling | in-house periodic jobs in the API process, systemd timers for OS tasks | not a versioned component. No apalis. |
| 12 | Password hashing | Argon2id, capped concurrency | argon2 0.6.0 (2026-08-27, MSRV 1.85), password-hash 0.6.1 (0.6.0 is yanked) |
| 13 | Observability, alerting and log retention | tracing to JSON logs, optional OTLP, Better Stack Uptime for alerts | Better Stack Uptime, free plan (checked 2026-12-19). tracing 0.1.44, tracing-subscriber 0.3.23, opentelemetry, opentelemetry_sdk and opentelemetry-otlp 0.33.1 (2026-10-09), tracing-opentelemetry 0.34.0 (2026-09-23), sentry 0.49.6 (2026-11-16, MSRV 1.89) |
| 14 | Testing | testcontainers, proptest, cargo-deny | testcontainers 0.28.0, testcontainers-modules 0.15.0, proptest 1.12.0, turmoil 0.7.2, cargo-deny 0.22.3, cargo-audit 0.23.0 |
| 15 | Build, deployment and process supervision | CI builds, systemd on the VM, in Azure Indonesia Central (fallback rule in layer 15) | not verified (the distro's systemd version, current docs show systemd 262) |
| 16 | TLS and reverse proxy | Caddy | Caddy v2.11.9 (05 Nov, year inferred as 2026 from asset timestamps) |
| 17 | Backups and restore | pgBackRest to Azure Blob | pgBackRest v2.60.1 (2026-11-16) |
| 18 | Outbound HTTP and email | reqwest 0.13 with rustls on ring, Resend API | reqwest 0.13.5 (2026-09-08), rustls 0.23.48, ring 0.17.14 |

## Layer notes

### 1. Language and web framework

- **Pick.** Rust with axum, one stateless API service on the fixed VM. Live owner dashboards use axum's built-in SSE (`axum::response::sse`). Open streams are capped by an explicit tokio Semaphore, because axum 0.8.9 has no connection cap. The toolchain is pinned to Rust 1.94 or newer, which is the highest MSRV among the runtime crates (SeaORM 2.0.4 and SQLx 0.9.1).
- **Version.** axum 0.8.9 (2026-04-14, MSRV 1.80, newest and newest stable on crates.io).
- **Maturity.** Stable, but still 0.x. No 0.9 is published. The Unreleased changelog section already lists breaking items.
- **Why.** The earlier desktop point of sale, an existing product and not the new `lumio-desktop` cashier, already embeds axum, so the team's knowledge carries over. A single stateless Rust process is the smallest kind of API server for a 1 GB VM (assessment).
- **Risk.** The next axum release carries breaking changes. The default body limit is 2 MB, so sync batch routes need an explicit limit. `ListenerExt::limit_connections` is only in Unreleased, so it cannot cap SSE connections in 0.8.9. Per-stream memory, the default keep-alive interval and slow-client backpressure are undocumented. A request-wide TimeoutLayer would cut SSE streams.
- **Alternative.** actix-web (not compared in any source, and it throws away existing axum knowledge).
- **Sources.** <https://crates.io/api/v1/crates/axum>, <https://github.com/tokio-rs/axum/blob/main/axum/CHANGELOG.md>, <https://docs.rs/axum/latest/axum/extract/struct.DefaultBodyLimit.html>, <https://docs.rs/axum/latest/axum/response/sse/index.html>, <https://docs.rs/axum/latest/axum/middleware/index.html>, <https://docs.rs/crate/sea-orm/2.0.4/source/Cargo.toml>, <https://crates.io/api/v1/crates/sqlx>

### 2. Async runtime

- **Pick.** tokio multi-thread runtime. It gets one worker on 1 vCPU by default. Set `max_blocking_threads` low, or put a tokio Semaphore around `spawn_blocking`, so Argon2 hashing is capped.
- **Version.** tokio 1.53.x LTS (latest patch 1.53.3, supported until September 2027). The newest stable is 1.54.1 (2026-10-21, MSRV 1.85). 1.54.0 is yanked.
- **Maturity.** Stable (LTS line).
- **Why.** Every other crate in the stack runs on tokio. The LTS line gives a patch window to September 2027 without chasing monthly minors.
- **Risk.** `max_blocking_threads` defaults to 512 with 2 MiB stacks, so without an explicit cap a login burst can start many concurrent hashes and exhaust RAM. Never let `Cargo.lock` sit on the yanked 1.54.0. Nobody checked whether any crate here requires tokio 1.54.
- **Alternative.** tokio 1.54.1 (current line), or the current_thread flavour.
- **Sources.** <https://crates.io/api/v1/crates/tokio>, <https://github.com/tokio-rs/tokio>, <https://docs.rs/tokio/latest/tokio/runtime/struct.Builder.html>, <https://raw.githubusercontent.com/tokio-rs/tokio/master/tokio/CHANGELOG.md>

### 3. HTTP middleware, rate limiting and sync ingest budget

- **Pick.** tower for layering, plus a global ConcurrencyLimitLayer around login and reset routes. tower-http provides TraceLayer, TimeoutLayer (not on SSE routes), RequestBodyLimitLayer and request IDs. Keyed limits use a small in-house axum middleware over a fixed-window counter in one shared map: per IP before auth, per tenant and per device after auth. The map has a hard cap on keys and a sweep of expired windows when it is full. The client IP is taken only from the forwarded header that Caddy sets, never from arbitrary client headers. Built in LUM-39 in `src/api/rate_limit.rs`: two capped tables of 10,000 keys, one for client addresses with a shared overflow bucket per group when full, one for hashed email addresses that lets a new address through when full. An IPv6 client is one /48. Mail has two hourly pools, sign-up codes and account mail, so a sign-up flood cannot stop reset links. Sync push gets its own budget (assessment): a maximum batch size, paging until a 7-day backlog drains, a separate generous per-device push limit, and server-side ingest concurrency of 1 to 2. Built in LUM-49 in `src/api/sync/budget.rs`, as an extractor of the push route and not in the per-IP table: it authenticates first, takes the device's place in an in-flight set before the body is read and one of 2 ingest places after the bytes are read and before they are parsed, and a refusal is a 429 that counts as contact, unless the device has a push running that writes it. A push waits for an ingest place up to 5 s in the order of arrival, while at most 8 MiB of bodies wait, so the places are shared between the tills (LUM-89). The numbers were settled by the load test (LUM-61), see Measured below. Settled by the session on 20 December 2026 (LUM-49), and the wait and the waiting room on 22 December 2026 (LUM-89).
- **Version.** tower 0.5.3, tower-http 0.7.1 (2026-08-31). No governor.
- **Maturity.** tower and tower-http are stable 0.x. The limiter is not a versioned component.
- **Why.** tower's own RateLimitLayer takes only a count and a period, with no key. axum issue 2634 is open and reports cloned layers getting separate state. A fixed-window limiter with a capped map is small, and `.claude/rules/code-quality.md`, "Dependencies", asks for no dependency that is not needed (assessment). governor's API and its memory per key were never read, and tower_governor has had no release or commit since August 2025, so it may block a future axum upgrade (assessment).
- **Risk.** Every scanned IP adds a key, so the cap and the overflow rule must be tested. Several tills in one shop share one NAT IP at shift start, so per-IP limits must not throttle them. A 429 on a backlog push must not push a device toward its 7-day lock, so a throttled push still counts as contact (assessment). A fixed window lets a client send up to twice the limit across a window edge (assessment). tower-http 0.7 broke 0.6 examples, including compression behaviour.
- **Measured (LUM-61).** Run on 21 December 2026 at 06:11 WITA with `examples/push_backlog` at its defaults: 6 tills of 3,500 sales each, so 21,000 sales with shifts, recipes, options, discounts, PBJT both ways and cash, QRIS and split payments, through the real routes. Machine: Intel Core i7-10700 (8 cores, 2.9 GHz base), 31 GiB RAM, Linux 7.0.0-48, Docker 29.9.3 on cgroup v2. The API (release build, one tokio worker) and the `postgres:18.7` container were both held to CPU 0, the container to 640 MiB with `shared_buffers` 128 MiB, `max_connections` 20 and fsync on, so the two share one core as they do on the VM. The example itself ran on the other CPUs. The times are a lower bound for the VM: one desktop core with a local NVMe disk is faster than a burstable vCPU, and a size such as Standard_B1s has a 10 % base CPU once its credits are gone (`docs/research/identity-and-auth.md`, Azure Bv1 series, checked 10 December 2026). At a tenth of the speed the fleet drain below would take about 16 minutes, over its line (assessment). LUM-72 repeats the run on the VM, with credits banked and drained, and decides. Results, all pass lines met: till 1 alone 21.2 s in 71 requests (push request p50 297 ms, max 704 ms, no 429); five tills together 96.3 s (tills finished between 57.5 s and 96.2 s, 455 requests of which 100, 22.0 %, were 429 and resent after 2 s, the longest wait of one batch 84.4 s, largest body 143 KiB, push request p50 347 ms, p95 1.23 s, max 1.52 s); the owner's shift list, read every 500 ms meanwhile, p50 4 ms, p95 9 ms, max 57 ms; a stock receipt of the owner, sent every second on the same outlet, p50 362 ms, p95 1.10 s, max 1.31 s, so it waits for one batch as the stock lock of the outlet makes it; resend of the whole log of till 1, all `duplicate`, in 1.0 s with one forced token refresh. No 5xx, no flag, no quarantined operation, no ERROR line, and every row, shift cash and stock level equal to what the tills sent.
- **Measured, largest cases (LUM-61).** The contract caps a sale at 200 lines, a recipe at 100 ingredients, a line at 20 modifiers of 20 ingredient changes each, and a request at 1 MiB and 50 operations. The 50 operations do not bind on such sales. The largest sale is 31,200 movements in a body of 936 KiB, which is 1.5 s alone. The largest request is 14 sales of 200 recipe lines, which is 280,000 movements in 983 KiB, because a recipe line writes the most movements for its bytes. Before the movement budget, that request held the stock lock of the outlet for 14.6 s, so a stock receipt of the owner and the pushes of a second till on the same outlet waited out the statement timeout of 5 s and got 500: 2 of 3 receipts and 2 pushes, and one batch of the second till waited 14.4 s (run with `--devices 2 --sales 100`, because these probes do not depend on the sizes). With the budget of 20,000 movements per request (`docs/contract/sync.md`, Budget) the same batch took 15.0 s over 14 requests, 13 of them cut short. The second till then pushed 200 sales in 5.0 s with no 5xx and a longest wait of one batch of 1.3 s, and the owner's receipts (14 accepted) waited 1.0 s at most. Memory of the API (VmHWM): 52.2 MiB after setup (sign-up and sign-in hash with Argon2id), 175.5 MiB after two tills sent the largest sale at once (two bodies are parsed at once, `INGEST_CONCURRENCY`), and 183.2 MiB after the largest batch and at the end, which is 17 MiB under the 200 MiB line. Assessment: the 1 MiB bodies set the peak and not the movements, because a sale of 71 KiB and 20,000 movements peaked at 103 MiB in an earlier run. The PostgreSQL container reached its 640 MiB limit with page cache (449 MiB at the end, 168 MiB anonymous) and was not killed. The other constants stay: 50 operations, 1 MiB, ingest concurrency 2, `Retry-After` 2 s. The 22 % of 429 and the spread of finish times cost no pass line. A run of 16 tills with 500 sales each (`--devices 15 --sales 500`) met every line but showed that the budget did not share the places fairly: 52.3 % of the requests were 429, tills finished between 4.8 s and 62.5 s, and one batch waited 56.8 s. Settled by the session on 21 December 2026 (LUM-61).
- **Measured, fair places (LUM-89).** On 22 December 2026, on the same machine, the 15-till run twice before the change gave 49.5 % and 49.8 % of the requests as 429, tills finished between 5.7 s and 52.6 s and between 5.1 s and 57.0 s, the longest wait of one batch was 46.8 s and 52.5 s, and the batch time was p50 596 ms and 575 ms with a mean of 2.5 s and 2.6 s. The change lets a push wait up to 5 s for a place in the order of arrival, with 8 MiB of waiting bodies at most. After it the same run twice gave 1.2 % and 4.6 % of 429, tills finished between 47.4 s and 50.0 s and between 51.1 s and 57.2 s, the longest wait of one batch was 12.3 s and 19.9 s, and the batch time was p50 4.4 s and 5.0 s with a mean of 4.4 s and 5.0 s. Assessment: the mean batch time at 15 tills on this PC, nearly all of it waiting, is near the 5 s limit, so in the second run 8 pushes waited in vain, were refused, and rejoined at the back, and those are the long batches. The API peak (VmHWM) was 150.8 MiB and 151.7 MiB against 151.1 MiB and 151.9 MiB before, because the bodies of this run are 136 KiB. The five tills of the default run (`--devices 5 --sales 3500`) took 96.0 s before, finished between 50.9 s and 96.0 s, 20.8 % of the requests were 429 and the longest wait of one batch was 82.4 s. After the change they took 95.1 s, finished between 94.8 s and 95.1 s, none of the 355 requests was a 429 and the longest wait of one batch was 2.4 s. The push request times that the example prints include the wait now, so they are not comparable with those before. Settled by the session on 22 December 2026 (LUM-89).
- **Alternative.** governor 0.10.4 (2025-12-16) behind a thin middleware, tower_governor 0.8.0 (2025-08-14, keyed extractors, including SmartIpKeyExtractor, but stale), or per-IP limits in the reverse proxy.
- **Sources.** <https://crates.io/api/v1/crates/tower>, <https://docs.rs/tower/0.5.3/tower/limit/rate/struct.RateLimitLayer.html>, <https://github.com/tokio-rs/axum/issues/2634>, <https://crates.io/api/v1/crates/tower-http>, <https://github.com/tower-rs/tower-http/blob/main/tower-http/CHANGELOG.md>, <https://crates.io/api/v1/crates/governor>, <https://crates.io/api/v1/crates/tower_governor>, <https://github.com/benwis/tower-governor>, <https://docs.rs/axum/latest/axum/extract/struct.DefaultBodyLimit.html>

### 4. Sessions and tokens

- **Pick.** Every credential is an opaque random token whose hash sits in an own tenant-scoped table: web back office sessions, access tokens and rotating refresh tokens of the native apps, and device credentials. Device-signature refresh is built in-house. jsonwebtoken 12.x is used only where a standard asks for a JWT: the proof a device signs with its device key, and the assertion that authenticates the API to FCM. tower-sessions and axum-login are not used unless the team finds a feature that outweighs their risks.
- **Version.** jsonwebtoken 12.0.0 (2026-11-13, MSRV 1.88). Alternatives: tower-sessions 0.15.0 (2026-02-01), tower-sessions-sqlx-store 0.16.0 (2026-11-11, on sqlx ^0.9), axum-login 0.19.0 (2026-11-21).
- **Maturity.** jsonwebtoken is stable but had two breaking majors (11.0.0 and 12.0.0) in four months. 12.0.0 is the floor. The own token tables are not a versioned component. tower-sessions and axum-login are pre-1.0.
- **Why.** A revoked device gets 403 on its next call (`contract/conventions.md`, "Credentials and permissions"), so every request reads the credential row anyway. A signed JWT saves no lookup and adds signing keys to store and rotate (assessment). Own tables keep credentials inside tenant RLS, avoid two pre-1.0 crates whose cookie defaults and session-ID cycling are undocumented, and share storage and expiry logic across sessions and refresh tokens (assessment). jsonwebtoken 12.0.0 adds type-confusion fixes for `sub`, `iss` and `aud` on top of the 10.3.0 fix for `exp` and `nbf`, which matters for the two proofs it still verifies or signs.
- **Risk.** Every authenticated request costs one indexed read on the 1 vCPU database (assessment). Cookie flags (Secure, HttpOnly, SameSite), session-ID rotation on login and CSRF handling become the team's own code and need tests. Expired rows need a purge job. The crate is added with `default-features = false` and `features = ["rust_crypto"]`, and `use_pem` stays off (read from the 12.0.0 source, 2026-12-20).
- **Alternative.** Short-lived access JWTs signed with a `kid` and rotated keys, or tower-sessions 0.15.0 with the Postgres store and a hand-written extractor, or axum-login 0.19.0 on top of it.
- **Sources.** <https://crates.io/api/v1/crates/jsonwebtoken>, <https://github.com/Keats/jsonwebtoken/blob/master/CHANGELOG.md>, <https://crates.io/api/v1/crates/tower-sessions>, <https://docs.rs/tower-sessions/0.15.0/tower_sessions/>, <https://crates.io/api/v1/crates/tower-sessions-sqlx-store/0.16.0/dependencies>, <https://crates.io/api/v1/crates/axum-login>

### 5. Secrets

- **Pick.** Assessment, not researched: secrets (Postgres role passwords, the mail and FCM credentials, pgBackRest settings) live outside the repo and the binary, readable only by the service user, for example through systemd credentials (LoadCredential) on the VM or Azure Key Vault through the VM's managed identity. A written procedure covers a leaked secret. The API holds no token signing key, because its tokens are opaque (layer 4).
- **Version.** Not verified.
- **Maturity.** Not a versioned component.
- **Why.** No source checked here covers secrets storage.
- **Risk.** LoadCredential and Key Vault were not checked in any source. The systemd.exec page was read only in part.
- **Alternative.** An environment file with mode 600 owned by root (simplest, weakest).
- **Sources.** <https://www.freedesktop.org/software/systemd/man/latest/systemd.exec.html>

### 6. OpenAPI and client code

- **Pick.** utoipa plus utoipa-axum (OpenApiRouter and `routes!`), serving a JSON spec at `GET /openapi.json`. The web back office (React, in the repository `lumio-web`) builds a TypeScript client from it, and the Android apps build Kotlin code from it. The TypeScript tool was not researched. What the Kotlin side needs from the spec is in `research/client-needs.md`.
- **Version.** utoipa 6.0.0 (2026-09-22, MSRV 1.88), utoipa-axum 0.3.0 (2026-09-22, requires utoipa ^6.0.0 and axum ^0.8.4).
- **Maturity.** Stable, new major (three months old).
- **Why.** Handlers and spec live in one place, so the client apps stay in step. The spec is built at compile time, so there is almost no runtime memory cost (assessment).
- **Risk.** axum 0.8.9, utoipa 6.0.0 and utoipa-axum 0.3.0 must move together. Tutorials written for 5.x may not compile (YAML now uses yaml_serde, and expression ignore was removed). Nested-router behaviour is undocumented. Settled in the code: `openapi.json` declares OpenAPI 3.1.0.
- **Alternative.** aide (not checked).
- **Sources.** <https://crates.io/api/v1/crates/utoipa>, <https://raw.githubusercontent.com/juhaku/utoipa/master/utoipa/CHANGELOG.md>, <https://crates.io/api/v1/crates/utoipa-axum>, <https://docs.rs/utoipa-axum/latest/utoipa_axum/>

### 7. Database engine and version

- **Pick.** PostgreSQL 18, self-run on the same VM and tuned small, kept on the current minor.
- **Version.** PostgreSQL 18.7 (2026-11-12, supported until 2030-11-14).
- **Maturity.** Stable, seventh minor.
- **Why.** 19.0 is three weeks old with no minor release, and it ships 22 migration items. The pgBackRest release entries that were read list PG 19 support only up to 19beta4, rc1 and rc2, and none mention 19.0 final (page only partly read). 18 is supported to 2030.
- **Risk.** It shares 1 GB with the app. The docs give a 25% shared_buffers starting point only for a dedicated server, so real settings must be measured. 18.7 asks for REINDEX of some index types after updating, and for a new full backup if incremental backups are used. Choosing 18 means a later pg_upgrade or dump and restore to 19, so plan that window. pgBackRest's PG 18 support began as experimental in v2.55.0, and no entry read shows that label removed, so the support level in 2.60.1 is unconfirmed.
- **Alternative.** PostgreSQL 19.0 (2026-11-19, supported until 2031-11-19, JIT off by default, max_locks_per_transaction default 128).
- **Sources.** <https://www.postgresql.org/support/versioning/>, <https://www.postgresql.org/docs/release/18.7/>, <https://www.postgresql.org/docs/release/19.0/>, <https://www.postgresql.org/docs/19/runtime-config-resource.html>, <https://pgbackrest.org/release.html>

### 8. Database access layer

- **Pick.** SeaORM 2.0 on SQLx 0.9, with one small explicit sqlx PgPool. SeaORM is built from that pool with `SqlxPostgresConnector::from_sqlx_postgres_pool`. Raw SQL goes through the `*_raw` methods. Quantities are whole thousandths in a `bigint` and are read and written as decimal strings by a small parser in the API, so rust_decimal is not a dependency, and the amounts have no NUMERIC column. Settled by the session on 20 December 2026 (LUM-54). Costs are whole ten-thousandths of a rupiah in a `bigint`, read and written by the same parser, and the sums run in 128-bit integers. Settled by the session on 21 December 2026 (LUM-57). Money stays in integer columns or bounded NUMERIC.
- **Version.** sea-orm 2.0.4 (2026-09-27, MSRV 1.94.0), sqlx 0.9.1 (2026-11-18, MSRV 1.94.0), rust_decimal 1.43.0 (2026-09-02, not a dependency since LUM-54).
- **Maturity.** Stable. SeaORM 2.x has been stable since 2026-07-19. SQLx is 0.x.
- **Why.** The team already knows SeaORM. 2.0.4 sits on sqlx 0.9.x, so the job backend can share one sqlx major. SQLx 0.9.1 fixes a pool bug that could wedge maintenance in a CPU spin, which matters on 1 vCPU.
- **Risk.** Pool defaults are not documented, so set `max_connections`, `acquire_timeout` and `idle_timeout` by hand. Money stays in integer columns, so the NUMERIC decoding limit of Decimal does not apply to the catalogue amounts.
- **Alternative.** SQLx directly with `.sql` queries.
- **Sources.** <https://crates.io/api/v1/crates/sea-orm>, <https://docs.rs/crate/sea-orm/2.0.4/source/Cargo.toml>, <https://www.sea-ql.org/blog/2026-07-27-sea-orm-2.0/>, <https://docs.rs/sea-orm/2.0.4/sea_orm/struct.SqlxPostgresConnector.html>, <https://crates.io/api/v1/crates/sqlx>, <https://raw.githubusercontent.com/launchbadge/sqlx/main/CHANGELOG.md>, <https://docs.rs/sqlx/0.9.1/sqlx/postgres/types/index.html>, <https://crates.io/api/v1/crates/rust_decimal>

### 9. Migrations

- **Pick.** sqlx migrate: plain `.sql` files embedded with `sqlx::migrate!`, with sqlx-cli for authoring. Migrations run as a separate deploy step under an owner role, not from the API process with the app role (assessment). RLS policies, FORCE ROW LEVEL SECURITY and grants are written as reviewable SQL. Schema changes are expand first, contract later: a column is dropped only after the minimum supported client version and the 7-day offline window no longer need it (assessment).
- **Version.** sqlx and sqlx-cli 0.9.1.
- **Maturity.** Stable (0.x crate).
- **Why.** It adds no dependency beyond SQLx. Each migration runs in a transaction by default, under the Migrator lock. RLS-heavy schemas are easier to review as SQL than as Rust string literals.
- **Risk.** The `-- no-transaction` directive was read from main-branch source (not the 0.9.1 tag), and the up and down rules come from the sqlx-cli README, so both need a check against 0.9.1. SeaORM entities are not derived from these migrations automatically. Expand-only schema alone does not keep 7-day-old clients working: the server must also keep accepting old op versions (assessment). How an older binary behaves against a newer schema after a rollback is unchecked. Long DDL such as CREATE INDEX CONCURRENTLY needs a no-transaction migration and a test on 1 vCPU.
- **Alternative.** sea-orm-migration 2.0.4 (Rust migrations, pinned ~2.0.4 to sea-orm).
- **Sources.** <https://docs.rs/sqlx/0.9.1/sqlx/migrate/trait.MigrationSource.html>, <https://docs.rs/sqlx/0.9.1/sqlx/macro.migrate.html>, <https://docs.rs/sqlx/0.9.1/sqlx/migrate/struct.Migrator.html>, <https://raw.githubusercontent.com/launchbadge/sqlx/main/sqlx-core/src/migrate/source.rs>, <https://github.com/launchbadge/sqlx/blob/main/sqlx-cli/README.md>, <https://crates.io/api/v1/crates/sea-orm-migration>

### 10. Tenant isolation mechanics (row-level security, per-transaction settings, database roles, pooling)

- **Pick.** The app connects as a non-owner, non-BYPASSRLS role, with FORCE ROW LEVEL SECURITY on every tenant table. Named access paths (assessment):
  1. TenantTx for all tenant data: begin, then `SELECT set_config('app.tenant_id', $1, true)`, then all queries on that transaction handle.
  2. A narrow IdentityTx for lookups before a tenant is known (login by email, refresh, device enrolment), through SECURITY DEFINER functions or a separate role limited to those tables.
  3. An owner role used only by the deploy-time migration step.

  Each path is covered by the two-tenant CI test. No PgBouncer: the sqlx pool is capped and `max_connections` is lowered to match. One dedicated direct connection runs LISTEN for the SSE fan-out. NOTIFY carries only the tenant id, and each subscriber re-reads data through TenantTx. On a dropped LISTEN connection the service reconnects and sends a full refresh.
- **Version.** Not verified (practice, not a versioned component).
- **Maturity.** Not a versioned component.
- **Why.** PostgreSQL documents that `set_config` with `is_local = true` lasts only for the transaction, and that a plain SET persists on the session and leaks through a pool. PgBouncer adds little with a single app process, marks LISTEN and SET/RESET as "Never" in transaction pooling, and does not mention `set_config`.
- **Risk.** No SQLx or SeaORM page documents this pattern. A SeaORM DatabaseTransaction pins one connection for its whole life, which the test `tenant_tx_holds_one_connection_for_its_whole_life` in `tests/database.rs` shows. A two-tenant test on a shared pool stays mandatory. A plain SET or a query outside TenantTx leaks tenant context. The SSE fan-out bypasses RLS, so tenant filtering in application code needs its own cross-tenant test (assessment).
- **Alternative.** PgBouncer 1.26.1 in transaction mode (`set_config` behaviour there is unverified, and LISTEN needs a bypass connection).
- **Sources.** <https://www.postgresql.org/docs/19/functions-admin.html>, <https://www.postgresql.org/docs/19/sql-set.html>, <https://www.postgresql.org/docs/19/ddl-rowsecurity.html>, <https://www.pgbouncer.org/features.html>, <https://pgbouncer.org/config.html>, <https://docs.rs/sqlx/0.9.1/sqlx/pool/struct.PoolOptions.html>, <https://www.postgresql.org/docs/current/kernel-resources.html>

### 11. Background jobs and scheduling

- **Pick.** In-house periodic jobs inside the API process: one runner task that checks every minute for due jobs, each a repeatable sweep that selects its work in SQL (rollups, exports, session and refresh-token purges, personal-data retention purges, lapsed-tenant deletion, invoice issue, photo thumbnails, push sends). Each sweep runs with low concurrency on a share of 1 to 2 pooled connections and is safe to run twice. OS-level tasks (pgBackRest full and differential backups, restore drill, log cleanup) run from systemd timers (assessment, not checked). Every job is listed with an owner. Each run takes a PostgreSQL advisory lock named after the job, so two API processes never run one job at once. The first jobs are four hourly purges of expired credentials, registrations, invitations and enrolment codes. Settled by the session on 20 December 2026 (LUM-47). The push jobs of LUM-67 run on the same runner: the sender every minute and the silent-device check every 15 minutes, each holding no database transaction while it talks to FCM. The hourly purge job `purge_push` drops the tokens of ended sign-ins and the alerts a day old. Settled by the session on 21 December 2026 (LUM-67). The daily job `delete_lapsed_tenants` deletes the data of a tenant 12 months after `read_only` started, photo files first and then its rows in one transaction with a 10-minute statement timeout (`contract/billing.md`, "Data retention"). Settled by the session on 22 December 2026 (LUM-71).
- **Version.** Not a versioned component. No apalis.
- **Maturity.** Not a versioned component.
- **Why.** Every release 1 job is a repeatable periodic sweep, so per-job retries, heartbeats and orphan re-enqueue are not needed, and the next interval is the retry (assessment). It adds no crate, no hstore extension and no second schema to migrate and grant, and `.claude/rules/code-quality.md`, "Dependencies", asks for no dependency that is not needed. apalis shipped four releases in about seven weeks after 1.0, one with a breaking fix.
- **Risk.** A sweep that dies runs again only at the next interval, and one that overruns its interval must not overlap itself, so each sweep skips while it runs (assessment). During a deploy two API processes can overlap, so a sweep must be safe to run twice. A job that stops running is silent unless the alerting of layer 13 watches it. A job that needs a one-off delayed task, such as a retry with back-off, would need a queue table (assessment).
- **Alternative.** apalis 1.3.0 with apalis-postgres 1.2.0 and apalis-cron 1.3.0 (1.0.0 shipped on 2026-10-12, with heartbeats, orphan re-enqueue and cron, but the schema still changes and it needs hstore), a hand-written SELECT ... FOR UPDATE SKIP LOCKED job table, or graphile_worker 0.15.0 (pre-1.0, cron built in).
- **Sources.** <https://crates.io/api/v1/crates/apalis>, <https://github.com/apalis-dev/apalis/releases>, <https://crates.io/api/v1/crates/apalis-postgres>, <https://docs.rs/apalis-postgres/1.2.0/apalis_postgres/>, <https://raw.githubusercontent.com/apalis-dev/apalis-postgres/main/migrations/20260826101335_metadata_hstore.sql>, <https://raw.githubusercontent.com/apalis-dev/apalis-postgres/main/CHANGELOG.md>, <https://crates.io/api/v1/crates/apalis-cron>, <https://www.postgresql.org/docs/current/sql-select.html>

### 12. Password hashing

- **Pick.** Argon2id through the RustCrypto argon2 crate, PHC strings, a semaphore of 2 concurrent hashes (up to 4 if measured safe), rate limiting before hashing, and a dummy hash for unknown emails. The parameter row is chosen by a sustained benchmark on the VM, judged on CPU time as well as RAM, between 12 MiB t=3, 9 MiB t=4 and 19 MiB t=2.
- **Version.** argon2 0.6.0 (2026-08-27, MSRV 1.85), password-hash 0.6.1 (0.6.0 is yanked).
- **Maturity.** Stable (0.x crates).
- **Why.** OWASP lists the 46, 19, 12, 9 and 7 MiB rows as an equal level of defence that trades CPU against RAM. None of them is stronger than the others, and 19 MiB is not required on a 1 GB host. Memory per in-flight hash equals m, so lower rows save RAM.
- **Risk.** Lower memory means more passes, so more CPU per hash on the single vCPU, where autovacuum, backups and ingest also run. If the VM is a burstable series, a benchmark taken while credits are banked overstates speed (assessment, the series was not checked). OWASP still names 19 MiB t=2 as the headline minimum. 0.6.0 renamed the `simple` feature to `password-hash` and removed `std`.
- **Alternative.** 19 MiB t=2 with a cap of 2.
- **Sources.** <https://crates.io/api/v1/crates/argon2>, <https://github.com/RustCrypto/password-hashes/blob/master/argon2/CHANGELOG.md>, <https://crates.io/api/v1/crates/password-hash>, <https://cheatsheetseries.owasp.org/cheatsheets/Password_Storage_Cheat_Sheet.html>

### 13. Observability, alerting and log retention

- **Pick.** tracing with tracing-subscriber writing newline-delimited JSON to stdout and journald, with a journald size cap and retention period, Postgres log rotation, and personal fields (emails, IPs, device ids) redacted or hashed. No OpenTelemetry Collector on the VM. OTLP export straight from the app is optional, behind a config switch, with sampled traces and a small batch queue, and only once a receiving backend is chosen. Alerting, settled by the session on 19 December 2026: Better Stack Uptime. One HTTP monitor on `GET /api/health/ready` runs from outside the VM, and heartbeats cover the backup and the periodic jobs of layer 11. The log-based alerts (the named domain events: quarantined sales, unsynced-sale age, auth lockouts, device clock skew, and the disk, memory, swap and WAL-archive-failure checks) come from a systemd timer on the VM that reads the journal and reports to a heartbeat, so no log line leaves the VM. Alerts go by email. A phone call is the owner's choice at launch. Error data stays in the JSON logs. Sentry's ErrorLayer waits for a data-residency check (`contract/questions.md`, row 11).
- **Version.** tracing 0.1.44, tracing-subscriber 0.3.23, opentelemetry, opentelemetry_sdk and opentelemetry-otlp 0.33.1 (2026-10-09), tracing-opentelemetry 0.34.0 (2026-09-23), sentry 0.49.6 (2026-11-16, MSRV 1.89). Better Stack Uptime, free plan (checked 19 December 2026).
- **Maturity.** tracing is stable 0.1. OpenTelemetry Rust is 0.x, with traces Beta and metrics and logs Stable. sentry is 0.x.
- **Why.** JSON logs to journald add no process. The OpenTelemetry docs list "no additional moving parts" for the no-collector setup. The Collector has no documented footprint and its docs example uses limit_mib 4000. Nothing on the VM can report that the VM itself is down, so one check must live outside it (assessment). The free plan of Better Stack has 10 monitors and heartbeats and alerts by Slack and email. Phone call and SMS alerts need the paid Responder licence.
- **Risk.** No log store or OTLP backend is chosen yet. The monitor, the heartbeats and the timer are not built, so alerts stay a launch blocker. The free plan's limit holds the one monitor, the backup heartbeat, the journal timer heartbeat and seven more, so the periodic jobs must share heartbeats when there are more than seven (assessment). Where Better Stack keeps its data was not checked. The monitor and the heartbeats carry no personal data (assessment). The OpenTelemetry crates and tracing-opentelemetry must be upgraded as a set, and the 0.34 and 0.33 pairing is unverified. The export batch queue lives in the API process with undocumented memory. sentry's tracing layer API changed in 0.49.4. Logs share a small disk with data, WAL and the pgBackRest spool.
- **Alternative.** OpenTelemetry Collector v0.166.0 with memory_limiter (a separate Go process).
- **Sources.** <https://crates.io/api/v1/crates/tracing>, <https://docs.rs/tracing-subscriber/0.3.23/tracing_subscriber/fmt/index.html>, <https://github.com/open-telemetry/opentelemetry-rust>, <https://opentelemetry.io/docs/languages/rust/>, <https://opentelemetry.io/docs/collector/deploy/other/no-collector/>, <https://opentelemetry.io/docs/collector/configuration/>, <https://crates.io/api/v1/crates/tracing-opentelemetry>, <https://github.com/getsentry/sentry-rust/blob/master/CHANGELOG.md>, <https://betterstack.com/pricing> (checked 19 December 2026)

### 14. Testing

- **Pick.** CI only, never on the VM: testcontainers with the Postgres module for the RLS checks (two tenants, every access path, and the SSE fan-out), proptest state machines for sync, first built in LUM-49 as a hand-written model over a generated list of actions, with no state-machine crate, turmoil only after a spike, and cargo-deny for advisories, licences and sources (prebuilt binary). The load test of `examples/push_backlog` (LUM-61) is not one of these: it is run by hand on a dev PC and on the VM (LUM-72) and never in CI.
- **Version.** testcontainers 0.28.0, testcontainers-modules 0.15.0, proptest 1.12.0 (a dev-dependency with default features off and `std` on, so it pulls neither the fork runner nor the temp-file crate; settled by the session on 20 December 2026, LUM-49), turmoil 0.7.2, cargo-deny 0.22.3, cargo-audit 0.23.0.
- **Maturity.** proptest is stable 1.x. testcontainers, turmoil and cargo-deny are 0.x.
- **Why.** The isolation tests need a real Postgres. proptest is a mature 1.x line. cargo-deny covers cargo-audit's advisory check plus licences, bans and sources.
- **Risk.** testcontainers needs Docker. Compatibility between modules 0.15.0 and core 0.28.0 is unchecked. turmoil 0.7.2 simulates its own network, so real sqlx and Postgres connections are probably outside it (assessment, needs the spike). axum appears only in an example. Panic forwarding points to tokio unstable features (assessment). cargo-deny's MSRV is reported as both 1.95.0 and 1.88.0.
- **Alternative.** A CI service container for Postgres. Plain tokio fault injection instead of turmoil.
- **Sources.** <https://crates.io/api/v1/crates/testcontainers>, <https://crates.io/api/v1/crates/testcontainers-modules>, <https://crates.io/api/v1/crates/proptest>, <https://docs.rs/turmoil/0.7.2/turmoil/>, <https://crates.io/api/v1/crates/cargo-deny>, <https://crates.io/api/v1/crates/cargo-audit>

### 15. Build, deployment and process supervision

- **Pick.** The binary is built in CI, never on the VM (assessment: compiling this crate set on 1 vCPU and 1 GB is unrealistic). Deploy copies a versioned binary, keeps the previous one, runs migrations as a separate step, then restarts and runs a smoke test (assessment). systemd units, no Docker. The API runs with MemoryHigh (throttle), a generous MemoryMax, and hardening (NoNewPrivileges, ProtectSystem). PostgreSQL follows its documented OOM pattern: the postmaster at oom_score_adj -1000 set by a root-owned startup script, and children reset through PG_OOM_ADJUST_FILE and PG_OOM_ADJUST_VALUE. A modest swap file sits on the Azure temporary disk, created by cloud-init on each boot, if the VM size has one. Hosting, settled by the session on 19 December 2026: the VM runs in Azure Indonesia Central (Jakarta). If no size with 1 vCPU and 1 GB RAM is sold there, it falls back to Southeast Asia (Singapore). One storage account holds two containers: `backups` for pgBackRest (layer 17) and `photos` for item photos. Item photos (LUM-55, settled by the session on 20 December 2026): the `photos` container lets anyone read a blob whose name they know, and the API writes with a container SAS (`sr=c`, permissions `racwd`, no start and a long expiry that the owner renews) in `LUMIO_PHOTO_CONTAINER_SAS`, sent only in the API's own requests. Assessment: public read is a container setting that the storage account must allow, so keeping `photos` in its own storage account leaves the `backups` container out of that setting, and the SAS then cannot reach the backups either. The API refuses an account SAS at start. The thumbnails are made in the API process by the `image` crate (0.25.10, features `jpeg`, `png` and `webp` only), decoded one photo at a time on the blocking pool with the limits in `docs/contract/catalogue.md`, "Item photos". Push alerts to the owner app go through FCM HTTP v1 (`https://fcm.googleapis.com`, `projects/<project_id>/messages:send`) with the reqwest client of the mail and photo code and no Firebase crate. The service-account JSON file named by `LUMIO_FCM_SERVICE_ACCOUNT_FILE` holds the key. At startup the API reads it, checks the fields, unwraps the PKCS#8 key to the PKCS#1 form that jsonwebtoken takes (by hand, with no crate added) and signs one test assertion, so a bad file stops startup without quoting the file. An RS256 assertion is exchanged at the `token_uri` of the file for an access token that is cached in memory and renewed five minutes before it ends. In production `token_uri` must be exactly `https://oauth2.googleapis.com/token`, so a wrong host in the file cannot collect an assertion. Without the file push is off and startup logs a warning. The key, the access token, the assertion and the device tokens are never logged. The FCM residency check follows the region above (assessment: FCM stores nothing about the message beyond delivery, but the registration token is personal data and goes to Google). Settled by the session on 21 December 2026 (LUM-67).
- **Version.** Not verified (the distro's systemd version, current docs show systemd 262).
- **Maturity.** Stable.
- **Why.** systemd gives the same cgroup memory controls as containers without a resident daemon whose size is undocumented. MemoryHigh throttles instead of killing. Indonesia Central has been generally available since 15 April 2025 with three availability zones and keeps data in the country. Microsoft's pages did not confirm that a size with 1 vCPU and 1 GB RAM, such as a B-series size, is sold there, so the runbook checks `az vm list-skus --location indonesiacentral` first and runs the same check for `southeastasia` before it falls back.
- **Risk.** Applying -1000 through the unit's OOMScoreAdjust option is untested: every forked backend may inherit it and become unkillable unless the child reset is set, so check `/proc/<pid>/oom_score_adj` of a backend. The app and Postgres backends can still be killed. Too low a MemoryMax turns a spike into an OOM kill and restart of the API. Strict overcommit (`vm.overcommit_memory=2`) on 1 GB with little swap can make allocations fail early, so test it before adopting. Whether the VM size has a temporary disk is unknown. Microsoft advises against swap on the OS or data disks. Rollback after a migration may fail the Migrator check (not checked). Southeast Asia is outside Indonesia, so the transfer rules of `research/data-protection.md` apply if the fallback is used (assessment). A fallback is recorded in this layer in the same pull request, so the owner sees that data is kept outside Indonesia and can overturn it.
- **Alternative.** Docker Engine 29.10.1 with `--memory` limits.
- **Sources.** <https://www.freedesktop.org/software/systemd/man/latest/systemd.resource-control.html>, <https://www.freedesktop.org/software/systemd/man/latest/systemd.exec.html>, <https://www.postgresql.org/docs/current/kernel-resources.html>, <https://www.kernel.org/doc/html/latest/admin-guide/sysctl/vm.html>, <https://learn.microsoft.com/en-gb/troubleshoot/azure/virtual-machines/linux/create-swap-file-linux-vm>, <https://learn.microsoft.com/en-us/azure/virtual-machines/managed-disks-overview>, <https://docs.docker.com/engine/containers/resource_constraints/>, <https://news.microsoft.com/id-id/2025/04/15/general-availability-of-indonesia-central-cloud-region/>, <https://news.microsoft.com/id-id/2025/05/27/microsoft-opens-indonesia-central/> (both checked 19 December 2026)

### 16. TLS and reverse proxy

- **Pick.** Caddy in front of axum, with automatic ACME certificates and HTTP-to-HTTPS redirect. Caddy sets the forwarded client-IP header that the rate limiter trusts. The request timeout must not cut SSE streams.
- **Version.** Caddy v2.11.9 (05 Nov, year inferred as 2026 from asset timestamps).
- **Maturity.** Stable.
- **Why.** ACME is built in and the config is short. nginx needs the separate nginx-acme dynamic module (0.x), whose README contradicts nginx.org on challenge types.
- **Risk.** Resident memory is undocumented, so measure it. Ports 80 and 443 must be open in the Azure network rules, and Caddy needs a persistent writable home directory for certificates.
- **Alternative.** nginx 1.30.9 (stable) with ngx_http_acme_module (nginx-acme v0.4.2), or with Certbot.
- **Sources.** <https://github.com/caddyserver/caddy/releases>, <https://caddyserver.com/docs/automatic-https>, <https://nginx.org/>, <https://nginx.org/en/docs/http/ngx_http_acme_module.html>, <https://github.com/nginx/nginx-acme/blob/main/README.md>

### 17. Backups and restore

- **Pick.** pgBackRest to Azure Blob (off the VM, the `backups` container of layer 15) with managed-identity auth, repository encryption, process-max 1, archive-async with a bounded local spool and an alert when it grows, and continuous WAL archiving for point-in-time recovery. Targets, settled by the session on 19 December 2026: RPO 5 minutes, RTO 4 hours, a weekly full and a daily differential backup from systemd timers with 4 fulls kept, and a monthly restore drill off the production VM. Assessment: the drill checks row counts per tenant. The window N in which a device can re-push acknowledged ops (rule 8 of the sync checklist in `research/sync.md`) is at least the backup interval plus detection time plus the 7-day offline window (assessment), and is set to 14 days (`contract/questions.md`, row 12). The per-tenant COPY export job stays for single-tenant recovery.
- **Version.** pgBackRest v2.60.1 (2026-11-16).
- **Maturity.** Stable.
- **Why.** It documents Azure Blob, managed identity (since v2.58.0), point-in-time recovery, process-max and async archiving. v2.60.1 fixes a bug where each process could retain up to 64 MiB.
- **Risk.** Losing the VM loses everything since the last archived WAL. Nobody measured the RPO or the RTO on this VM: the first restore drill times the RTO, and the RPO holds only if WAL is archived at least that often, so PostgreSQL runs with `archive_timeout = 300` (assessment). Server-only data (identity, refunds, catalogue, subscriptions, audit) has no device copy, so device re-push cannot rebuild it (assessment). An unreachable Blob container with async archiving fills the spool and then the disk (assessment). A restore drill does not fit next to production on the same 1 GB VM (assessment). The Azure container must exist and must not have hierarchical namespace enabled. Single-tenant restore from the pooled cluster is not documented. The PG 18 support level in 2.60.1 is unconfirmed (experimental since 2.55.0). A backup run competes with Postgres for the single vCPU, so schedule it off-peak.
- **Alternative.** WAL-G v3.0.10 (16 upload streams by default, and its Azure buffer defaults contradict each other, so it must be tuned down by hand).
- **Sources.** <https://pgbackrest.org/release.html>, <https://pgbackrest.org/>, <https://pgbackrest.org/configuration.html>, <https://pgbackrest.org/user-guide.html>, <https://github.com/wal-g/wal-g/releases>, <https://github.com/wal-g/wal-g/blob/master/docs/STORAGES.md>

### 18. Outbound HTTP and email

- **Pick.** reqwest 0.13 with default features off, `json` and `rustls-no-provider`, plus a direct `rustls` (default features off, `ring`, `std`, `tls12`) whose ring provider `MailTransport::resend` installs for the process before it builds the client. Both crates are approved (`CLAUDE.md`, "Decided on 19 December 2026"). `rustls-no-provider` pulls `rustls-platform-verifier`, which reads the roots from the OS store. HTTP/1.1 only. It sends the sign-up code and the reset link through Resend's `POST /emails` (LUM-14). 10 s timeout, no redirects, no proxy, no retries.
- **Version.** reqwest 0.13.5 (2026-09-08), rustls 0.23.48, ring 0.17.14, rustls-platform-verifier 0.7.1 (`Cargo.toml`, `Cargo.lock`).
- **Maturity.** Stable. The 0.12 line has had no release since 2025-12-22, and 0.13.5 is current.
- **Why.** In 0.13 the `rustls` feature builds aws-lc-rs (C and assembly), and the ring path needs a direct `rustls` dependency, which `CLAUDE.md` approves.
- **Risk.** The VM must keep `ca-certificates` installed. With an empty root store the client build fails, so the API refuses to start instead of failing every send. rustls 0.23.48 deprecates its ring provider because ring has no post-quantum key exchange, so one `#[expect(deprecated)]` is needed until a provider without a C build replaces it (assessment). A client built without an installed provider panics. Duplicate tower-http (0.6 from reqwest, 0.7 direct), base64 and windows-link. `cargo deny` needs a licence exception for webpki-root-certs, which only wasm32 builds.
- **Alternative.** Take 0.13's default `rustls` with aws-lc-rs (a C build and more licences in `deny.toml`).
- **Sources.** <https://crates.io/crates/reqwest/versions>, <https://docs.rs/crate/reqwest/0.13.5/features>, <https://docs.rs/rustls/0.23.48/rustls/crypto/struct.CryptoProvider.html>, <https://resend.com/docs/api-reference/rate-limit> (checked 19 December 2026).

## Memory budget on the 1 GB VM

| Item | Estimate | Basis |
|---|---|---|
| Linux kernel, systemd, journald, sshd, Azure guest agent | about 150 MiB | Assessment: typical idle footprint of a minimal Ubuntu-class VM. Not measured on this VM. Usable RAM below 1024 MiB was not checked. |
| PostgreSQL shared_buffers | 128 MiB | Assessment: the docs give 25% (256 MiB) only for a dedicated server with 1 GB or more (<https://www.postgresql.org/docs/19/runtime-config-resource.html>). This host is shared, so about half. |
| PostgreSQL background processes (checkpointer, WAL writer, background writer, autovacuum launcher, archiver) and wal_buffers | about 20 to 40 MiB | Assessment: no source gives these figures. Must be measured. |
| PostgreSQL backends. Connection arithmetic: one shared sqlx pool of about 6 for the API, SeaORM and the periodic jobs, 1 LISTEN, 1 deploy-time migration, 1 to 2 for pgBackRest, 3 superuser reserve. That is about 12 to 13, so max_connections is about 20. work_mem stays at the 4 MB default. | about 80 to 120 MiB under load | Assessment: per-backend overhead plus work_mem per sort or hash. The docs warn that total use can be many times work_mem (<https://www.postgresql.org/docs/19/runtime-config-resource.html>). |
| Autovacuum and maintenance (maintenance_work_mem lowered to about 32 MiB, autovacuum_max_workers 1 to 2) | up to about 64 MiB peak | <https://www.postgresql.org/docs/current/runtime-config-resource.html> (autovacuum can use maintenance_work_mem times autovacuum_max_workers, and the default is 64 MB each) |
| Rollup and per-tenant COPY export jobs (extra work_mem allocations while running) | about 20 to 40 MiB while running | Assessment: several work_mem allocations per query. Not measured. |
| axum API process baseline (tokio with one worker, sqlx pool, periodic jobs, rate limiter key map, capped SSE streams, OTLP batch queue if on) | about 60 MiB at rest, up to about 185 MiB while two pushes of 1 MiB are parsed, plus up to 8 MiB of waiting push bodies | Measured on a dev PC, layer 3, Measured, largest cases: 183 MiB peak. Not measured on the VM (LUM-72). |
| Argon2id hashes in flight (semaphore of 2) | 24 MiB at 12 MiB t=3, 18 MiB at 9 MiB t=4 (76 MiB if 4 hashes at 19 MiB) | <https://cheatsheetseries.owasp.org/cheatsheets/Password_Storage_Cheat_Sheet.html> (m is the memory per hash) |
| Blocking-pool thread stacks | a few MiB with a low max_blocking_threads | <https://docs.rs/tokio/latest/tokio/runtime/struct.Builder.html> (2 MiB default stack, up to 512 threads by default) |
| Caddy reverse proxy | about 30 to 50 MiB | Assessment: a Go binary. Caddy publishes no footprint, so it must be measured. |
| pgBackRest: async archive-push runs continuously, plus scheduled backups (process-max 1) | about 30 to 70 MiB while running | Assessment: no source gives pgBackRest resident memory at process-max 1, so it must be measured. The release page (<https://pgbackrest.org/release.html>) only documents a fixed bug where each process could retain up to 64 MiB. |
| OS page cache for Postgres data files | whatever is left, about 230 to 420 MiB | Assessment: Postgres relies on the OS cache in addition to shared_buffers. It shrinks first under pressure. |
| Swap file on the Azure temporary disk (if the VM size has one) | about 1 to 2 GiB of disk, not RAM | <https://learn.microsoft.com/en-gb/troubleshoot/azure/virtual-machines/linux/create-swap-file-linux-vm> |

All figures are estimates except the API process row, which LUM-61 measured on a dev PC. Summing every fixed item and every peak gives about
600 to 880 MiB, which is a worst case where autovacuum, a backup, an export or rollup job and a
login burst all coincide. In that case the page cache shrinks to about 230 MiB. The steady state
is lower because those peaks rarely overlap. The lines that can actually overflow are the
unbounded ones: work_mem multiples in report or rollup queries, an uncapped rate limiter key map,
uncapped SSE streams, and uncapped Argon2 hashes. Under pressure, page cache goes first, then
swap, then the OOM killer, which can take the API, Caddy or a Postgres backend (the postmaster is
protected by the documented oom_score_adj pattern), or MemoryMax restarts the API. CPU likely
saturates before RAM does, because Argon2, backups, ingest and autovacuum share one vCPU
(assessment). Measure free memory and peaks on the real VM before launch.

## Unknowns

- Measured RAM of PostgreSQL 18, the axum process, Caddy and pgBackRest on this VM, and how much of the 1 GB is usable after the guest OS. Every budget figure is an estimate.
- The Azure VM series, whether it is a burstable size with CPU credits, and whether it has a temporary disk for swap. The owner decision states only 1 vCPU and 1 GB RAM.
- Whether Azure Indonesia Central sells a size with 1 vCPU and 1 GB RAM (layer 15).
- Argon2id timing for 12 MiB t=3, 9 MiB t=4 and 19 MiB t=2 on the VM under sustained load, and the DEFAULT_M_COST of argon2 0.6.0.
- Whether `set_config(..., true)` behaves correctly behind PgBouncer transaction mode (only matters if a pooler is added).
- Memory per open SSE stream, axum's default keep-alive interval and slow-client backpressure.
- Memory per key of the in-house rate limiter at its key cap.
- The pgBackRest 2.60.1 support level for PostgreSQL 18 (experimental since 2.55.0, no later entry read), support for 19.0 final, and whether any tool can restore one tenant from the pooled cluster.
- The correct tracing-opentelemetry pairing for opentelemetry 0.33.x, and the OTel BatchConfig defaults.
- Whether testcontainers-modules 0.15.0 works with testcontainers 0.28.0.
- Whether any crate in the stack requires tokio 1.54 rather than the 1.53 LTS line.
- Which TypeScript tool builds a client from utoipa 6's OpenAPI output (not researched).
- Whether a Kotlin tool handles the real spec.
- Where secrets live: systemd LoadCredential and Azure Key Vault were not checked.
- Which log store to use, if any, and where Better Stack keeps its data.
- How an older binary behaves against a newer schema at the sqlx Migrator check, which decides whether rollback works.
- Whether the `-- no-transaction` directive and the up and down rules behave the same in the sqlx 0.9.1 tag as on main.
- Which data is server-only and has no device copy, as a confirmed list.
- Whether the RPO and the RTO of layer 17 hold on this VM. The first restore drill shows it.
- Why tokio 1.54.0 was yanked.
