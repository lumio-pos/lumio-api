# Billing and subscription contract draft

Release 1, built, except "Extension and suspension" and the field `suspendedAt` (LUM-357). Paths, envelope, shared failures, paging and money follow [conventions.md](conventions.md). Error codes use block `12` (billing).

## Scope

- One subscription per tenant, priced per outlet, paid monthly or yearly, one plan with everything included. Basis: owner decision of 10 December 2026.
- A 30-day trial and no free tier. Basis: owner decision of 10 December 2026.
- A lapse goes to a grace period, then to read-only: selling is blocked, reports and export stay available. Basis: owner decision of 10 December 2026. Proposal (Q4b): grace lasts 7 days and data is kept 12 months after read-only starts.
- In `read_only`, back-office writes are refused except the allow-list of [conventions.md](conventions.md), "Read-only tenant". The billing operations of this area are on it. So is `createOutlet` while the tenant has no active outlet (LUM-110).
- Every client learns the subscription state, the cashier device included. The state carries no price and no link to a payment page. Basis: `docs/research/client-needs.md`, "Subscription state"; Google Play rule in `docs/research/indonesia-payments-and-tax.md`. The shape of the read is a proposal.
- Billing happens on the web only, never in the Android apps. Basis: owner decision of 10 December 2026. Proposal: billing routes refuse a caller that does not hold a back-office web session.
- Invoices are designed so PPN can be switched on later. Lumio is not PKP yet. Basis: owner decision of 10 December 2026. The field layout is a proposal.
- Tenants pay the subscription by bank transfer to Lumio, and Lumio staff mark the invoice paid. There is no payment gateway. Basis: owner decision of 18 December 2026. Lumio staff are not tenant users. This draft designs no payment operation. The sign-in of Lumio staff is in `platform.md`.
- An outlet added in the middle of a billing period is billed pro rata on the next invoice. Basis: owner decision of 18 December 2026. The day-count rule is under "InvoiceLine".
- Add-ons switched on by platform staff (payment gateway, digital receipts) wait for phase 2. This draft has no add-on schema or operation.

## Resources

All timestamps are `string`, `format: date-time`, UTC. Ids are `string`, `format: uuid`. Money fields are whole rupiah, `format: int64`. A rate is a percent decimal string with pattern `^[0-9]{1,2}(\.[0-9]{1,2})?$`. See [conventions.md](conventions.md), "Money, quantities, dates and names".

### SubscriptionStatus

What any signed-in client needs to know. No prices, no links. The sync pull (`SyncDeviceState`) and the session responses embed this schema.

| Field | Type and format | Required or nullable | Constraints | Meaning |
|---|---|---|---|---|
| `state` | string, enum `SubscriptionState` | required | see below | Where the tenant is in the subscription life. |
| `sellingAllowed` | boolean | required | | The subscription's answer to "may a cashier start a sale". It covers the subscription only. A device can still be locked or revoked, see `deviceSellingAllowed` (revoked) and `offlineLockAt` (locked) in `sync.md`, "SyncDeviceState". Clients read this flag and never derive it from `state`. |
| `stateEndsAt` | string, date-time | nullable | | When the current state ends unless the tenant pays: end of trial, end of paid period or end of grace. `null` in `read_only`. |
| `changedAt` | string, date-time | required | | When the state last changed. After a suspension ends it is the instant that the dates give again, which can be earlier than before. |
| `suspendedAt` | string, date-time | nullable | | When Lumio staff suspended the tenant. `null` while it is not suspended. See "Extension and suspension". Not built yet (LUM-357). |

`SubscriptionState` values and what each means for selling:

- `trial`: the 30-day trial runs. `sellingAllowed` is `true`. Paying the first invoice does not end it: the paid period starts where the trial ends ("Invoice period rule"), so the trial ends in `active` when that invoice is paid, and otherwise in `grace`. Proposal (C37), wording settled by the session on 19 December 2026.
- `active`: a paid period runs. `sellingAllowed` is `true`.
- `grace`: the trial or the paid period ended unpaid. `sellingAllowed` is `true`. Proposal (C36).
- `read_only`: `sellingAllowed` is `false`. Selling is blocked. Reports and export stay available. A device still uploads the sales it already made (sync area).

Marking an invoice paid gives the tenant a new paid period. A tenant in `grace` or `read_only` is `active` from then, unless the period would already be over, which refuses the payment (see "Mark invoice paid"). A tenant in `trial` or `active` keeps that state until the new period starts. `changedAt` of `active` is the start of the current paid run, which a payment while `active` keeps. The state is derived from the stored dates and never stored (settled by the session on 19 December 2026). A tenant cannot mark its own invoice paid: the one route that does it is for Lumio staff (`platform.md`, "markPlatformInvoicePaid").

