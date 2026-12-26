# lumio-api

The stateless HTTP API of Lumio, a multi-tenant cloud point of sale.

## Database

PostgreSQL 18. Two roles: `lumio_owner` owns the schema and runs the migrations, `lumio_app` is
the role the API connects as. Every tenant table has forced row-level security, so `lumio_app`
sees only the rows of the tenant its transaction is set to.

Once per database, as a superuser:

```
createdb lumio
psql -v ON_ERROR_STOP=1 --dbname=lumio --file=db/bootstrap.sql
```

The roles belong to the cluster, so set their passwords once, after the first bootstrap creates
them:

```
psql --dbname=lumio
\password lumio_owner
\password lumio_app
\password lumio_operator
```

`lumio_operator` is the role of Lumio staff: of the `lumio-admin` command and of the platform routes. It owns nothing, runs the `operator_*` functions and reaches the platform tables, and no table of a tenant. A database set up before it existed runs `db/bootstrap.sql` again before the next `lumio-migrate`, because the migration that grants the role its function fails without it.

Apply the migrations in `migrations/` before starting the API, and again after every update.
They are built into the `lumio-migrate` binary:

```
LUMIO_OWNER_DATABASE_URL=postgres://lumio_owner:<password>@127.0.0.1:5432/lumio cargo run --bin lumio-migrate
```

The API never runs migrations itself and never sees the owner's credentials.

`lumio_owner` is NOBYPASSRLS and row-level security is forced, so a migration sees no tenant rows.
A data migration lifts FORCE on the tables it touches and restores it in the same migration, or
sets `app.tenant_id` for each tenant. Otherwise its statements change nothing and it still counts
as applied.

## Lumio staff

Lumio staff mark an invoice paid after the transfer arrives, in the console or with the command on the server, which connects as `lumio_operator`.

```
LUMIO_OPERATOR_DATABASE_URL=postgres://lumio_operator:<password>@127.0.0.1:5432/lumio cargo run --bin lumio-admin -- mark-invoice-paid --invoice INV-100001 --paid-on 2027-01-20 --staff "Rina" --reference TRF-0001
```

`--paid-on` is the date of the bank statement, a date in WIB. `--staff` names the person who runs the command and goes into the audit row. `--reference` is optional. On success the command prints one line with the tenant and the period it now has paid. The refusals and the rules are under "Mark invoice paid" in `docs/contract/billing.md`.

The first Owner of the console of Lumio staff, and an Owner without access, get a set-up link from the server:

```
LUMIO_OPERATOR_DATABASE_URL=postgres://lumio_operator:<password>@127.0.0.1:5432/lumio LUMIO_CONSOLE_ORIGIN=https://console.example.com cargo run --bin lumio-admin -- owner-link --email owner@example.com --name "Budi" --staff "Rina"
```

`LUMIO_CONSOLE_ORIGIN` is the origin of the console: scheme, host and optional port, no path, and `https` unless `LUMIO_ENV` is `development`. `--name` is the name of the Owner, and `--staff` again the person who runs it. The command gives the address the Owner role, ends every access that the person had and prints one link, which works once and for 24 hours. The link is a credential, so open it at once. It opens a page of the console, so run the command only when `https://console.example.com/setup` loads. The rules are under "First Owner and an Owner without access" in `docs/contract/platform.md`.

## Run

```
LUMIO_ENV=development LUMIO_DATABASE_URL=postgres://lumio_app:<password>@127.0.0.1:5432/lumio LUMIO_WEB_ORIGIN=http://localhost:5173 LUMIO_PLAN_MONTHLY_PER_OUTLET=100000 LUMIO_PLAN_YEARLY_PER_OUTLET=1000000 LUMIO_BANK_NAME="Test Bank" LUMIO_BANK_ACCOUNT_NUMBER=0000000000 LUMIO_BANK_ACCOUNT_HOLDER="Test Holder" cargo run
```

`LUMIO_WEB_ORIGIN` is the address the browser shows for the web app, port included.

The service listens on `127.0.0.1:8080` and writes one JSON log object per line to stdout.
It gives a JSON body 30 seconds to arrive, except the body of a push, and sets no other timeout for reading a request, so it relies on the reverse proxy in front of it (Caddy)
to cut slow clients. Do not expose it directly.

