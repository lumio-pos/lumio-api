# Open questions

Every point that is not decided yet, grouped by who decides it. Each item has its options, a
recommendation and what waits on it. A recommendation marked "assessment" is a judgement, not a
sourced fact.

Nobody builds on an owner question until it is answered, except where `CLAUDE.md`, "Decided on 19
December 2026" says the session settles it. When a question is decided, the same pull request
removes it here and records the decision where it belongs.

Q numbers refer to the owner's numbered list of 24 product questions, answered on 10 December
2026, with further answers on 11, 17 and 18 December 2026. The proposed answers in
`contract/questions.md` are the basis to build on since 19 December 2026 (`CLAUDE.md`, "Fixed"),
and each decided question lives there or in `CLAUDE.md`. Still open for the owner: Q3b, Q11, Q23,
Q24, O2, O8 and O11. Q3b and Q11 are open but no API work waits on them. Owner items without a Q number
have an id such as O2. Team items have a number. Ids are never reused or renumbered, and a new
item takes the next free one.

The team items still open are 1, 2, 7, 8, 9, 10, 11, 12, 13, 14, 17, 21, 27, 29 and 30. Each one
names what is still open inside it. The answers to the other team items are in
`contract/questions.md` under their ids, except items 4 and 6, which `stack.md` answers in layers 3
and 11, and item 19, which `.claude/rules/openapi.md` answers.

## The owner decides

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

### O8. How client developers get the API contract

- **Question.** How do the developers of the other Lumio repositories get `openapi.json`? The Android developer has access to the Android repository only, and the web developer to the web repository only. The desktop cashier is built in its own repository. Until this is answered, a GitHub Release of the API carries no files.
- **Options.** A) Read access to this repository, with a copy of `openapi.json` committed in each client repository and refreshed by a script. B) Attach `openapi.json` to every API GitHub Release. C) Copy the file into each client repository by hand. D) Fetch `GET /openapi.json` from a running API, local or on a test server. E) The owner sends each new version of the file.
- **Recommendation.** Assessment: A now, because it always shows the current develop contract while the API is built. Add B from the first API release, so each client version can name the contract version it targets. A committed copy in each client repository lets builds and CI run without an API. The same question is `lumio-web` O6, `lumio-android` O6 and `lumio-desktop` O17, and the owner decides them together.
- **What waits on it.** The content of API GitHub Releases, and how the Android, web and desktop client code is kept in step with the spec.

### O11. reqwest 0.13 and a direct rustls

- **Question.** May `rustls` be added (default features off, `ring`, `std`, `tls12`), so the mail client moves from reqwest 0.12, which has had no release since 22 December 2025, to 0.13 without aws-lc-rs?
- **Options.** A: approve `rustls` and move to reqwest 0.13 with `rustls-no-provider`. B: stay on 0.12 until a fix needs 0.13. C: take 0.13's default `rustls` with aws-lc-rs (C build, more licences in `deny.toml`).
- **Recommendation.** A, before LUM-72 deploys the API.
- **In the code.** reqwest 0.12.28 since LUM-14.
- **What waits on it.** Nothing blocks. A security fix to the reqwest client stack would need it.

## The team decides

These are the choices inside the fixed stack that the owner has not confirmed one by one. Until
that happens, each recommendation is the working default for the build, and the session may settle
an open part itself, marked as settled by the session (`CLAUDE.md`, "Fixed", 19 December 2026). The
first two milestones (service skeleton and tenant isolation) already build on four of them: the
PostgreSQL version, the tokio line, where migrations run, and no pooler. The others are not built
yet. Reasons marked "assessment" are judgements. The sources are in `stack.md`.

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
- **In the code.** 19 MiB, t=2, p=1 with at most 2 hashes at once, in `src/identity/password.rs` (LUM-13), until the benchmark.
- **What waits on it.** Owner and manager sign-in.

### 10. Secrets storage

- **Options.** systemd credentials on the VM, Azure Key Vault through managed identity, or a root-only environment file.
- **Working default.** Decide before launch.
- **Reason.** Assessment: none of these options was checked in the evidence.
- **In the code.** Not built yet. The API reads its database URL from an environment variable today.
- **What waits on it.** The deploy procedure.

### 11. Alerting and outside uptime check

- **Options.** Which tool sends the log-based alerts, and which check from outside the VM watches it.
- **Working default.** Pick a concrete alert tool and an outside-the-VM uptime check before launch. Error data stays in the API's own JSON logs, and no hosted error service is used before a data-residency check (`contract/questions.md`, row 11).
- **Reason.** Assessment: "log-based alerts" names no tool, and nothing on a single VM can report the VM itself down. No alert tool was researched.
- **In the code.** Not built yet.
- **What waits on it.** Launch. Alerts are a launch blocker.

### 12. Backup targets

- **Options.** RPO, RTO, retention and restore drill values, to be set by the team.
- **Working default.** Write down RPO, RTO and retention, encrypt the repository, and schedule a recurring restore drill off the production VM. The device re-push window is 14 days (`contract/questions.md`, row 12).
- **Reason.** Assessment: no values are set yet.
- **In the code.** Not built yet.
- **What waits on it.** The backup and restore runbook.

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

### 17. Staff PIN verifier: iteration count