### Subscription

The tenant's subscription as the web back office shows it. Web only.

| Field | Type and format | Required or nullable | Constraints | Meaning |
|---|---|---|---|---|
| `status` | `SubscriptionStatus` | required | | The part every client sees. |
| `billingInterval` | string, enum `BillingInterval` | nullable | `monthly`, `yearly` | `monthly`: billed each month. `yearly`: billed each year. `null` until the tenant chooses or pays, in any state, and billed monthly until then. |
| `trialEndsAt` | string, date-time | required | | End of the trial. Set at tenant creation by the sign-up area to 30 days later. An extension moves it. |
| `currentPeriodStart` | string, date-time | nullable | | Start of the paid run. A payment made while the state is `active` moves only `currentPeriodEnd`. `null` before the first payment. |
| `currentPeriodEnd` | string, date-time | nullable | | End of the paid period. `null` before the first payment. |
| `graceEndsAt` | string, date-time | nullable | | End of the grace period. `null` unless `state` is `grace`. |
| `billableOutlets` | integer | required | minimum 0 | Outlets that are not archived now. What a period is billed for is on its invoice. Proposal (C105): active outlets count, and an archived outlet is billed to the end of its period with no refund and no credit. An outlet added mid-period is billed pro rata on the next invoice and is not a separate state here. |
| `deletionScheduledAt` | string, date-time | nullable | | When a lapsed tenant's data is deleted. `null` unless `state` is `read_only`, and `null` while the tenant is suspended. A payment before it moves the tenant out of `read_only` and removes it. See "Data retention". Proposal (Q4b). |

### PlanPrice

Prices of the one plan. Web only, never sent to a bearer-token caller.

| Field | Type and format | Required or nullable | Constraints | Meaning |
|---|---|---|---|---|
| `monthlyPerOutlet` | integer, int64 | required | minimum 1 | Rupiah per outlet for one month. |
| `yearlyPerOutlet` | integer, int64 | required | minimum 1 | Rupiah per outlet for one year. |
| `taxMode` | string, enum `InvoiceTaxMode` | required | `none`, `ppn` | `none`: prices carry no PPN. `ppn`: PPN is added on top. Always `none` until Lumio is PKP. |
| `taxRatePercent` | string, decimal | nullable | pattern above | PPN rate as a percent. `null` when `taxMode` is `none`. |

Proposal (C22): the plan stores both prices as data, and `questions.md`, C22, holds the launch amounts. Examples in the final contract are illustrative.

### Invoice

An invoice for one paid period. Issued by an hourly job, or by `updateSubscriptionInterval`. The job also amends an open invoice in place (see "Invoice status transitions"). Paid by bank transfer, then marked paid by Lumio staff (owner decision of 18 December 2026).

| Field | Type and format | Required or nullable | Constraints | Meaning |
|---|---|---|---|---|
| `id` | uuid | required | | Invoice id. |
| `number` | string | required | max length 32 | Human invoice number. Proposal (C65): one platform-wide sequence, gaps allowed, because Lumio is not PKP. |
| `status` | string, enum `InvoiceStatus` | required | `open`, `paid` | `open`: issued, not paid. `paid`: paid in full. |
| `billingInterval` | `BillingInterval` | required | | Interval the invoice covers. |
| `periodStart` | date-time | required | | First instant the invoice covers. |
| `periodEnd` | date-time | required | | End of the covered period. |
| `issuedAt` | date-time | required | | When the invoice was issued. |
| `dueAt` | date-time | required | | When payment is due. Equals the end of the paid period before it. |
| `paidAt` | date-time | nullable | | When the transfer was received, as Lumio staff enter it when they mark the invoice paid. `null` unless `status` is `paid`. |
| `paymentReference` | string | nullable | max length 64 | Bank reference or note that staff entered when they marked it paid. `null` unless `status` is `paid`. |
| `transfer` | `InvoiceTransfer` | nullable | | What to transfer and where. `null` unless `status` is `open`. |
| `lines` | array of `InvoiceLine` | required | min items 1 | The charges: one `outlet_period` line for the period the invoice covers, and one `outlet_pro_rata` line for each outlet added in the middle of an earlier period and not billed yet. |
| `subtotal` | integer, int64 | required | | Sum of the lines in rupiah, before tax. |
| `taxMode` | `InvoiceTaxMode` | required | | Tax mode frozen when the invoice was issued. |
| `taxRatePercent` | string, decimal | nullable | pattern above | Rate frozen at issue. `null` when `taxMode` is `none`. |
| `taxBase` | integer, int64 | nullable | | Amount PPN is computed on. `null` when `taxMode` is `none`. |
| `taxAmount` | integer, int64 | required | minimum 0 | PPN in rupiah. `0` when `taxMode` is `none`. |
| `total` | integer, int64 | required | | `subtotal` plus `taxAmount`. |
| `buyerName` | string | required | | Tenant name frozen at issue. Proposal (C76): from the tenant. |
| `buyerTaxId` | string | nullable | | Buyer tax number frozen at issue. `null` when none is on file. Proposal (C76): from the tenant. |

