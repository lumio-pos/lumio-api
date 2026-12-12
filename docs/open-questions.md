# Open questions

Every point that is not decided yet, grouped by who decides it. Each item has its options, a
recommendation and what waits on it. A recommendation marked "assessment" is a judgement, not a
sourced fact. Nobody builds on an owner question until it is answered. When a question is
decided, the same pull request removes it here and records the decision where it belongs.

Q numbers refer to the owner's numbered list of 24 product questions, answered on 10 December
2026, with further answers on 11 December 2026. Most are decided. Still open and relevant to the
API: Q19, Q23 and Q24. Q3b and Q11 are open but no API work waits on them. Owner items without a
Q number came up later, while the release scope was being drafted. Each has a permanent id O1,
O2 and so on. Team items have a number. Ids are never reused
or renumbered, and a new item takes the next free one.

The owner confirmed the release split on 11 December 2026: which features go into release 1,
phase 2 and phase 3. `research/client-needs.md` lists them. What each release 1 feature does in
its first version is decided only where an owner decision covers it. The rest stays a proposal,
which O1 and the feature details O3 to O6 cover.

## The owner decides

### O1. First slice of each release 1 feature

- **Question.** What does each release 1 feature do in its first version? The owner confirmed on 11 December 2026 which features go into release 1. Their first slices are decided only where an owner decision covers them: till close, the queue number and the order ticket, shifts, staff PINs, role templates, the retail scope, sync, and recipes mixed per order. Every other first slice stays as the proposal wrote it until the owner or the team reviews it. The details that touch the API are O3 to O6 below.
- **Options.** A) Review each first slice before the milestone that builds it. B) Review them all at once now.
- **Recommendation.** Assessment: A. The API is built one milestone at a time, so each review can come before its milestone and use what the earlier milestones showed.
- **What waits on it.** The endpoints of each release 1 milestone beyond what the decisions cover, and every need in `research/client-needs.md` marked "First slice is a proposal".

### Q19. Supervisor approvals

- **Question.** Which actions need a supervisor by default, and which approvals must work offline? The role templates are decided (see `research/identity-and-auth.md`). Both points here wait for the owner's interview with the head bar of a cafe, which has 20 prepared questions.
- **Options.** For the default list: A) set it from the interview, or B) ship a short generic list now (discounts above the role's ceiling, the employee discount, cash pay-outs, and a shift close with a cash difference) and tune it after the interview. For offline approvals: A) every approval the till can ask for works offline with the supervisor's PIN on that till, or B) only approvals on the selling path work offline, and the rest wait for the connection. Refunds are online-only either way (Q13).
- **Recommendation.** Assessment: run the interview before the roles milestone. If it comes later, B for the list, so release 1 has working defaults. A for offline approvals, because a till sells offline for up to 7 days and an approval that needs the network would block a sale or a shift close.
- **What waits on it.** The default permissions in each template, which approval types the role snapshot carries to devices, blind close and variance approval, discount limits and refund approval. The template tables, the permission vocabulary and the approval records do not wait on it (assessment).

### Q23. What to port from the existing app

- **Question.** Which parts of the earlier desktop point of sale, an existing product and not the new `lumio-desktop` cashier, does the team port into Lumio? This has not been asked yet.
- **Options.** None recorded yet.
- **Recommendation.** Assessment: ask before any code is ported. `stack.md` (layers 1 and 8) already notes that ported code needs an upgrade pass, because that app may embed an older axum and SeaORM. The app's axum version is not known.
- **What waits on it.** Any code ported from the earlier desktop point of sale (`stack.md`, layers 1 and 8). No milestone ports code today (assessment).

### Q24. Launch date, team and support

- **Question.** Q24 also covers the launch date, the team and support. These parts have not been asked yet. Its first-integration part was answered on 11 December 2026.
- **Options.** None recorded yet.
- **Recommendation.** Assessment: ask them before the launch checklist is written.
- **What waits on it.** The launch checklist and the support process, which includes how customer service switches add-ons on for a tenant. No endpoint of release 1 waits on it (assessment).

### O2. Price of the add-ons

- **Question.** Does switching on the payment gateway or digital receipts cost extra? The owner decided on 11 December 2026 that Lumio customer service switches them on for a tenant that asks, and did not say whether that costs extra. Until it is answered, Q5 (one plan, everything included) stands.
- **Options.** A) Included in the one plan, so Q5 stays as decided. B) Sold separately, which reopens Q5 and needs an entitlement per tenant next to the switch.
- **Recommendation.** Price is the owner's call. Assessment: the API needs the per-tenant switch either way, and an entitlement model only under B.
- **What waits on it.** Whether the API needs an entitlement model besides the per-tenant switch. Both features are phase 2, so nothing in release 1 waits on it.

