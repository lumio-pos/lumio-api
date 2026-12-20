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
and each decided question lives there or in `CLAUDE.md`. Still open for the owner: Q3b, Q11 and
Q24. Q3b and Q11 are open but no API work waits on them. Owner items without a Q number have an
id with the letter O. Team items have a number. Ids are never reused or renumbered, and a new
item takes the next free one.

The team items still open are 1, 2, 7, 8, 9, 10, 13, 14, 21, 27, 29, 30 and 31. Each one names what
is still open inside it. The answers to the other team items are in `contract/questions.md` under
their ids, except items 4, 6, 11 and 12, which `stack.md` answers in layers 3, 11, 13 and 17, and
item 19, which `.claude/rules/openapi.md` answers.

## The owner decides

### Q24. Launch date, team and support

- **Question.** Q24 also covers the launch date, the team and support. These parts have not been asked yet. Its first-integration part was answered on 11 December 2026.
- **Options.** None recorded yet.
- **Recommendation.** Assessment: ask them before the launch checklist is written.
- **What waits on it.** The launch checklist and the support process, which includes how customer service switches add-ons on for a tenant. No endpoint of release 1 waits on it (assessment).

## Inputs only the owner has

The session cannot supply these. The owner holds each one. LUM-72
(deployment) and the launch checklist read this list.

- **Bank account.** The one Lumio account that tenants transfer to (`contract/questions.md`, row C101). Waits on it: the bank details of the first invoice.
- **Resend account and sender domain.** The production Resend account and a domain the owner controls that Resend verifies (item 29). Waits on it: the sign-up code and the reset link in production.
- **Firebase service account key.** The credential the API uses to send push alerts to the owner app through FCM (`stack.md`, layers 4 and 5). Waits on it: push alerts to the owner app.
- **Azure subscription.** The subscription that holds the VM and the storage account (`stack.md`, layer 15), and the region of the VM if one already runs. An existing VM's region replaces the pick in layer 15. Waits on it: every deployment step.
- **Launch date, team and support.** Q24 above.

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

- **Question.** From which domain does the mail service send the sign-up code, the password reset link and the invitation, and where does it keep the data?
- **Options.** A domain the owner controls, verified at the mail service. The data location is a statement from the service.
- **Working default.** Resend, settled by the session on 19 December 2026 from `contract/questions.md`, row C79. The sender domain and the data location are the two inputs still open.
- **Reason.** Assessment. Resend is an outside service that receives email addresses, so it is a sub-processor and the data residency check of `research/data-protection.md` applies. A launch needs a verified sender domain.
- **In the code.** Built in LUM-14: `src/mail.rs` sends the sign-up code and the reset link through Resend's `POST /emails` with `LUMIO_RESEND_API_KEY` and `LUMIO_MAIL_FROM`. Assessment: Resend keeps each email's content, the code and the link included, so access to its dashboard is limited to the owner, and click and open tracking stay off on the sending domain.
- **What waits on it.** The inputs under "Inputs only the owner has" (launch input of LUM-72) and the data residency statement.

### 30. Limits and lifetimes of sign-in

- **Question.** Which limits and lifetimes apply to sign-up, sign-in and password reset, and which per-IP limits guard those routes?
- **Options.** The values of LUM-A-29 section 8.5 and of `contract/questions.md`, row C81, plus a per-IP limit for each route.
- **Working default.** The values of LUM-A-29 section 8.5 and row C81 (access tokens 15 minutes, refresh tokens 30 days), settled by the session on 19 December 2026. A token family ends 90 days after its sign-in (LUM-15, settled by the session). The per-IP limits and the per-address budgets are settled by the session in LUM-39, on 19 December 2026.
- **Reason.** Assessment. One shop router can serve several back-office users, so a per-IP limit must leave room for them (`stack.md`, layer 3).
- **In the code.** Sign-up: a code lives 10 minutes, the fifth wrong code ends the sign-up, 100 wrong codes in 24 hours drop further starts (LUM-13). Sign-in: 30 minutes idle, 12 hours absolute, five wrong passwords lock for 15 minutes (LUM-37). Reset: a link lives 30 minutes, an account has one live link, and a password change drops it (LUM-38). Sign-up and reset mail: an address gets at most one code or link per 2 minutes (LUM-14, settled by the session).
- **In the code (LUM-39, settled by the session on 19 December 2026, an assessment the owner can overturn).** Per client address: sign-up start and confirm 20 an hour together, web and app sign-in 60 in 10 minutes together, app token refresh 300 in 10 minutes (LUM-15), password reset request, reset confirm and password change 20 an hour together, and staff PIN sets (`setStaffPin`, PUT only) 60 in 10 minutes. Per address: 3 sign-up starts an hour and 3 reset requests in 15 minutes, answered with the same 200 and no work. The API sends at most 8 emails at once, at most 150 sign-up codes an hour, at most 150 other emails an hour (resets and account notices) and at most 60 invitations an hour. `createInvitation` has a budget per tenant besides: 20 invitations an hour, counted by the `invitation.create` audit entries, settled by the session on 20 December 2026 (LUM-16). The device routes have a budget each, per client address: `enrolDevice` 20 requests an hour and `refreshDeviceToken` 300 in 10 minutes, settled by the session on 20 December 2026 (LUM-45). An IPv6 client counts as its /48, and the aliases of one mailbox with a `+` suffix share one per-address budget. 72 starts a day give at most 76 wrong codes, so no third party can reach the 100 in 24 hours. `contract/auth.md`, "Operations", has the rules.
- **What waits on it.** Nothing in the API. The numbers are checked against real traffic after launch.

### 31. The change query of the sync pull at a large change log

- **Question.** When does the query that picks the latest change of each record in `pullChanges` need a different shape?
- **Options.** Keep `distinct on (entity, record_id)` over the rows of the nil scope and of the outlet. Or read the two scopes apart, each in order of version, join them with `union all` and drop the older row of a record in Rust.
- **Working default.** Keep `distinct on`. Settled by the session on 20 December 2026 (LUM-53).
- **Reason.** Assessment. Since LUM-53 an item and a category have one row in the nil scope, so every device reads them. A tenant with many items and many edits makes the log grow faster than before, and the query sorts every row after the cursor before it takes a page. At the scale of release 1 (one VM, tenants of a few thousand items) the sort is small. The point to watch is a tenant whose `sync_change` rows pass about 20,000 after the oldest live cursor.
- **In the code.** `change_rows` in `src/api/sync/pull.rs`. The trigger is a pull that takes more than 100 ms in the logs for such a tenant. The fix touches only that function.
- **What waits on it.** Nothing. It is a trigger to revisit, not a block.