Tax fields exist from the first invoice with `taxMode` `none`, so switching PPN on later adds no field and changes no client. An invoice never changes after issue, except that an open invoice is amended in place or moved by an extension of the trial ("Invoice period rule" below), and marking it paid sets `status`, `paidAt` and `paymentReference`, clears `transfer` and, in `read_only`, moves `periodStart` and `periodEnd`.

### Invoice status transitions

Proposal (C102). `open` is the only state that changes.

| From | To | When |
|---|---|---|
| `open` | `paid` | Lumio staff mark it paid after the transfer arrives. |

`paid` is final. An invoice is `open` or `paid`, and none is cancelled.

Invoice period rule (Proposal, C102):

- An invoice is issued 14 days before the trial or the paid period ends, for `monthly` when the tenant chose no interval.
- An open invoice is amended in place, keeping its `number` and its transfer `reference`, when an outlet is added or archived before the later of the start of its period and its issue, or when the interval changes before it is paid. Its lines and amount change. A later outlet change does not touch it. A transfer the tenant already made against the `number` still matches it.
- An extension of the trial (not built yet, LUM-357) moves `periodStart` and `dueAt` of the open invoice to the new end of the trial, and `periodEnd` to one interval after it. Its `number`, lines and amount stay.
- Marking an invoice paid always applies to the tenant's open invoice. Paid while the subscription is `trial`, `active` or in `grace`, the period starts at the end of the previous period, which is the end of the trial for a trial. Paid while `read_only`, `periodStart` moves to the later of its old value and midnight in WIB of the payment date, and `periodEnd` follows. Settled by the session on 21 December 2026 (LUM-70).

### InvoiceTransfer

What a tenant needs to pay an open invoice by bank transfer. Web only. Proposal (C101): the bank details come from server configuration, one Lumio account for every tenant, and the account is an input only the owner has (`../open-questions.md`).

| Field | Type and format | Required or nullable | Constraints | Meaning |
|---|---|---|---|---|
| `bankName` | string | required | max length 100 | Bank of Lumio's account. |
| `accountNumber` | string | required | max length 40 | Lumio's account number. |
| `accountHolder` | string | required | max length 100 | Name on the account. |
| `reference` | string | required | max length 32 | Text the tenant writes in the transfer note so staff can match it: the invoice `number`. |

The amount to transfer is the invoice `total`.

### InvoiceLineKind (enum)

- `outlet_period`: the outlets counted for the period the invoice covers.
- `outlet_pro_rata`: one outlet added in the middle of an earlier period, for the whole days from `coveredFrom` to `coveredTo`. The days of the trial are never billed. Owner decision of 18 December 2026.

### InvoiceLine

| Field | Type and format | Required or nullable | Constraints | Meaning |
|---|---|---|---|---|
| `kind` | string, enum `InvoiceLineKind` | required | | What the line charges. |
| `description` | string | required | max length 200 | Line text, English. Clients translate nothing here. A pro rata line names the outlet and the number of days. |
| `quantity` | integer | required | minimum 1 | Number of outlets. 1 for `outlet_pro_rata`. |
| `unitAmount` | integer, int64 | required | minimum 0 | Rupiah per outlet for the period, or for the days of a pro rata line. |
| `amount` | integer, int64 | required | minimum 0 | `quantity` times `unitAmount`. |
| `coveredFrom` | string, date-time | nullable | | Start of the first day a pro rata line covers, 00:00 in the outlet's time zone. `null` for `outlet_period`. |
| `coveredTo` | string, date-time | nullable | | End of the days a pro rata line covers, 00:00 in the outlet's time zone of the day after the last one. `null` for `outlet_period`. |