### Feature details in the proposal that touch the API

Each of these has no recorded answer. The recommendations are the proposal's own and are assessments.

- **O3. Staff in several outlets, and where the PBJT rate lives.** Options: one outlet per staff member at launch, or several. PBJT rate per tenant or per outlet. Recommendation: staff assigned to outlets through outlet-scoped memberships, and the PBJT rate entered per outlet, because outlets in different regions can have different rates. Waits: membership scope and the tax settings table.
- **O4. Drink size.** Options: a modifier, or a separate variant item. No recommendation in the proposal. Waits: the catalogue model for F&B and how stock and price snapshots are stored on the sale line.
- **O5. Promotions at launch.** Options: manual line and cart discounts only, or also named preset discounts. Recommendation: both, with a ceiling per role and supervisor override above it, and the full promotions engine in phase 2. Which promos the first cafes run today is a head bar interview question. Waits: the discount tables and the sale line snapshot.
- **O6. Employee discount rules.** Options: which staff, how much, how often, who approves. Recommendation: a preset discount applied with the staff member picked from the staff list and the usual permission or supervisor PIN, with free staff meals logged as waste with a staff-meal reason. Waits: discount records that name a beneficiary and an approver.

### Details in decided answers that the owner has not confirmed

- **Q4b. Lapse timings.** The owner decided a grace period, then read-only (selling blocked, reports and export stay). The 7-day grace and 12-month data retention were in the option text and are not separately confirmed. Options: confirm, or set other values. Recommendation: confirm before the billing state machine and the lapsed-tenant deletion job are built (assessment). Waits: subscription state timings and the retention purge job.
- **Q21. PBJT and cash rounding.** The owner decided that the tenant enters its own PBJT rate and that there is no default cash rounding, and added the note "samar" (not yet confirmed). Options: confirm, or change. Recommendation: confirm, together with the per-outlet PBJT question (O3) (assessment). Waits: tax and rounding settings and the bill calculation order.
- **Q18a. Security test.** The external security test before launch was in the option text for the identity decision and is not separately confirmed. Options: an external test before the paid launch, or none. Recommendation: assessment, confirm it, because identity is built in-house. Waits: the launch checklist, not the code.
- **O7. Open shift when selling is blocked.** No answer says what happens to an open shift when the subscription lapses to read-only or a device reaches the 7-day lock. Options: the shift can still be closed and reports printed, or the shift stays open until the block lifts. Recommendation: assessment, allow closing and reports. Waits: which ops a blocked device may still push.

### O8. How client developers get the API contract

- **Question.** How do the developers of the other Lumio repositories get `openapi.json`? The Android developer has access to the Android repository only, and the web developer to the web repository only. The desktop cashier is built in its own repository. Until this is answered, a GitHub Release of the API carries no files.
- **Options.** A) Read access to this repository, with a copy of `openapi.json` committed in each client repository and refreshed by a script. B) Attach `openapi.json` to every API GitHub Release. C) Copy the file into each client repository by hand. D) Fetch `GET /openapi.json` from a running API, local or on a test server. E) The owner sends each new version of the file.
- **Recommendation.** Assessment: A now, because it always shows the current develop contract while the API is built. Add B from the first API release, so each client version can name the contract version it targets. A committed copy in each client repository lets builds and CI run without an API. The same question is `lumio-web` O6, `lumio-android` O6 and `lumio-desktop` O17, and the owner decides them together.
- **What waits on it.** The content of API GitHub Releases, and how the Android, web and desktop client code is kept in step with the spec.

### O9. Stacked milestones

- **Question.** May work on the next milestone start on top of a milestone whose pull request is not merged yet?
- **Options.** A) No: each milestone starts from `develop` after the owner merges the previous one. B) Yes: the pull request targets the parent branch, and after the parent's squash merge the child is moved with `git rebase --onto origin/develop <old parent tip>` and its base is changed to `develop`.
- **Recommendation.** Assessment: A while one milestone at a time is enough. Choose B only if waiting for merges slows the build, since it adds steps to the pull request routine and to `CONTRIBUTING.md`.
- **What waits on it.** When the milestone after tenant isolation can start.

### O10. Azure region of the VM

