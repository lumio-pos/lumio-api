# CLAUDE.md

The stateless HTTP API of Lumio, a multi-tenant cloud point of sale for retail and counter-service F&B in Indonesia. Claude Code sessions build it milestone by milestone, one pull request per milestone, and the owner merges each one, except where "Decided on 19 December 2026" below says otherwise. Its clients are the Android cashier and owner apps (`lumio-android`), the web back office (`lumio-web`), the console of Lumio staff (`lumio-console`) and later the desktop cashier (`lumio-desktop`).

@CONTRIBUTING.md

## Fixed

Decided by the owner. Do not reopen these without the owner.

Decided on 10 December 2026:

- Stack: Rust with axum on tokio, PostgreSQL, SeaORM on SQLx, utoipa. Versions live in `Cargo.toml`. The PostgreSQL major version, the tokio line and the migration tool are team working defaults in `docs/open-questions.md`, not owner decisions.
- Lumio serves retail and counter-service F&B only. Tables, kitchen routing and courses wait for phase 2.
- Hosting: one Azure VM.
- Identity is built in-house in Rust, not bought from a hosted provider.
- Tenant model: tenant, optional legal entity, outlet, device. No brand level.
- Tenant isolation is PostgreSQL row-level security. The app role owns nothing and cannot bypass it, and every tenant query runs in a transaction that sets the tenant first.
- A device sells offline for up to 7 days, then it locks. Catalogue edits and staff management are online-only at first. No LAN mode at launch.
- Payments at launch are manual tenders only: cash plus configurable non-cash tenders (EDC card, EDC QRIS, static QRIS, bank transfer) that the cashier confirms, with an optional reference number. No payment gateway. Dynamic QRIS and ECR-linked EDC are phase 2.
- Stock: deducted at payment, negative stock allowed and flagged, moving-average cost, recipes versioned from the first release.
- Billing: priced per outlet, paid monthly or yearly, one plan with everything included. A 30-day trial and no free tier. After a lapse comes a grace period, then read-only: selling is blocked, reports and export stay available. Billing happens on the web only, never in the Android apps.
- Lumio is not PKP yet. Invoices are designed so PPN can be switched on later.
- The owner phone app is read-only at launch.

Decided on 11 December 2026:

- The release split is confirmed. Release 1 is the Android apps and the full web back office (`lumio-web`). `docs/research/client-needs.md` lists the features of each release once it exists. The desktop cashier for Windows and Linux (`lumio-desktop`, Rust with GPUI) follows after release 1.
- Sync: the cashier syncs through a custom operation log in this API, on the one VM. No PowerSync.
- Staff PINs have 6 digits for everyone. On the cashier a staff member picks their own profile and enters the PIN, with no email. A PIN works only on a device enrolled to the outlet. An email is required only to sign in to the back office. Easy PINs such as 123456 are rejected, and repeated wrong PINs lock the profile.
- Roles: release 1 ships the templates Owner, Manager and Cashier, which a tenant clones and edits.
- Retail in release 1: one unit and one barcode per item. No variants, multiple units, price levels or customer debt.
- Release 1 has recipes that are mixed per order only. Stocked prep items and production batches stay in phase 2.
- A shift belongs to the till, records who opened and closed it, and must be open to sell. Till close is a day-close report per outlet and business date with totals per tender, plus manual matching of non-cash tenders by reference number.
- Each order gets a short daily order number. An order ticket prints as a second slip, and each outlet can switch it off.
- Payment gateway and digital receipts (phase 2) are switched on per tenant by platform staff only. GoFood is the first integration after release 1.

Decided on 17 December 2026:

- No action needs a supervisor approval. An action the staff member's role lacks is refused.
- A staff member can work in several outlets.
- The PBJT rate is set per tenant, and an outlet can override it.
- Discounts have no ceiling. A manager creates the discounts and a cashier picks from them. A manual discount is a permission in the role, and the Cashier template does not have it.

Decided on 18 December 2026:

- Each tenant picks, with one switch, whether its item prices include PBJT or PBJT is added on top.
- PBJT is set per item. Each item has a flag, on by default, and a shop that also sells goods PBJT does not cover turns it off for them.
- Promotions in release 1 are the discounts a manager creates and a cashier picks. Automatic promotions wait for a later phase.
- A refund is made in the web back office and in the cashier app, by a staff member whose role has the refund permission.
- Tenants pay the subscription by bank transfer, and Lumio staff mark the invoice paid.
- An outlet added in the middle of a paid period is billed pro rata on the next invoice.

Decided on 19 December 2026:

- Every proposed answer in `docs/contract/questions.md` is the basis to build on.
- `lumio-api` is built by the owner's Claude Code sessions, auth included.
- Until release 1 of the API is finished, the session squash merges each work pull request into `develop` itself once the gates and CI pass, and builds the milestones strictly one after another. Release and back-merge pull requests stay with the owner. For this repository this bullet takes precedence over `CONTRIBUTING.md`, "Roles" and "Pull requests", where they say the owner merges.
- Until then the session also settles open product and team points itself and records each one where the repository keeps decisions, marked as settled by the session so the owner can overturn it.
- These crates may be added, each in the pull request that first needs it and with the fewest features: argon2, rand, sha2, pbkdf2, base64, rust_decimal, tokio-stream, reqwest, jsonwebtoken, image, and proptest for tests, plus rustls (default features off, `ring`, `std` and `tls12`), added by the session under O11 below, and sha1 (default features off) for the second factor of the platform console, added by the session after the owner left that decision to it on 24 December 2026 (LUM-168). Any other new crate is asked for first.
- The owner handed the open questions in `docs/open-questions.md` to the session ("open questions? you decide!"). Its answers follow, each marked as settled by the session.
- Q23: nothing is ported from the earlier desktop point of sale into this repository in release 1. Settled by the session.
- O2: the payment gateway and digital receipts are included in the one plan. The API has no entitlement model, only the per-tenant switch. Settled by the session.
- O8: client developers get read access to this repository and commit a copy of `openapi.json` in their own repository. The GitHub Release carries the file too ("Releases"). Granting the access is the owner's action. Settled by the session.
- O11: the HTTP client is reqwest 0.13 with `rustls-no-provider` and a direct rustls on ring (LUM-77). Settled by the session.
- The release 1 work is the issues under the YouTrack epics LUM-12 and LUM-24 to LUM-32, one pull request per issue.

Decided on 22 December 2026:

- The VM is the Azure size `Standard_B2als_v2` (2 vCPU, 4 GB RAM), in place of the 1 vCPU and 1 GB decided on 10 December.
- The VM runs Ubuntu Server 26.04 LTS, chosen by the owner, and has two disks: a 32 GiB Premium SSD for the system and a 32 GiB Premium SSD v2 for the database at `/var/lib/postgresql`. They replace the Ubuntu 24.04 and the single 64 GiB disk that the repository assumed. The owner made the VM in the Azure portal.
- SSH is open to every address, with keys only and fail2ban. The owner chose that over one admin address.
- HTTP and HTTPS reach the VM only from Cloudflare. SSH stays open as above. The domain `lumiopos.com` is active on Cloudflare, and `api.lumiopos.com` points at the VM through Cloudflare's proxy. Settled by the session (LUM-104): SSL mode Full (strict) with a Cloudflare Origin CA certificate, required origin pull client certificates from a CA made for this zone only, and the client address from `Cf-Connecting-Ip`, trusted from Cloudflare's ranges only (`docs/runbook.md`, `docs/stack.md` layer 16).
- The API has its own host, `api.lumiopos.com`, so no path starts with `/api`: `https://api.lumiopos.com/health/ready`, and the same for every route, `/openapi.json` included. The web back office keeps one origin with the API in the browser, under `/api` (decided for `lumio-web` on 22 December 2026). The proxy of the web host removes the prefix before it calls this API, and the web client sets `/api` as its base URL, so `Sec-Fetch-Site: same-origin`, the `__Host-` cookie and the origin check stay as they are. The web host is not set up yet.

Decided on 23 December 2026:

- A cashier may not type a price. An item whose price is typed at the sale is sold by staff whose role has `sales.manual-price`, which the Owner and Manager templates have and the Cashier template does not. The till checks it offline (LUM-129).
- A top-up, a transfer, a cash deposit and a cash withdrawal are items with a sale kind. Any cashier types the amount (LUM-129). The fee is the price of the item. Settled by the session (LUM-133).
- Of such a service only the fee counts as sales. The money that passes through is shown apart, per service and day. There is no link to the supplier of top-ups and no record of the bank or e-wallet balance. The admin cost of the supplier is the typed cost of the item. Decided by the owner on 23 December 2026 (LUM-129).
- A cash record has a reason from a fixed list: `stock_purchase`, `expense`, `bank_deposit`, `owner_withdrawal`, `float_added`, `cash_withdrawal`, `other`. Only `expense` lowers the net profit. Decided by the owner on 23 December 2026 (LUM-129).
- An item has a typed cost. It counts until goods are received in the outlet, then the moving average counts. An unknown cost is null and never counts as profit. The cost at the time stays on the sale line (LUM-129).
- Costs that were not paid from the drawer are entered in the web back office with a date, a kind and an amount. No accounts, debts or balances (LUM-129).
- A refund may also be made on a till that is offline, only in the outlet of the sale. This replaces the online-only refunds of 10 and 18 December (LUM-129). Settled by the session (LUM-140): the till queues it, the server never refuses it for a business rule, and cash that left the drawer always counts in the shift.
- There is no exchange tender and no change of a payment method. A till does both with a refund and a new sale (LUM-129).
- Reports show gross profit: sales without PBJT, after refunds, less the cost of the goods. An unknown cost is never profit and is shown apart (LUM-129). The definition is settled by the session (LUM-141).
- Net profit is gross profit less the cash records with the reason `expense` and the costs entered in the web back office (LUM-129).
- Lumio staff get a console of their own for shops, billing and support (LUM-153). Its first slice is built next: the sign-in and the roles of the staff, the list of shops, the invoices and marking one paid. The contract is `docs/contract/platform.md`.
- The console has a repository of its own, `lumio-console`, and is served at `console.lumiopos.com`. That repository is public, because GitHub Actions is free for public repositories (LUM-153).
- Every staff member of Lumio signs in to the console with two factors (LUM-153). A passkey that checks the person counts as both ("Decided on 25 December 2026").
- Owner is the only built-in role of the console. The Owner makes every other role and picks what it may do. Managing staff and roles stays with the Owner role and cannot be given to another one (LUM-153).
- Lumio staff see the sales of a shop only after the shop allows it. This binds the Owner of the console too (LUM-153).
- The log of what Lumio staff do is kept for 3 years (LUM-153).
- A change of staff or roles in the console holds no written reason in the first slice. Only a payment has one, its transfer reference. Settled by the session (LUM-153).