Pro rata rule (C104, settled by the session on 21 December 2026, LUM-75): an outlet that a paid invoice did not charge for is billed for the whole local days it was open in that paid period. The day it was added counts, the day it was archived and the day the period ends do not. Days are dates in the outlet's current time zone. `coveredFrom` is the later of the day the outlet was added and the start of the paid period, and `coveredTo` is the earlier of the day it was archived and the end of the paid period. The amount is the price per outlet of the paid invoice times the days, over the days of that period, rounded half up to whole rupiah (see [conventions.md](conventions.md), "Money, quantities, dates and names"). Which outlets are owed is worked out by count, in "Settled by the session on 21 December 2026 (LUM-75)" below.

### SubscriptionIntervalUpdate (request body)

| Field | Type and format | Required or nullable | Constraints | Meaning |
|---|---|---|---|---|
| `billingInterval` | `BillingInterval` | required | | Interval for the next invoice. |

## Operations

Every operation here has the tag `billing`. Shared failures (`invalid_body`, `invalid_query`, 401 and a missing permission 403, 500, 503) are in [conventions.md](conventions.md), "Shared failures". All operations work in `read_only` (conventions.md, "Read-only tenant"). Credentials: **web session** is the back-office cookie session with the CSRF header on unsafe methods ([conventions.md](conventions.md), "Credentials and permissions"). **Bearer** is a device or owner-app access token. Permissions are `billing.view` and `billing.manage`. Except `getSubscriptionStatus`, every operation is web only, and a bearer caller gets `E-120001`.

### getSubscriptionStatus

- Method and path: `GET /subscription/status`
- Caller: web back office, owner app, cashier device.
- Permission: any valid web session or bearer token of the tenant, no permission beyond being signed in. A device past its 7-day lock may call it, because it still pulls and pushes with its credential. A revoked device credential gets 403.
- Request: no parameters.
- Response: 200, `result` is `SubscriptionStatus`.
- Rules: the same object is embedded in the sync pull response (`SyncDeviceState`) and in the sign-in and current-session responses, so a client needs no extra call. A device stores the last value it saw and keeps it until the 7-day offline lock stops it. Unsynced sales on a device are always accepted on push, including from a `read_only` tenant: selling is blocked, upload is not. The server never sends text, prices or links. The Android apps show a fixed "contact the administrator" message.
- Status: Proposal.

### getSubscription

- Method and path: `GET /subscription`
- Caller: web back office.
- Permission: web session, `billing.view`.
- Request: no parameters.
- Response: 200, `result` is `Subscription`.
- Errors: `E-120001` (403, bearer caller).
- Rules: works in every state, so the owner can see what to pay.
- Status: Proposal. The pro rata billing of an added outlet is Decided (owner decision of 18 December 2026).

### getBillingPlan

- Method and path: `GET /billing/plan`
- Caller: web back office.
- Permission: web session, `billing.view`.
- Request: no parameters.
- Response: 200, `result` is `PlanPrice`.
- Errors: `E-120001`. No Android app can show a price (Google Play rule).
- Rules: one plan only. No add-on prices, because add-ons are phase 2.
- Status: Proposal.

### updateSubscriptionInterval

- Method and path: `PATCH /subscription`
- Caller: web back office.
- Permission: web session, `billing.manage`.
- Request: body `SubscriptionIntervalUpdate`.
- Response: 200, `result` is `Subscription`.
- Errors: `invalid_body`. `E-120001`. Settled by the session on 21 December 2026 (LUM-69): a missing field, a null or a value other than `monthly` or `yearly` answers `invalid_body` with `field` `_root`, as every other enum in a body does, and not with `field` `billingInterval`.
- Rules: sets the interval for the next invoice and changes no state. While an invoice is open, it is amended in place for the new interval. A paid invoice never changes. Moving a tenant to `active` happens only when Lumio staff mark an invoice paid, never here. Idempotent: the same body twice gives the same result. It stays open in `read_only` because billing is how a lapsed tenant leaves that state. Proposal (C38): no cancel operation, and a tenant that stops paying lapses to grace, then read-only.
- Status: Proposal.

### listInvoices

- Method and path: `GET /invoices`
- Caller: web back office.
- Permission: web session, `billing.view`.
- Request: query `status` (optional, `InvoiceStatus`), `page`, `pageSize`, `sort` (`issuedAt` or `-issuedAt`, default `-issuedAt`).
- Response: 200, `result` is an array of `Invoice`, offset paging (conventions.md, "Paging and sorting"), because the list is bounded.
- Errors: `invalid_query`. `E-120001`.
- Rules: only the caller's tenant (row-level security).
- Status: Proposal.