- **Question.** In which Azure region do the production VM and its backup storage run? `research/data-protection.md` lists Azure Indonesia Central (Jakarta), and no source requires it. Which region the owner's VM uses is not recorded.
- **Options.** A) Indonesia Central, so sales and account data stay in Indonesia. B) Another Azure region, which means data is stored abroad and the transfer rules in `research/data-protection.md` apply.
- **Recommendation.** Assessment: if the VM already exists, record the region it uses, because the question is then a fact and not a choice. If it can still be chosen, A, because it avoids the unsettled transfer rules.
- **What waits on it.** The data residency statement, the region of the backup storage and of photo storage (team choice 25), and whether outside services need a transfer check. No code waits on it (assessment).

## The team decides

These are the choices inside the fixed stack, plus one detail of the staff PIN decision that the
owner left to the team (16), and the contract and delivery points that the clients raised (17 to
28). The owner has not confirmed them one by one. Until that happens, each recommendation is the
working default for the build. Items 17 to 28 took their working default on 12 and 13 December 2026. Each one names what is still open inside it, and nobody builds on an open part until it is settled. The first two milestones (service skeleton and
tenant isolation) already build on four of them: the PostgreSQL version, the tokio line, where
migrations run, and no pooler. The others are not built yet. Reasons marked "assessment" are
judgements. The sources are in `stack.md`.

### 1. PostgreSQL major version

- **Options.** 18.7 (supported to 2030-11-14, seven minors of fixes) or 19.0 (supported to 2031-11-19, three weeks old, 22 migration items).
- **Working default.** 18.7, with an upgrade window to 19 planned.
- **Reason.** 19.0 has had no minor release, and the pgBackRest entries read cover PG 19 only up to rc builds. Against 18: a later pg_upgrade to 19 is a cost of this choice, and pgBackRest's PG 18 support level is itself unconfirmed.
- **In the code.** Built on. Tests run against PostgreSQL 18.7 containers.
- **What waits on it.** The upgrade plan and the backup tool's support level.

### 2. tokio version line

- **Options.** LTS 1.53.x (supported until September 2027) or the current 1.54.1.
- **Working default.** LTS 1.53.x, unless a dependency requires 1.54.
- **Reason.** Assessment: a longer patch window suits a small team. The lower MSRV does not matter, because SeaORM and SQLx already need Rust 1.94. Nobody checked whether any crate here requires tokio 1.54.
- **In the code.** Built on. `Cargo.toml` pins tokio to `~1.53.3`.
- **What waits on it.** Every dependency upgrade that might need tokio 1.54.

### 3. Back-office web sessions

- **Options.** An own tenant-scoped opaque-token session table, tower-sessions 0.15.0 with a hand-written extractor, or axum-login 0.19.0 on tower-sessions.
- **Working default.** An own opaque-token table that shares storage and expiry jobs with refresh tokens.
- **Reason.** Assessment: tower-sessions brings two pre-1.0 crates, a session table outside RLS, undocumented cookie defaults and ID cycling, and its own cleanup task. The identity module is custom anyway. axum-login 0.19.0 came out on 2026-11-21 and is pre-1.0. Cookie flags and rotation still need tests either way.
- **In the code.** Not built yet.
- **What waits on it.** The web back office login.

### 4. Keyed rate limiting

- **Options.** A thin in-house axum middleware over governor 0.10.4, or tower_governor 0.8.0 behind a wrapper.
- **Working default.** Direct governor middleware.
- **Reason.** Assessment: a wrapper is written either way, and tower_governor has had no release or commit since August 2025, so it may block a future axum upgrade. governor is more recent. The governor API itself was not read.
- **In the code.** Not built yet.
- **What waits on it.** Login, reset, enrolment and sync routes.

### 5. Sync ingest budget after 7 days offline

- **Options.** Shared limits for all routes, or a separate push budget (maximum batch size, paging, a per-device push limit, ingest concurrency of 1 to 2).
- **Working default.** A separate push budget, load-tested with a 7-day backlog from several devices.
- **Reason.** Assessment: one device can push a week of ops, and many can return together after an outage. A throttled push should still count as contact for the 7-day lock clock.
- **In the code.** Not built yet.
- **What waits on it.** The sync push route and the load test.

### 6. Background job mechanism