```
curl -i http://127.0.0.1:8080/health/live
curl -i http://127.0.0.1:8080/health/ready
```

The API has its own host, `api.lumiopos.com`, so its paths have no prefix: `https://api.lumiopos.com/health/ready`. A path that matches no route, `/api/health/ready` included, answers the JSON `404`. The web back office reaches the API under `/api` on its own host, where the proxy removes the prefix before it calls the API (`docs/contract/conventions.md`, "Path prefix"). Every response, errors included, carries `Cache-Control: no-store`.

Both answer `200` with `{"success":true,"message":"OK.","meta":{},"errors":[],"result":null}`. The second one answers `503` with the error code `E-100004` while the database cannot be reached.

| Variable | Default | Meaning |
|---|---|---|
| `LUMIO_DATABASE_URL` | none, required | PostgreSQL URL of the `lumio_app` role. |
| `LUMIO_WEB_ORIGIN` | none, required | Origin of the web back office, such as `https://app.example.com`: scheme, host and optional port, no path. A browser request that changes data (any method but GET, HEAD, OPTIONS and TRACE) from another origin or site answers `403` with `E-110007`. A request with no `Origin` and no `Sec-Fetch-Site` header, as the apps send, is not checked. |
| `LUMIO_ENV` | `production` | `development` or `production`. Without a Resend key, production refuses to start and development logs which email would go out and sends none. A development run needs `LUMIO_ENV=development` unless it has a key. Production also requires an `https` `LUMIO_WEB_ORIGIN`. |
| `LUMIO_RESEND_API_KEY` | none, required in production | Resend API key, used to send the sign-up code and the links of a password reset, an invitation and a set-up of Lumio staff. Printable ASCII with no spaces. Never logged. |
| `LUMIO_MAIL_FROM` | none, required with the key | Sender of every email, such as `Lumio <no-reply@example.com>` or `no-reply@example.com`, on a domain verified in Resend. |
| `LUMIO_TURNSTILE_SECRET_KEY` | none | Secret key of the Cloudflare Turnstile widget on the sign-up page. Set: `startRegistration` requires a `turnstileToken` that Cloudflare accepts, and lets the request through with an `ERROR` line when the check cannot be made. Unset: nothing is checked, and startup logs a warning. Printable ASCII with no spaces. Never logged. |
| `LUMIO_PHOTO_CONTAINER_URL` | none, required in production | URL of the public blob container that holds item photos, such as `https://account.blob.core.windows.net/photos`: a path, no query and no credentials, and `https` in production. Set together with `LUMIO_PHOTO_CONTAINER_SAS`. When both are unset in development, photos are off: `uploadItemPhoto` answers `503` and items show no photo. |
| `LUMIO_PHOTO_CONTAINER_SAS` | none, required in production | Query string of a container SAS for that container (`sr=c`, a signature, permissions with `r`, `c`, `w` and `d`), without the leading `?`. An account SAS is refused. Never logged and never sent to a client. |
| `LUMIO_PIN_ITERATIONS` | `100000` | PBKDF2 iteration count of every new staff PIN verifier, a whole number from 1 to 2147483647. A change applies to the next PIN that is set. Startup refuses any other value. |
| `LUMIO_FCM_SERVICE_ACCOUNT_FILE` | none | Path of the Firebase service-account JSON file (project id, `client_email`, `private_key`, `token_uri`) that the API signs in with to send push alerts through FCM. Unset: push is off and startup logs a warning. A missing file or a file that cannot be used stops startup without quoting the file. In production `token_uri` must be `https://oauth2.googleapis.com/token`. The key is never logged. |
| `LUMIO_MIN_VERSION_CASHIER_ANDROID` | `0` | Lowest version of the Android cashier app that the server asks for, 1 to 4 numbers of up to 9 digits separated by dots, such as `1.4.2`. A pull from a lower version answers `updateRequired` true. It never blocks selling. Startup refuses any other value. |
| `LUMIO_MIN_VERSION_CASHIER_DESKTOP` | `0` | The same for the desktop cashier app. |
| `LUMIO_PLAN_MONTHLY_PER_OUTLET` | none, required | Price of one outlet for one month, in whole rupiah written in digits, from 1 to 1000000000. Invoices copy it when they are issued, so a change applies to the next invoice. |
| `LUMIO_PLAN_YEARLY_PER_OUTLET` | none, required | The same for one year. |
| `LUMIO_BANK_NAME` | none, required | Bank of the account tenants pay invoices into, 1 to 100 characters. |
| `LUMIO_BANK_ACCOUNT_NUMBER` | none, required | The account number, up to 40 digits, spaces and dashes with at least one digit. It is shown on open invoices. |
| `LUMIO_BANK_ACCOUNT_HOLDER` | none, required | The name on the account, 1 to 100 characters. |
| `LUMIO_CONSOLE_ORIGIN` | none, set together with the next two | Origin of the console of Lumio staff, such as `https://console.example.com`. It is another one than `LUMIO_WEB_ORIGIN`, and production requires `https`. Only this host answers the routes under `/platform`. When all three are unset, the console is off and startup logs a warning. With a mistake in one of the three, the API starts with the console off and logs an ERROR line that names the setting. |
| `LUMIO_OPERATOR_DATABASE_URL` | none, set together with the other two | PostgreSQL URL of the `lumio_operator` role, for the routes under `/platform`. Write the password before the `@`, as in the examples above, because the log shows the value of a query parameter that the driver does not know. |
| `LUMIO_CONSOLE_KEY` | none, set together with the other two | Key for the second factor of Lumio staff, 64 hex characters, such as `openssl rand -hex 32` prints. Never logged. |
| `LUMIO_BIND_ADDR` | `127.0.0.1:8080` | Address to listen on, as `ip:port`. Hostnames are not accepted. |
| `RUST_LOG` | `info` | Log filter. It replaces the default `info`, so include `info` to keep request logs, for example `info,lumio_api=debug`. |
| `TOKIO_WORKER_THREADS` | one per CPU | Number of async worker threads. A value that is not a whole number above 0 stops startup with a panic. |