### getInvoice

- Method and path: `GET /invoices/{invoiceId}`
- Caller: web back office.
- Permission: web session, `billing.view`.
- Request: path `invoiceId` (uuid).
- Response: 200, `result` is `Invoice`.
- Errors: `E-120002` (404). `E-120001`.
- Rules: returns the invoice as issued, never recomputed, with `transfer` while it is open. Proposal (C77): no PDF, the back office prints from the JSON.
- Status: Decided for payment by bank transfer marked paid by Lumio staff, and for pro rata billing of an outlet added mid-period (owner decision of 18 December 2026). Proposal for the rest.

### Operations that do not exist in this draft

- No operation of this file marks an invoice paid. Lumio staff do it with `markPlatformInvoicePaid` (`platform.md`) or with the server command below. A tenant can pay but cannot mark its own invoice paid.
- The sign-in and the routes of Lumio staff are in `platform.md`.
- No operation is made to create an invoice. An hourly job issues and amends invoices (apalis, team item 6), so an outlet change can take an hour to show. `updateSubscriptionInterval` does both at once when the interval changes, so a client reads the invoices again after it.
- No operation of a tenant extends a trial or a grace period, or suspends the tenant. Lumio staff do it with `extendPlatformTenant`, `suspendPlatformTenant` and `unsuspendPlatformTenant` (`platform.md`, not built yet).
- No add-on operation. Platform staff add-ons wait for phase 2, together with the support process.

### Mark invoice paid (Lumio staff)

Owner decision of 18 December 2026: Lumio staff mark the invoice paid after the transfer arrives, in the console or with a command on the server (C66). Both run one SQL function, so the rules of a payment are the same. The input below is that of the command. The console sends `PlatformInvoiceMarkPaid` (`platform.md`), with the total it showed, and another total refuses the payment. What the action does:

- Input: `lumio-admin mark-invoice-paid --invoice <number> --paid-on <YYYY-MM-DD> --staff <name> [--reference <text>]`. `--paid-on` is the date the transfer was received, a WIB date as on an Indonesian bank statement. It cannot be after today in WIB or before the WIB date the invoice was issued. `--staff` is the person who runs the command, 1 to 100 characters. `--reference` is the optional bank reference (`paymentReference`), 1 to 64 characters.
- It checks that the invoice is `open` and writes an audit row naming the staff member, in one transaction. The row goes to `platform_audit`, the log of Lumio staff (`platform.md`, "Audit actions"), which no tenant reads. A paid invoice, an unknown number, a date that does not exist, a date after today, a date before the issue and a date that gives a period that has already ended each refuse the call and write nothing.
- It sets `status` to `paid`, `paidAt` (midnight in WIB of `--paid-on`) and `paymentReference`, and clears `transfer`.
- It starts the paid period under the invoice period rule. In `read_only` it moves the invoice as the invoice period rule says, with `periodEnd` one interval later on the WIB calendar, so a period that starts on the 1st ends on the 1st. Settled by the session on 23 December 2026 (LUM-122). It sets `currentPeriodStart` and `currentPeriodEnd` of the subscription to the period of the invoice, except that a tenant that is `active` keeps its `currentPeriodStart`. The state, `changedAt`, `graceEndsAt` and `deletionScheduledAt` are derived from the stored dates and the time of each request, so nothing else is written.
- An amount received that differs from the invoice `total` is for Lumio staff to settle with the tenant before they mark the invoice paid. The contract holds no partial payment.
- Devices and the back office learn the new `SubscriptionStatus` at their next pull or request. A tenant in `read_only` can sell again from then, unless it is suspended.

### Audit actions

The actions this area writes. The entry shape is `AuditEvent` in `roles.md`.

| Action | Entity type | Written by |
|---|---|---|
| `subscription.update` | `subscription` | `updateSubscriptionInterval` |

`before` and `after` hold `billingInterval`. The same interval again writes no entry. The job that issues and amends invoices writes none: it is not a person, and the issue and the amendment are rows of `invoice` that carry their own dates. The amendment that follows a change of interval is part of the `subscription.update` entry. Settled by the session on 21 December 2026 (LUM-69).

### Settled by the session on 21 December 2026 (LUM-69)

The points below are the session's choices, so the owner can overturn them.