- **Options.** apalis 1.3.0 with apalis-postgres 1.2.0 and apalis-cron 1.3.0, or a hand-written SKIP LOCKED table.
- **Working default.** apalis, after reading the apalis-cron API.
- **Reason.** 1.0 final has shipped. It provides heartbeats, orphan re-enqueue, retries and cron. Against it: fast churn after 1.0, the hstore extension and unchecked version alignment. The plain table stays the fallback.
- **In the code.** Not built yet.
- **What waits on it.** Rollups, exports, purges and stale-device alerts.

### 7. Migration tool and where migrations run

- **Options.** sqlx migrate (plain SQL) or sea-orm-migration 2.0.4, run at API startup or as a separate deploy step.
- **Working default.** sqlx migrate, run as a separate deploy step under an owner role.
- **Reason.** RLS policies and grants are easier to review as SQL, and it adds no crate. Assessment: the API's non-owner role has no DDL or extension rights, so startup migrations would force owner credentials into the API process.
- **In the code.** Built on. A separate migrate binary applies the migrations as the owner role, and the API connects as the app role and never sees the owner's credentials.
- **What waits on it.** The deploy procedure.

### 8. Connection pooler

- **Options.** No pooler (a small sqlx pool and a lowered `max_connections`), or PgBouncer 1.26.1 in transaction mode.
- **Working default.** No pooler.
- **Reason.** There is one app process on one VM. PgBouncer marks LISTEN and SET/RESET as "Never" in transaction mode, and its docs do not confirm `set_config`. Revisit only if connection counts grow.
- **In the code.** Built on. The API uses one capped sqlx pool, and every tenant query runs in a TenantTx that sets the tenant with `set_config(..., true)`.
- **What waits on it.** The SSE fan-out connection and the memory budget.

### 9. Argon2id parameter row

- **Options.** 12 MiB t=3 or 9 MiB t=4 (equal-defence OWASP rows), or OWASP's headline 19 MiB t=2.
- **Working default.** Benchmark on the VM under sustained load, then choose on CPU and RAM together.
- **Reason.** No timing exists on 1 vCPU. Lower memory costs more CPU, and CPU is likely the tighter resource (assessment).
- **In the code.** Not built yet.
- **What waits on it.** Owner and manager sign-in, and computing a staff PIN verifier when a PIN is set or reset, if the verifier uses Argon2id (see item 17).

### 10. Secrets storage and JWT key rotation

- **Options.** systemd credentials on the VM, Azure Key Vault through managed identity, or a root-only environment file.
- **Working default.** Decide before launch. Use a `kid` with overlapping old and new keys for longer than the offline window plus the refresh lifetime.
- **Reason.** Assessment: none of these options was checked in the evidence. Rotation without an overlap would log out offline devices.
- **In the code.** Not built yet. The API reads its database URL from an environment variable today.
- **What waits on it.** Token signing and the deploy procedure.

### 11. Alerting and error reporting

- **Options.** An external uptime check plus a log-based alert tool, with or without sentry 0.49.6 (hosted, ErrorLayer only).
- **Working default.** Pick a concrete alert tool and an outside-the-VM uptime check before launch. Add sentry only if sending error data to a hosted service fits the data-residency position.
- **Reason.** Assessment: "log-based alerts" names no tool, and nothing on a single VM can report the VM itself down. No alert tool was researched. Data residency was not checked.
- **In the code.** Not built yet.
- **What waits on it.** Launch. Alerts are a launch blocker.

### 12. Backup targets

- **Options.** RPO, RTO, retention and restore drill values, to be set by the team.
- **Working default.** Write down RPO, RTO and retention, encrypt the repository, and schedule a recurring restore drill off the production VM.
- **Reason.** Assessment: no values are set yet, and the device re-push window N depends on them.
- **In the code.** Not built yet.
- **What waits on it.** How long devices keep acknowledged ops.

### 13. Reverse proxy

- **Options.** Caddy v2.11.9, or nginx 1.30.9 with nginx-acme v0.4.2 or Certbot.
- **Working default.** Caddy.
- **Reason.** ACME is built in. No memory figure exists for either, so the choice rests on fewer moving parts, not on measured footprint.
- **In the code.** Not built yet.
- **What waits on it.** The trusted client-IP header for rate limiting, and the certificate pinning plan on the clients.

### 14. Backup tool

- **Options.** pgBackRest v2.60.1, or WAL-G v3.0.10.
- **Working default.** pgBackRest.
- **Reason.** It has documented process-max, an async spool and managed identity. WAL-G defaults to 16 upload streams and its Azure buffer defaults contradict each other.
- **In the code.** Not built yet.
- **What waits on it.** The backup and restore runbook.