Decided on 24 December 2026:

- A discount can have a first and a last day, both included, and the till checks them (LUM-235). This changes the promotions of 18 December.
- A shop can offer some units of an item free, such as buy 2 get 1 (LUM-236). Settled by the session: the till gives it by itself, counts each item apart, and frees the cheapest units.
- Sign-up is protected with Cloudflare Turnstile (LUM-285). Settled by the session: when the token cannot be checked, the sign-up goes on and an `ERROR` line raises an alert.
- Every cashier may refund without a PIN and without approval, on Android too, and may record stock. An owner can take both from a role. Decided by the owner (LUM-289).
- A cashier may type the fee of a service. The price of the item is the first proposal. This changes the fee of 23 December. Decided by the owner (LUM-288).
- The desktop cashier records stock and changes products, staff and settings, by the role of the person who is signed in (LUM-288). Settled by the session (LUM-294): a till proves the person with a signature of its key, the person works only in the outlet of the till there, and nobody manages roles on a till.
- Two shops start on 1 January 2027 with the desktop cashier, a coffee shop and a retail shop (LUM-290).

Decided on 25 December 2026:

- The console of Lumio staff has no password (LUM-361). The code by email is built, passkeys and Google are not. A passkey alone is a complete sign-in. A code by email, Google and Apple are first steps that always need a second one, an authenticator app or a passkey. Apple comes last. This changes the sign-in of 23 December. The contract is `docs/contract/platform.md`, "Sign-in without a password".

Decided on 26 December 2026:

- An owner can choose the front part of the receipt number for each outlet. The letter of the till and the counter stay as they are (LUM-394).
- The API checks the passkeys of the console with the crate `webauthn-rs` (LUM-361). No independent audit of it was found, and the owner knows that.
- A recovery code of the console stands in for the authenticator app only, never for a lost passkey (LUM-361). The owner gets back in with `lumio-admin owner-link`, and other staff get a new set-up link.

## Not decided

Open points are in `docs/open-questions.md`. Until that file exists, treat every point not listed under Fixed as open and ask the owner. Build nothing on an owner question there until it is answered, except where "Decided on 19 December 2026" says otherwise. A team choice with a working default there gives the default for the build. A team choice without one waits until the team agrees one.

## API contract

The API is REST. Its contract is `openapi.json`, generated from the code and served at `GET /openapi.json`. Every route is in it. `.claude/rules/openapi.md` says how it is written. `README.md`, "OpenAPI", has the command that regenerates it, and a test fails when the committed file is stale.

## Checks

The `check` job in `.github/workflows/ci.yml` runs these. A change to one list changes the other in the same pull request.

```
cargo fmt --check
cargo deny --locked check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
```

## Releases

- The version is `package.version` in `Cargo.toml`. `Cargo.lock` and `openapi.json` change with it (`README.md`, "OpenAPI").
- Tag `vX.Y.Z`, release name `vX.Y.Z`.
- The GitHub Release carries `openapi.json`, `lumio-X.Y.Z.tar.gz` and `lumio-X.Y.Z.tar.gz.sha256`, which `/release` attaches. The last two are the artifact `lumio-X.Y.Z` of the CI run for the push of the merge commit to `main`. Find that run with `gh run list --workflow ci --event push --branch main --commit <merge commit>`, wait until it passes, and get them with `gh run download <run-id> --name lumio-X.Y.Z --dir <empty directory outside the repository>`.
- Publishing the GitHub Release deploys it to the VM through `.github/workflows/deploy.yml` (`docs/runbook.md`, "Deploy"). The release is done when that run is green and its `differs:` warnings are handled.

## Claude Code

- Always loaded: `.claude/rules/git-workflow.md`, `code-quality.md`, `subagents.md`.
- Agents: researcher, research-lead, implementer, reviewer. When to use each is in `.claude/rules/subagents.md`.
- Path rules:

| Rule | Loads for |
|---|---|
| `.claude/rules/openapi.md` | `src/**/*.rs`, `openapi.json` |
| `.claude/rules/rust.md` | `src/**/*.rs`, `tests/**/*.rs`, `examples/**/*.rs` |