- The job `sync_invoices` runs every hour. It lists the tenants that need work through a function that returns tenant ids only, then does one transaction per tenant, with the subscription row locked first and the open invoice second. A tenant that fails is logged and the run goes on.
- A run stops after 45 seconds and the next run picks up the rest. It lists at most 1000 tenants a run in id order, so a tenant beyond the first 1000 that always need work waits until those are done.
- The function lists a tenant that has an active outlet and either an open invoice that started less than a day ago or has not started, or no invoice for its next start within 14 days. The day after the start is there so that an outlet changed between the last run before the start and the start is counted.
- The start of the next period is the later of the end of the trial and the end of the paid period. An invoice is issued when `now` is at or after that start minus 14 days (336 hours) and no invoice has that start. A job that runs late still issues it, with a `periodStart` in the past. `dueAt` is the start. The end is the start plus one month or one year on the WIB calendar, so a period that starts on the 1st ends on the 1st (settled by the session on 23 December 2026, LUM-122).
- No invoice is issued for a tenant with no active outlet. An open invoice whose outlets are all archived keeps its count, because the tenant is billed for the period it was issued for, and it still takes a change of interval.
- `quantity` is the number of outlets that existed at the quantity instant and were not archived by then. The quantity instant is the later of the start of the period and the moment the invoice was issued, so an invoice that is issued late (the job was down, or the tenant added its first outlet after the trial ended) bills the outlets it was issued with. It never moves after that instant. Before it, an open invoice follows the outlets, and a run in the day after the start still counts the outlets as they were at the start. An outlet that the quantity does not hold is billed pro rata, by count (see "Settled by the session on 21 December 2026 (LUM-75)"), so no outlet is billed twice. An amendment keeps the unit price the invoice was issued with, unless the interval changes, and then it takes the configured price of the new interval. A change of price in the configuration applies only to invoices issued after it.
- Invoice numbers come from one platform-wide sequence that starts at 100001 and has no padding: `INV-100001`. A number is never reused and can skip. After a database restore `db/after_restore.sql` skips 10,000 numbers, so the numbers issued in the lost time are not issued again (Settled by the session on 23 December 2026 (LUM-121)).
- `amount` of a line, `subtotal` and `total` are not stored. They are worked out from `quantity` and `unitAmount`. The tax fields are constants while Lumio is not PKP: `taxMode` `none`, `taxRatePercent` null, `taxBase` null, `taxAmount` 0, `buyerTaxId` null. `InvoiceTaxMode` has one value (`none`) until PPN is built. `InvoiceLineKind` has `outlet_period` and, since LUM-75, `outlet_pro_rata`. `coveredFrom` and `coveredTo` are null on an `outlet_period` line.
- A bearer caller, an owner-app token or a device, gets `E-120001` before the permission is checked. A revoked device gets `E-170005`, as everywhere.
- `billing.manage` is enough to choose the interval in every state, `read_only` included.
- The prices and the bank account come from the configuration only. The rules for the values are in `README.md` and in C22 of `questions.md`.

### Settled by the session on 21 December 2026 (LUM-70)

The points below are the session's choices, so the owner can overturn them.

- The command connects as the role `lumio_operator`, which owns nothing. It executes the `operator_*` functions and reaches the platform tables through column grants, and no table of a tenant. `operator_mark_invoice_paid` is SECURITY DEFINER and works under the tenant of the invoice, like the identity functions. The credential of the role and who runs the command are LUM-72.
- `platform_audit` has the actor and the account, the action, the tenant and its name, the invoice number, the details and the time. It has no row-level security, and no foreign key to the tenant or the account, so a row outlives both. `lumio_operator` can read and add rows and nothing else. `lumio_app` has no grant.
- The function answers with an outcome (`paid`, `not_found`, `not_open`, `total_changed`, `paid_on_in_future`, `paid_on_before_issue` or `period_over`) and does not raise, as the identity functions do. `total_changed` comes only when the caller sends the total it showed, as the console does. The subscription is locked before the invoice, as the job does, so two payments of one invoice run one after the other and the second finds it paid.
- The transfer date is a WIB date, because that is the date a bank statement shows (assessment), and not 00:00 UTC, which would refuse a transfer dated today in WIB from midnight to 07:00.
- Paying in `trial` or `grace` starts the period at the end of the trial or of the last paid period, and paying while `active` extends the run from its end. The state at the time of the call is worked out as the API does, and tests at the exact boundaries keep the two copies of the rule together.
- A `read_only` payment whose date is so old that the period it would start has already ended is refused, because the tenant would stay `read_only` and the job would issue another invoice at once.
- A tenant that never chose an interval gets the one of the invoice it paid, so `getSubscription` shows what it now pays. The job already issued `monthly` for it.
- In `read_only` the moved invoice keeps its line quantity, counted at the old start. The amount the tenant transferred is the amount it showed, so the lines are not counted again.
- A paid invoice and its lines never change. An outlet added after the payment is billed on the next invoice, which the job issues 14 days before the new period ends.