### 15. Live dashboard transport

- **Options.** SSE (built into axum) with a semaphore cap on open streams, or polling with ETag.
- **Working default.** SSE with a hard semaphore cap, measured on the VM.
- **Reason.** The owner app is read-only, so one-way is enough. Per-stream memory, keep-alive defaults and backpressure are undocumented, and polling has the simpler memory profile. The evidence does not settle it.
- **In the code.** Not built yet.
- **What waits on it.** The owner dashboard and the LISTEN connection.

### 16. Wrong PINs before a profile locks, and how it is released

- **Options.** The number of wrong PINs before the lock: 5 (Shopify POS blocks the next attempt for 30 seconds after 5) or any number up to 10 (NIST's ceiling for an activation secret, after which the authenticator is disabled). How a locked profile is released: a timed lock that lifts by itself, a manager's PIN on the same till, or a manager reset online.
- **Working default.** 5 wrong PINs, then a short timed lock. 10 in a row, then a hard lock that a manager releases online in the web back office, together with a PIN reset.
- **Reason.** Assessment, from `research/staff-pin-and-device-auth.md`: a timed lock keeps the till usable after typing slips, and the hard lock stays within NIST's limit of 10. The till checks PINs offline, so each device counts failures on its own until it syncs. With several tills in one outlet, the server should apply a hard lock to the profile on every device at their next sync. Name-first sign-in means a guess targets one person.
- **In the code.** Not built yet.
- **What waits on it.** The failure counter on the devices, the lock state in the staff profile that devices pull, lock events in the audit log, and the unlock and PIN reset actions in the back office.

### 17. Staff PIN verifier: algorithm, parameters and salt encoding

- **Question.** Which algorithm turns a staff PIN into the verifier that the server stores and syncs to the outlet's devices, with which parameters, and how is the salt encoded? The devices check PINs offline, so each cashier must check exactly what the server creates. The Android and desktop cashier repositories both say their PIN check waits until the API states it.
- **Options.** A) PBKDF2-HMAC-SHA256 over a random salt, with the iteration count and the salt length stated in the contract. B) Argon2id over a random salt, with the parameter row of team choice 9.
- **Working default.** A, adopted on 13 December 2026. The verifier is PBKDF2-HMAC-SHA256 over a random salt. The iteration count, the salt length and the salt encoding are still open. The count is set by timing on the weakest supported till, which has not been done. Owner and manager passwords stay on Argon2id (team choice 9).
- **Reason.** Assessment. `research/staff-pin-and-device-auth.md` leaves the verifier at "Argon2id or PBKDF2 over a random salt". The Android cashier is in release 1. Its notes say PBKDF2-HMAC-SHA256 is a platform call, while Argon2id needs a native library whose 16 KB page alignment is unverified. A 6-digit PIN has one million values, so a copied till database can be guessed against whichever hash is chosen (see the Linux till note in the research file). The hash only raises the cost of that guessing. The key store of the device and its failure counter carry the defence.
- **In the code.** Not built yet.
- **What waits on it.** The offline PIN check of both cashiers, and the staff PIN endpoints that set and reset a PIN. Under B, the Argon2id row of team choice 9 also fixes what a verifier costs on a till.

### 18. Money on the wire