- **Question.** How many PBKDF2 iterations does the staff PIN verifier use? The devices check PINs offline, so each cashier must check exactly what the server creates. The Android and desktop cashier repositories both say their PIN check waits until the API states it.
- **Options.** A count set by timing on the weakest supported till.
- **Working default.** PBKDF2-HMAC-SHA256 over a 16-byte random salt, base64 encoded (`contract/questions.md`, row 17). The count is open, because the timing has not been done. Owner and manager passwords stay on Argon2id (item 9).
- **Reason.** Assessment. A 6-digit PIN has one million values, so a copied till database can be guessed against whichever hash is chosen (see the Linux till note in `research/staff-pin-and-device-auth.md`). The hash only raises the cost of that guessing. The key store of the device and its failure counter carry the defence.
- **In the code.** Not built yet.
- **What waits on it.** The offline PIN check of both cashiers, and the staff PIN endpoints that set and reset a PIN.

### 21. Report dates: business dates or instants

- **Question.** Do report endpoints take and return business dates, or instants? Raised by `lumio-web` T4.
- **Options.** A) They take plain business dates and the outlet, apply the outlet's business day cut-off on the server, and return business dates per row. B) They take and return instants, and the client applies the cut-off.
- **Working default.** A, adopted on 13 December 2026. Report endpoints take plain business dates and the outlet, apply the outlet's business day cut-off on the server and return a business date per row. The outlet resource carries its IANA time zone, so clients can show instants in the outlet's zone.
- **Reason.** Assessment. The server holds the cut-off and the outlet's time zone, and an owner may sit in another zone than the outlet. The day-close report per outlet and business date, decided by the owner on 11 December 2026, has this shape.
- **In the code.** Not built yet.
- **What waits on it.** The report and day-close endpoints, the keys of the rollup tables, and the report screens of the web back office.

### 27. Does the web back office use the live stream?

- **Question.** The owner app gets live totals from a server-sent events stream (Q12, `contract/questions.md`, row 15). Does the web back office use the same stream, or only fetch its reports on request? No decision says.
- **Options.** A) No stream for the web app in release 1. B) The web app uses the same stream, so the stream route accepts the cookie session next to a bearer token.
- **Working default.** A, adopted on 13 December 2026. The web back office has no live stream in release 1, and the stream route accepts a bearer token only.
- **Reason.** Assessment. The web back office is a report and settings tool, and no decision asks for live totals there. The web notes say a live dashboard could be added later with server-sent events, which work with cookie sessions.
- **In the code.** Not built yet.
- **What waits on it.** The authentication schemes the stream route accepts, and how many open streams the semaphore cap must allow (`contract/questions.md`, row 15).

### 29. Mail service

- **Question.** Which service sends the sign-up code, the password reset link and the invitation, from which domain, and where does it keep the data?
- **Options.** Resend, or another mail service.
- **Working default.** Resend, settled by the session on 19 December 2026 from `contract/questions.md`, row C79. The sender domain and the data location are still open.
- **Reason.** Assessment. Resend is an outside service that receives email addresses, so it is a sub-processor and the data residency check of `research/data-protection.md` applies. A launch needs a verified sender domain.
- **In the code.** Built in LUM-14: `src/mail.rs` sends the sign-up code and the reset link through Resend's `POST /emails` with `LUMIO_RESEND_API_KEY` and `LUMIO_MAIL_FROM`. Assessment: Resend keeps each email's content, the code and the link included, so access to its dashboard is limited to the owner, and click and open tracking stay off on the sending domain.
- **What waits on it.** The production account and the verified sender domain (launch input of LUM-72), and the data residency statement.

### 30. Limits and lifetimes of sign-in

- **Question.** Which limits and lifetimes apply to sign-up, sign-in and password reset, and which per-IP limits guard those routes?
- **Options.** The values of LUM-A-29 section 8.5 and of `contract/questions.md`, row C81, plus a per-IP limit for each route.
- **Working default.** The values of LUM-A-29 section 8.5 and row C81 (access tokens 15 minutes, refresh tokens 30 days), settled by the session on 19 December 2026. A token family ends 90 days after its sign-in (LUM-15, settled by the session). The per-IP limits and the per-address budgets are settled by the session in LUM-39, on 19 December 2026.
- **Reason.** Assessment. One shop router can serve several back-office users, so a per-IP limit must leave room for them (`stack.md`, layer 3).
- **In the code.** Sign-up: a code lives 10 minutes, the fifth wrong code ends the sign-up, 100 wrong codes in 24 hours drop further starts (LUM-13). Sign-in: 30 minutes idle, 12 hours absolute, five wrong passwords lock for 15 minutes (LUM-37). Reset: a link lives 30 minutes, an account has one live link, and a password change drops it (LUM-38). Sign-up and reset mail: an address gets at most one code or link per 2 minutes (LUM-14, settled by the session).
- **In the code (LUM-39, settled by the session on 19 December 2026, an assessment the owner can overturn).** Per client address: sign-up start and confirm 20 an hour together, web and app sign-in 60 in 10 minutes together, app token refresh 300 in 10 minutes (LUM-15), password reset request, reset confirm and password change 20 an hour together. Per address: 3 sign-up starts an hour and 3 reset requests in 15 minutes, answered with the same 200 and no work. The API sends at most 8 emails at once, at most 150 sign-up codes an hour and at most 150 other emails an hour. An IPv6 client counts as its /48, and the aliases of one mailbox with a `+` suffix share one per-address budget. 72 starts a day give at most 76 wrong codes, so no third party can reach the 100 in 24 hours. `contract/auth.md`, "Operations", has the rules.
- **What waits on it.** Nothing in the API. The numbers are checked against real traffic after launch.