### Settled by the session on 21 December 2026 (LUM-75)

The points below are the session's choices, so the owner can overturn them.

- Which outlets are owed is counted for each paid invoice, not by instant. The quantity of an invoice follows the outlets until it is paid and nothing moves it after, so an outlet added between the last run and an early payment, or after the payment and still before the period ends, is in no quantity. For each paid invoice: the outlets that had at least one whole local day in its period, less the outlets its `outlet_period` line charged, less the outlets that a paid invoice already carries a pro rata line for. The outlets added last are the ones owed. This bills exactly the outlets beyond what the paid invoice charged, whatever instant it was counted at. A read_only payment moves the period of the invoice (LUM-70), and the count uses the moved period.
- An outlet archived during a paid period keeps its place and is not credited, as C105 says. A place that a paid invoice charged for an outlet that was archived before that period started is used by an outlet added later in the period: the tenant paid for that many outlets and had that many.
- The lines go on the tenant's one open invoice, for every paid invoice that ends at or before the open invoice starts. When no invoice is open, the next one writes them. Every run counts every paid invoice again, so a line missed because the job was down is written by the next invoice that is open.
- The lines of the open invoice are worked out again on every run, like the `outlet_period` line. An outlet archived before the covered period ends shortens its line, and a rename or a time zone change shows on it. The lines of a paid invoice are final and are never counted as owed again. No paid invoice covers the trial, so trial days are never billed.
- Days are local dates in the outlet's current time zone, which are the same number in every zone for one period (the offsets are fixed). An outlet with no whole local day in the period, such as one added and archived on one local day or one added on its last local date, neither takes a place in the count nor gets a line. The price and the number of days of the period come from the paid invoice, never from the configuration or from the interval of the open invoice, so a new price or an interval change leaves a pro rata line as it is. An interval change reprices only the `outlet_period` line.
- A line has quantity 1, `unitAmount` the amount for the days, and the description `{outlet name}, {days} of {period days} days`. `outlet_period` is position 1 and the pro rata lines follow, ordered by the start of the paid invoice they cover, then by the day the outlet was added. A line holds the outlet, the paid invoice it covers and the two instants. One outlet has at most one line for a paid invoice.
- An outlet archived before the end of its period is billed to its archive day for the pro rata line, which differs from C105 for an outlet that the quantity already counts and bills to the end of the period (assessment: the contract text says the archive day is the end).
- A tenant with no outlet left gets no invoice (see LUM-69), so pro rata owed from its last paid period is billed only if it adds an outlet again.

### Extension and suspension

Decided by the lead on the owner's behalf on 25 December 2026 (LUM-357). Not built yet. The operations, and who may call them, are in `platform.md`.

Extension of a trial:

- `trialEndsAt` moves, and the first paid period with it ("Invoice period rule").
- A trial whose first invoice is paid cannot be extended, because a paid invoice never changes.

Extension of a grace period:

- Only the end of the grace moves. No invoice changes. A payment that is marked before the new end starts the paid period where the grace began, so the tenant pays for the extra days. One that is marked after it starts at the payment date ("Invoice period rule"), so the extra days were free, as the 7 days are today. The next grace period lasts 7 days again.
- The new end is before the instant one month after the grace began, on the WIB calendar. That is the end of the period that a monthly payment gives, and a payment after it is refused (`platform.md`, `E-700017`). The limit is the same for a tenant that is billed yearly, because it can change its open invoice to monthly at any time.

Suspension:

- A suspension lies over the status that the dates give and changes no date. The tenant gets the `SubscriptionStatus` of `read_only`: `sellingAllowed` is `false` and `stateEndsAt` is `null`. `changedAt` is the start of the suspension, or the end of the grace when that came first. So what `read_only` allows and refuses applies unchanged to the tills, the owner app and the web back office, and a client that does not know `suspendedAt` stops as it does after a lapse.
- A till hears of it at its next pull or push. One that stays offline sells until its 7-day lock. What it pushes later is stored (`sync.md`, "pushOperations", blocked devices), so an open shift can be closed. Its stock records are refused until the suspension ends, as in any `read_only` tenant, and the limits of `stock.md`, "Records that waited", count on.
- The dates run on, and the tenant gets no time back. When the suspension ends, the status is the one that the dates give at that moment.
- Invoices ignore a suspension: they are issued, amended and paid by the dates, so a tenant that was suspended by mistake had an invoice to pay in time. A payment does not end the suspension. When the dates give `read_only` after the suspension, paying is the only way back to selling. That holds after a suspension by mistake too: no operation gives the lost days back. An outlet that closes during a suspension stays on the invoice, because `read_only` refuses `archiveOutlet`. That is accepted: a suspension is short and rare.
- The data is not deleted during a suspension, however long it lasts ("Data retention"). The deletion job leaves a suspended tenant out of its list, so it takes no place of another one.
- A web client shows another text than "pay the invoice" when `suspendedAt` is set. No operation of a tenant returns the reason, or who suspended it.