- **Question.** How does an amount of money appear in JSON requests and responses, and which integer format does `openapi.json` declare for it? How money is stored in the database is a separate point (`stack.md`, layer 8). Raised by `lumio-web` T1.
- **Options.** A) Integer rupiah as a JSON integer, with `int64` declared as its format. B) A decimal string. C) Integer rupiah for amounts, and a decimal string only for fields that need fractions, such as a moving-average unit cost from recipes.
- **Working default.** C, agreed by the team on 12 December 2026. Prices, totals, payments and discounts are whole rupiah as a JSON integer with `format: int64`. Fields that need fractions, such as moving-average unit cost and quantity by weight, are decimal strings. A percent discount or service charge is rounded to whole rupiah when it is computed. The rounding rule is still open.
- **Reason.** Midtrans sends `gross_amount` as a Long in IDR with the note "Do not add decimal" ([Midtrans: transaction details](https://docs.midtrans.com/reference/transaction-details-object), checked 2026-12-12). Adyen gives IDR 0 minor units and notes that this differs from ISO 4217, which gives IDR 2 ([Adyen: currency codes](https://docs.adyen.com/development-resources/currency-codes), [ISO 4217](https://en.wikipedia.org/wiki/ISO_4217), both checked 2026-12-12). Square sends money as a 64-bit integer and stock quantity as a decimal string with up to 5 decimal places ([Square: Money](https://developer.squareup.com/reference/square/objects/Money), [Square: InventoryCount](https://developer.squareup.com/reference/square/objects/InventoryCount), both checked 2026-12-12). I-JSON says a receiver cannot be expected to treat an integer beyond 2^53 - 1 as exact ([RFC 7493, 2.2](https://www.rfc-editor.org/rfc/rfc7493), checked 2026-12-12). Assessment: whole rupiah stays far below that limit, so a web client can read it as a number. A JSON number with a fraction is read as a binary float, so a fraction travels as a string.
- **In the code.** Not built yet.
- **What waits on it.** Every money field in the contract, the generated types of all three clients, the sale line snapshot, the stock cost fields, the reports, and the rounding rule for percent discounts and service charge.

### 19. Field-level errors in ErrorBody

- **Question.** How does the API say which field of a request failed? Raised by `lumio-web` T2.
- **Options.** A) `ErrorBody` gains a list of field errors, each with a field path and a code, next to its code and message. B) `ErrorBody` keeps only its code and message, and forms show one error for the whole form. C) The response envelope of the team's `core` API (SIMSDIG), for errors and for success.
- **Working default.** C, agreed by the team on 12 December 2026. Every response body is `{success, message, meta, errors, result}`. A success has `success: true`, `errors: []` and its data in `result`. An error has `success: false`, `result: null` and at least one entry in `errors`. Each entry is `{field, code, message}`. `field` is the request field name, or `_root` for an error that is not about one field. `code` is a stable code of the form `E-<dd><nnnn>`, where `dd` names the feature and `nnnn` counts within it. The HTTP status is not part of the code. `meta` carries paging and other response facts, such as `retryAfterSeconds` on a 429.
- **Reason.** The same team builds `core` and its clients, so the Android and web clients can reuse its envelope readers and its field-error routing to form inputs. A code per entry lets the PIN rules (6 digits, easily guessed PINs rejected) name the field and the rule. `message` stays English for developers, and the clients translate `code`. Against it: `success` repeats what the HTTP status already says. Assessment.
- **In the code.** Partly built (LUM-10). Every body except `GET /openapi.json` is the envelope. An error has one `errors` entry with the field `_root`, and the codes are `E-100001`, `E-100002`, `E-100003` and `E-100004`. Not built: field names for nested and list fields (core sends a dot path such as `items.0.price`), the codes for field rules such as the staff PIN rules, and paging in `meta`.
- **What waits on it.** Every response body in `openapi.json`, the error code registry and its feature blocks, every form of the web back office, the staff PIN set and reset endpoints, and the shape of `meta` for paging (team item 20).

### 20. Paging and sorting of lists

- **Question.** Which paging style does each list endpoint use, and does it return a total? Raised by `lumio-web` T3.
- **Options.** A) Offset paging with a total. B) Cursor paging with a `hasMore` flag. C) Offset with a total for bounded lists, and a cursor for long lists that keep growing.
- **Working default.** C, adopted on 13 December 2026. Bounded lists such as items, staff and devices use offset paging with a total. Long lists that keep growing, such as sales, use a cursor and return no total. Every list sorts on the server. The paging facts travel in `meta` of the envelope (item 19). Their field names are still open.
- **Reason.** Assessment. A total on a long list costs a count query on a 1 vCPU database. The sync pull cursor is a separate matter (`research/sync.md`).
- **In the code.** Not built yet.
- **What waits on it.** Every list endpoint in `openapi.json` and every list screen of the web back office.

### 21. Report dates: business dates or instants

- **Question.** Do report endpoints take and return business dates, or instants? Raised by `lumio-web` T4.
- **Options.** A) They take plain business dates and the outlet, apply the outlet's business day cut-off on the server, and return business dates per row. B) They take and return instants, and the client applies the cut-off.
- **Working default.** A, adopted on 13 December 2026. Report endpoints take plain business dates and the outlet, apply the outlet's business day cut-off on the server and return a business date per row. The outlet resource carries its IANA time zone, so clients can show instants in the outlet's zone.
- **Reason.** Assessment. The server holds the cut-off and the outlet's time zone, and an owner may sit in another zone than the outlet. The day-close report per outlet and business date, decided by the owner on 11 December 2026, has this shape.
- **In the code.** Not built yet.
- **What waits on it.** The report and day-close endpoints, the keys of the rollup tables, and the report screens of the web back office.