`LUMIO_OWNER_DATABASE_URL`, the PostgreSQL URL of the `lumio_owner` role, is read by
`lumio-migrate` only.
`LUMIO_OPERATOR_DATABASE_URL` and `LUMIO_CONSOLE_ORIGIN` are read by `lumio-admin` as well.

Without a Resend key no email goes out, and no log holds a code or a link. For development only, get them as a superuser in `psql --dbname=lumio`. The sign-up code, within 10 minutes:

```sql
select lpad(n::text, 6, '0') as code from pending_registration, generate_series(0, 999999) as n where email = 'owner@example.com' and code_hash = identity_code_hash(email, lpad(n::text, 6, '0'));
```

A link cannot be read back, so give it a new token. After asking for a password reset, open `<LUMIO_WEB_ORIGIN>/reset-password#token=<token>` with the token of:

```sql
with fresh as (select encode(sha256(gen_random_uuid()::text::bytea), 'hex') as token) update reset_token set token_hash = sha256(token::bytea) from fresh where used_at is null and account_id = (select id from account where email = 'owner@example.com') returning token;
```

After an invitation, open `<LUMIO_WEB_ORIGIN>/accept-invitation#token=<token>` with the token of:

```sql
with fresh as (select encode(sha256(gen_random_uuid()::text::bytea), 'hex') as token) update invitation set token_hash = sha256(token::bytea) from fresh where email = 'budi@example.com' and accepted_at is null and cancelled_at is null and replaced_at is null returning token;
```

After an invitation or a new set-up link in the console of Lumio staff, open `<LUMIO_CONSOLE_ORIGIN>/setup#token=<token>` with the token of:

```sql
with fresh as (select encode(sha256(gen_random_uuid()::text::bytea), 'hex') as token) update platform_setup_link set token_hash = sha256(token::bytea) from fresh where staff_id = (select id from platform_staff where email = 'rina@example.com') returning token;
```

## Local API with a demo shop

For work on a client of the API. It needs Docker, Rust, `curl` and `jq`, on macOS or Linux.

```
dev/api.sh
dev/api.sh --reset
```

It runs the API of this checkout on `http://127.0.0.1:8080` with its own PostgreSQL on port 15432, both on localhost only, and shows its log until Ctrl-C, which stops both and keeps the data. Every run prints a new enrolment code for a till and the PINs of the manager and the cashier. `--reset` deletes the data first, and a shop of an older version of the script needs it once.

Sign in to the back office as `owner@example.com` with the password `password123`. The first run makes this shop, with sales of the 28 days up to that moment:

- Two outlets, of which `Outlet Pusat` has `PUSAT` as the front part of its receipt numbers. A till in each, with an open shift, and a revoked till. Two managers, one with a pending invitation, and two cashiers.
- About 560 sales in every kind of payment, with discounts, an offer, modifiers, services and PBJT. Refunds, shifts with cash records and small cash differences, and expenses.
- Products, recipes, goods in, waste, a stock count and items that are low in stock.
- A trial that ends in 10 days, with an open invoice. Every run moves both dates.

`dev/shop.sh` makes the shop through the API, and `dev/till.jq` writes what its tills pushed.

`LUMIO_DEV_PORT`, `LUMIO_DEV_DB_PORT` and `LUMIO_DEV_WEB_ORIGIN` change the two ports and the web origin, `http://localhost:5173` by default. No other `LUMIO_` variable of the shell reaches the API, and no photo storage, mail or push is set up.

## Deploy

The systemd units, the Caddy site, the PostgreSQL, pgBackRest and fail2ban settings and the deploy scripts for the one VM are in `deploy/`. `docs/runbook.md` sets up the VM and covers deploy, rollback, backups, restore and alerts. CI builds the release tarball on every push to `main` and runs a restore drill on every pull request (`deploy/drill/run.sh` runs it on a machine with Docker).

## Test

```
cargo test
```

The database tests start one `postgres:18.7` container for the whole run, give each test its own database in it and drop the database when the test ends, so Docker must be running.
The container removes itself a few seconds after the test process ends, also when it is killed.
CI also checks formatting, lints and dependencies, as `.github/workflows/ci.yml` lists.

## Load test

`examples/push_backlog` makes several tills come back after 7 days offline and push about 3,500 sales each through the real routes. It reports the drain time, the peak memory of the API and what the owner's reads and stock receipts waited. It also sends the largest sale and the largest batch the contract allows while another till and the owner use the same outlet. It needs Docker and `taskset` and `setpriv` from util-linux, so Linux only. It runs the API and PostgreSQL on two cores with PostgreSQL limited to 2,816 MiB, which is a stand-in for the 4 GB VM and not the VM. Run it under a memory cap, and read the pass lines at its end. A line that fails, or a row that differs from what the tills sent, makes it exit 1.

```
cargo build --release --locked --bin lumio-api --example push_backlog && taskset -c 2-15 target/release/examples/push_backlog --devices 5 --sales 3500
```

The `taskset` keeps the example off CPUs 0 and 1, which the API and PostgreSQL use. Name the CPUs that exist on the machine. `--devices` is the number of tills that drain together, 1 to 15, and `--sales` the sales of each, 1 to 10,000. Both default to the values above. The results are in `docs/stack.md`, layer 3. `--devices 15 --sales 500` checks how fairly the tills share the places of the push, by the spread of their finish times and the longest wait of one batch. Run it again after a change to `src/api/sync/budget.rs` or to what a push writes.

Ctrl-C and SIGTERM stop the API and remove the container. After SIGKILL the kernel stops the API, and the container stops itself after 2 hours, or `docker rm -f` removes it at once.

## OpenAPI

`openapi.json` is the route reference. The service also serves it at `GET /openapi.json`.
Every body except `GET /openapi.json`, the CSV file of `exportReport` and the event stream of `streamOwnerDashboard` has the fields `success`, `message`, `meta`, `errors` and `result`. Error codes have the form `E-<dd><nnnn>`: `dd` is the feature block (`10` is shared) and `nnnn` a serial.
`openapi.json` is generated. After changing a route or a schema, regenerate and commit it:

```
cargo run --example openapi > openapi.json
```

A test fails when the committed file differs from the generated one.

`GET /docs` on the API host shows the same spec as a Scalar page. Caddy serves it from `deploy/docs/index.html`, so it is no route of the API and not in `openapi.json`. To use a new Scalar version, change the version in the `src` URL of the script tag and the `integrity` value of that tag in the page (`curl -fsSL <src URL> | openssl dgst -sha384 -binary | openssl base64 -A`, written as `sha384-...`). If the inline script changes, set its new sha256 in the `Content-Security-Policy` of `deploy/caddy/Caddyfile`: the `deploy-files` job fails with the value to use.