### Data retention

Settled by the session on 22 December 2026 (LUM-71), so the owner can overturn it. Basis: Q4b (12 months) and `docs/research/data-protection.md` (delete data when it is no longer needed).

- When: 12 months after `read_only` starts, so `deletionScheduledAt` is `changedAt` of `read_only` plus 12 months, counted in UTC. 29 February goes to 28 February in a year that has no 29th. The instant belongs to the deletion: the data of a tenant is due at it, not a moment before. A suspended tenant has no `deletionScheduledAt`. After a suspension it is the later of those 12 months and 30 days after the suspension ended, so the tenant has time to pay or to export (not built yet, LUM-357). The end of the latest suspension is stored with the subscription for this. A tenant that pays earlier leaves `read_only` and has no `deletionScheduledAt`. The date is derived from the stored dates and the time of each request, and is not stored itself.
- What goes: every row of the tenant, its accounts and their sign-ins and reset tokens, its devices, and every photo file. What stays: its invoices and their lines, with no end date, and the `platform_audit` rows, which go 3 years after their time (`platform.md`, "Audit actions"). The invoices are Lumio's own sales records, with Lumio as the seller, and not the tenant's business data (assessment: a seller keeps its invoices for tax and accounting, and the period is not checked here, so no end date is set for them). A kept invoice carries the name the tenant had when it was issued (`buyerName`) and the id and name of an outlet that is gone. The invoices are readable only to the database owner, because no session, device or account of the tenant exists any more. The log is readable to Lumio staff as well.
- An open invoice of a deleted tenant stays open and is never changed. `lumio-admin mark-invoice-paid` answers `not_found` for it, the same as for an unknown number, because the tenant it belongs to has no subscription any more.
- The job `delete_lapsed_tenants` runs every 24 hours, only where photo storage is configured. It lists at most 5 due tenants, in an order that changes with each UTC day, and starts no tenant after 45 seconds. The order is not the due time: a tenant whose delete fails slowly, on the statement timeout or a lock, would otherwise be first every day and use up each run before any other tenant is started. For each tenant it deletes the photo files first, then every row in one transaction with a statement timeout of 10 minutes. A file that is gone already counts as deleted. A failure of the storage or the database leaves the tenant as it is, is logged, and the next run tries again, so a tenant that is stuck shows up as an error in the log every day until someone looks at it. Backups keep the data until they expire (LUM-72).
- The listing and the function use the database clock, so no caller can move what counts as due. The job checks once more with the clock of the API before it deletes files, and the function decides in the end: it checks again under the lock of the subscription and does nothing when the tenant has paid, or was suspended (not built yet, LUM-357), since the listing. A payment or a suspension between the files and the rows costs the tenant its photo files and keeps the tenant. The window is the length of the file deletion.
- The deletion writes one `platform_audit` row with action `tenant.deleted` and actor `system`, with the tenant id.
- No real tenant is due before 8 January 2027: the database refuses a trial end or a period before 1 January 2026.

### Errors of this area

Block `12`.

| Code | Status | When |
|---|---|---|
| `E-120001` | 403 | A billing route is called with a bearer token. Billing is web only. |
| `E-120002` | 404 | The invoice does not exist for this tenant. |

## Open questions

The questions are in [questions.md](questions.md), each with its proposed answer.

| Local id | Row in questions.md |
|---|---|
| Q4b | Q4b |
| O1 | O1.BIL |
| O7 | O7 |
| N1 | C66 |
| N3 | C22 |
| N4 | C36 |
| N5 | C1 |
| N6 | C105 |
| N7 | C65 |
| N8 | C76 |
| N9 | C38 |
| N10 | C77 |
| N11 | C37 |
| N12 | C102 |
| N13 | C101 |
| N14 | C104 |
| Items 3, 20, 22, 23 | Items 3, 20, 22, 23 |