### 22. API path prefix and origin

- **Question.** Do the web back office and the API share one origin, and how are API paths told apart from app paths? Raised by `lumio-web` O3. The web app's own hosting is still being researched there. `lumio-web` lists this as an owner decision (O3). The team proposes the prefix and the origin, and the owner decides them with O3.
- **Options.** A) One origin, with API paths under a prefix such as `/api`. B) One origin, with a fixed list of API paths held in the Caddy file. C) Two subdomains, such as `app.` and `api.`, which are cross-origin and need CORS with credentials, one exact allowed origin and care with `Sec-Fetch-Site: same-site`. D) Two registrable domains, where the session cookie becomes a third-party cookie.
- **Working default.** A, adopted on 13 December 2026. The web back office and the API share one origin, and API paths sit under one prefix. The proposed prefix is `/api`. The owner still decides the prefix and the origin with `lumio-web` O3.
- **Reason.** Assessment. One origin removes CORS and preflight requests, allows a `__Host-` cookie and keeps the CSRF checks simple. B must change with every new route. C works but costs more. D turns the session cookie into a third-party cookie. The prefix changes every path in `openapi.json`, so it is cheapest to settle early.
- **In the code.** Not built yet. The health routes and `GET /openapi.json` have no prefix today.
- **What waits on it.** The paths in `openapi.json`, the Caddy file (team choice 13), the cookie name (item 23), a CORS layer if the origins differ, and the base URL of every client.

### 23. Back-office session timeouts, cookie and CSRF contract

- **Question.** How long does a back-office session last, and what are the cookie and CSRF rules that the web app must follow? Raised by `lumio-web` O4 (timeouts) and T5 (cookie and CSRF). The web repository lists the timeout values as an owner decision. The team's part is to propose them and state the server rule.
- **Options.** Timeouts: an idle timeout, an absolute timeout, or both, with a value for each. Cookie: `SameSite=Strict` or `SameSite=Lax`, and the `__Host-` prefix only on one origin (item 22). CSRF: a synchroniser token kept in the session row, returned in the sign-in and session responses and sent back in a header, or a double-submit cookie, which OWASP discourages in its naive form.
- **Working default.** The recommendation, adopted on 13 December 2026. A session has an idle timeout and an absolute timeout, and the server enforces both. The two values are still open, and the owner confirms them (`lumio-web` O4). The cookie is `SameSite=Strict` after a test of every sign-in path, with `Lax` as the fallback, and it takes the `__Host-` prefix on one origin (item 22). CSRF protection is a synchroniser token kept in the session row, returned in the sign-in and session responses and sent back in a header, plus Fetch Metadata and an exact `Origin` check on every unsafe method. Requests are JSON only, and no GET changes state. `openapi.json` declares the session security scheme, the cookie name, the CSRF header name and the sign-in, sign-out and current-session routes.
- **Reason.** Assessment. The back office holds sales and money data, so the server ends a session and does not leave that to the browser. The double-submit cookie is left out because OWASP discourages its naive form.
- **In the code.** Not built yet.
- **What waits on it.** The session code (team choice 3), the security scheme in `openapi.json`, the request layer of the web app, and the sign-in step of its end-to-end tests.

### 24. Push sender for the owner app

- **Question.** Which component sends push alerts to owner phones (shift closed, low stock, a device silent for too long), and with which credentials? The Android owner app registers a Firebase Cloud Messaging (FCM) token with the API after sign-in and updates it when it changes. `stack.md` has no push layer.
- **Options.** A) The API sends through FCM from a background job (team choice 6), and the FCM credentials sit with the other secrets (team choice 10). B) No push, and the owner app loads its alerts when it is opened.
- **Working default.** A, adopted on 13 December 2026. The API sends push alerts through FCM from a background job (team choice 6), and the FCM credentials sit with the other secrets (team choice 10). A push carries only the event type, and the app loads the data after a tap.
- **Reason.** Assessment. The Android notes say the owner phone app is opened rarely and can fall into the restricted background bucket, so push is the only way an alert reaches a closed app. FCM is an outside service, so the data residency check in `research/data-protection.md` applies.
- **In the code.** Not built yet.
- **What waits on it.** The token registration endpoint, the shift-closed, low-stock and stale-device alerts of the owner app, and the job that sends them. Live totals do not wait on it (team choice 15).

### 25. Product photo storage and thumbnails

- **Question.** Where are product photos stored, and who makes the thumbnails that the cashier apps prefetch? The web back office uploads the photos with the catalogue. The Android and desktop cashiers need small thumbnails offline, and a changed photo needs a new URL. The desktop repository asks the thumbnail part as `lumio-desktop` T7.
- **Options.** Storage: A) files on the VM's disk, or B) an Azure Blob container next to the backups. Thumbnails: C) the API makes a few fixed small sizes at upload, D) each till makes its own from the original, or E) no photos on the desktop product grid.
- **Working default.** B and C, adopted on 13 December 2026. Product photos are stored in an Azure Blob container. The API makes a few fixed small sizes at upload, in a bounded background job (team choice 6). The upload route has its own body limit and size cap. The sizes and the limits are still open. The region of the storage follows O10.
- **Reason.** Assessment. The owner fixed the hosting on Azure on 10 December 2026, and the backups already use Azure Blob with managed identity (`stack.md`, layer 17), so photos need no second cloud account and no new access keys. The size of the VM's disk is not recorded. Fixed sizes made by the API mean no till downloads or decodes a large photo, and the desktop notes say its image call decodes every image at full size. Resizing costs CPU on 1 vCPU, which is why it runs as a bounded job.
- **In the code.** Not built yet.
- **What waits on it.** The upload endpoint, the thumbnail list that apps prefetch, and the photo fields of the catalogue. It is a release 1 choice, because the Android cashier shows thumbnails.

### 26. Recording a tender as matched

- **Question.** At till close the owner matches non-cash tenders by reference number against the bank statement or the EDC slip (decided by the owner on 11 December 2026). Does the back office record that a tender was matched, or only list the tenders for checking?
- **Options.** A) List only: the day-close report shows each non-cash tender with its reference number, and the owner checks them outside the app. B) Record it: a tender carries a matched flag with who set it and when, written to the audit log.
- **Working default.** A for release 1, adopted on 13 December 2026. The day-close report lists each non-cash tender with its reference number, and the owner checks them outside the app. Nothing records a tender as matched.
- **Reason.** Assessment. The owner's decision says matching is manual and automatic matching comes later, and B needs rules for what happens when a matched sale is later changed. Revisit B if owners ask to see which days are fully checked.
- **In the code.** Not built yet.
- **What waits on it.** The day-close report fields, the tender records and the matching screen of the web back office.

### 27. Does the web back office use the live stream?

- **Question.** The owner app gets live totals from a server-sent events stream (Q12, team choice 15). Does the web back office use the same stream, or only fetch its reports on request? No decision says.
- **Options.** A) No stream for the web app in release 1. B) The web app uses the same stream, so the stream route accepts the cookie session next to a bearer token.
- **Working default.** A, adopted on 13 December 2026. The web back office has no live stream in release 1, and the stream route accepts a bearer token only.
- **Reason.** Assessment. The web back office is a report and settings tool, and no decision asks for live totals there. The web notes say a live dashboard could be added later with server-sent events, which work with cookie sessions.
- **In the code.** Not built yet.
- **What waits on it.** The authentication schemes the stream route accepts, and how many open streams the semaphore cap must allow (team choice 15).

### 28. Google sign-in for the back office

- **Question.** Does back-office sign-in offer Google next to email and password, and by which flow? Raised by `lumio-web` T12. The owner decided on 10 December 2026 that identity is built in-house, and on 11 December 2026 that owners and managers sign in to the back office with an email. Neither decision covers Google.
- **Options.** A) Email and password only. B) Sign In With Google through Google's script library in the web app, which hands an ID token to the API's ID-token endpoint. C) Sign in with Google through a redirect flow that the API handles on the server: authorization code with PKCE, `state` and `nonce`, and the API sets the session cookie at the end.
- **Working default.** The recommendation, adopted on 13 December 2026. Email and password always work. Whether the web back office also offers Google is still open. If it does, the flow is C. Both flows identify the user by `iss` and `sub` and link a Google identity only from a signed-in session.
- **Reason.** Assessment. C keeps the web app's strict `script-src 'self'` and adds no frame source, while B needs Google's sources in the Content Security Policy and may need a looser Cross-Origin-Opener-Policy (`lumio-web` T12). B would reuse the one ID-token endpoint that the Android owner app needs anyway (`research/identity-and-auth.md`), so C costs the API a second flow.
- **In the code.** Not built yet.
- **What waits on it.** The sign-in routes and the session code (team choice 3), the Google client IDs and redirect URI, account linking, and the sign-in page and security headers of the web back office.
