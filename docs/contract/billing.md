# Billing and subscription contract draft

Release 1. Design draft for the owner to review. No code is written. Paths use the prefix `/api` (team item 22, working default, the owner still confirms it with `lumio-web` O3). Error codes use block `12` (billing).

## Scope

- One subscription per tenant, priced per outlet, paid monthly or yearly, one plan with everything included. Basis: owner decision of 10 December 2026 (Q5).
- A 30-day trial and no free tier. Basis: owner decision of 10 December 2026 (Q4a).
- A lapse goes to a grace period, then to read-only: selling is blocked, reports and export stay available. The two lengths are not confirmed and this draft picks none. Basis: owner decision of 10 December 2026 (Q4b), lengths open (Q4b in `docs/open-questions.md`, "Details in decided answers that the owner has not confirmed").
- The decision blocks selling in `read_only` and says nothing about the grace period. Which writes besides selling a `read_only` tenant may still do is the owner question N5 below. This area owns it and every other area cites it. The billing operations of this area (`getSubscriptionStatus`, `getSubscription`, `getBillingPlan`, `updateSubscriptionInterval`, `listInvoices`, `getInvoice`) stay available in `read_only`, so a lapsed tenant can act on its own subscription and return to `active`. They are on the allow-list in N5.
- Every client learns the subscription state, the cashier device included. The state carries no price and no link to a payment page. Basis: `docs/research/client-needs.md`, "Subscription state"; Google Play rule in `docs/research/indonesia-payments-and-tax.md`. The shape of the read is a proposal.
- Billing happens on the web only, never in the Android apps. Basis: owner decision of 10 December 2026 (Q6). Proposal: billing routes refuse a caller that does not hold a back-office web session.
- Invoices are designed so PPN can be switched on later. Lumio is not PKP yet. Basis: owner decision of 10 December 2026 (Q7). The field layout is a proposal.
- Tenants pay the subscription by bank transfer to Lumio, and Lumio staff mark the invoice paid. There is no payment gateway. Basis: owner decision of 18 December 2026 (C7). Marking an invoice paid is an action of Lumio staff, who are not tenant users. How they do it is question N1. This draft designs no payment operation and no platform sign-in.
- An outlet added in the middle of a billing period is billed pro rata on the next invoice. Basis: owner decision of 18 December 2026 (C23). The day-count rule, the invoice lines and what happens when an outlet is removed are proposals (N6, N14).
- Add-ons switched on by platform staff (payment gateway, digital receipts) wait for phase 2. Nothing in release 1 depends on them (`client-needs.md`, "Add-ons switched on by platform staff"), so this draft has no add-on schema or operation.

## Resources

All timestamps are `string`, `format: date-time`, UTC. Ids are `string`, `format: uuid`. Money is a JSON integer, `format: int64`, whole rupiah (team item 18, working default). A rate is a percent written as a decimal string, for example `"11"` or `"11.5"`, with pattern `^[0-9]{1,2}(\.[0-9]{1,2})?$`, like every other rate in the contract. Every response is the envelope with the data in `result`.

### SubscriptionStatus

What any signed-in client needs to know. No prices, no links. This is the one schema that the sync pull (`SyncDeviceState`) and the session responses embed (those areas place it).

| Field | Type and format | Required or nullable | Constraints | Meaning |
|---|---|---|---|---|
| `state` | string, enum `SubscriptionState` | required | see below | Where the tenant is in the subscription life. |
| `sellingAllowed` | boolean | required | | The subscription's answer to "may a cashier start a sale". It covers the subscription only. A device can still be locked or revoked, which the sync area reports as `deviceSellingAllowed`. Clients read this flag and never derive it from `state`. |
| `stateEndsAt` | string, date-time | nullable | | When the current state ends unless the tenant pays: end of trial, end of paid period or end of grace. `null` in `read_only`. |
| `changedAt` | string, date-time | required | | When the state last changed. |

`SubscriptionState` values and what each means for selling:

- `trial`: the 30-day trial runs. `sellingAllowed` is `true`. It ends in `active` when Lumio staff mark the first invoice paid, and otherwise in `grace` (N11).
- `active`: a paid period runs. `sellingAllowed` is `true`.
- `grace`: the paid period ended unpaid. The length is Q4b. The decision blocks selling at `read_only` and names no block for grace, so `sellingAllowed` here carries the owner's answer to N4. Until N4 is answered, a client reads the flag and assumes nothing.
- `read_only`: `sellingAllowed` is `false`. Selling is blocked. Reports and export stay available. Sales already made on a device still upload (sync area, O7). Which other writes stay open is N5. The billing operations stay open.

Marking an invoice paid is what moves a tenant from `trial`, `grace` or `read_only` to `active`, with a new paid period (N12). A tenant cannot mark its own invoice paid, because no route does it.

When the 30-day trial ends unpaid, which state follows is N11.

### Subscription

The tenant's subscription as the web back office shows it. Web only.

| Field | Type and format | Required or nullable | Constraints | Meaning |
|---|---|---|---|---|
| `status` | `SubscriptionStatus` | required | | The part every client sees. |
| `billingInterval` | string, enum `BillingInterval` | nullable | `monthly`, `yearly` | `monthly`: billed each month. `yearly`: billed each year. `null` during a trial that no one has converted. |
| `trialEndsAt` | string, date-time | required | | End of the 30-day trial. Set at tenant creation (proposal, the sign-up area creates the tenant). |
| `currentPeriodStart` | string, date-time | nullable | | Start of the paid period. `null` before the first payment. |
| `currentPeriodEnd` | string, date-time | nullable | | End of the paid period. `null` before the first payment. |
| `graceEndsAt` | string, date-time | nullable | | End of the grace period. `null` unless `state` is `grace`. |
| `billableOutlets` | integer | required | minimum 0 | Outlets counted for the price of the current period. Counting rule is new question N6. An outlet added mid-period is billed pro rata on the next invoice and is not a separate state here. |
| `deletionScheduledAt` | string, date-time | nullable | | When a lapsed tenant's data is deleted. `null` unless `state` is `read_only`. Waits on Q4b (12-month retention not confirmed). |

### PlanPrice

Prices of the one plan. Web only, never sent to a bearer-token caller.

| Field | Type and format | Required or nullable | Constraints | Meaning |
|---|---|---|---|---|
| `monthlyPerOutlet` | integer, int64 | required | minimum 0 | Rupiah per outlet for one month. |
| `yearlyPerOutlet` | integer, int64 | required | minimum 0 | Rupiah per outlet for one year. |
| `taxMode` | string, enum `InvoiceTaxMode` | required | `none`, `ppn` | `none`: prices carry no PPN. `ppn`: PPN is added on top. Always `none` until Lumio is PKP. |
| `taxRatePercent` | string, decimal | nullable | pattern above | PPN rate as a percent. `null` when `taxMode` is `none`. The rate value is not chosen here. |

The amounts are not decided (new question N3). Examples in the final contract are illustrative.

### Invoice

An invoice for one paid period. Created by a background job, never by a request (proposal). The job also voids and reissues an open invoice (see "Invoice status transitions"). Paid by bank transfer, then marked paid by Lumio staff (owner decision of 18 December 2026).

| Field | Type and format | Required or nullable | Constraints | Meaning |
|---|---|---|---|---|
| `id` | uuid | required | | Invoice id. |
| `number` | string | required | max length 32 | Human invoice number. Format and gap rules are new question N7. |
| `status` | string, enum `InvoiceStatus` | required | `open`, `paid`, `void` | `open`: issued, not paid. `paid`: paid in full. `void`: cancelled and replaced by a new invoice, kept for the record, never paid. |
| `billingInterval` | `BillingInterval` | required | | Interval the invoice covers. |
| `periodStart` | date-time | required | | First instant the invoice covers. |
| `periodEnd` | date-time | required | | End of the covered period. |
| `issuedAt` | date-time | required | | When the invoice was issued. |
| `dueAt` | date-time | required | | When payment is due. Equals the end of the paid period before it. |
| `paidAt` | date-time | nullable | | When the transfer was received, as Lumio staff enter it when they mark the invoice paid. `null` unless `status` is `paid`. How they do it is N1. |
| `paymentReference` | string | nullable | max length 64 | Bank reference or note that staff entered when they marked it paid. `null` unless `status` is `paid`. Proposal (N1). |
| `transfer` | `InvoiceTransfer` | nullable | | What to transfer and where. `null` unless `status` is `open`. Proposal (N13). |
| `lines` | array of `InvoiceLine` | required | min items 1 | The charges: one `outlet_period` line for the period the invoice covers, and one `outlet_pro_rata` line for each outlet added in the middle of an earlier period and not billed yet. |
| `subtotal` | integer, int64 | required | | Sum of the lines in rupiah, before tax. |
| `taxMode` | `InvoiceTaxMode` | required | | Tax mode frozen when the invoice was issued. |
| `taxRatePercent` | string, decimal | nullable | pattern above | Rate frozen at issue. `null` when `taxMode` is `none`. |
| `taxBase` | integer, int64 | nullable | | Amount PPN is computed on. `null` when `taxMode` is `none`. |
| `taxAmount` | integer, int64 | required | minimum 0 | PPN in rupiah. `0` when `taxMode` is `none`. |
| `total` | integer, int64 | required | | `subtotal` plus `taxAmount`. |
| `buyerName` | string | required | | Tenant or legal entity name frozen at issue. |
| `buyerTaxId` | string | nullable | | Buyer tax number frozen at issue. `null` when none is on file. Source of the value is N8. |

Tax fields exist from the first invoice with `taxMode` `none`, so switching PPN on later adds no field and changes no client. A past invoice never changes after issue, except that marking it paid sets `status`, `paidAt` and `paymentReference` and clears `transfer`, and voiding it sets `status` to `void` and clears `transfer`.

An outlet added in the middle of a billing period is billed pro rata on the next invoice (owner decision of 18 December 2026). That invoice carries an `outlet_pro_rata` line for it next to the regular line. Proposal (N14): the line counts whole days in the outlet's time zone, from the later of the day the outlet was added and the start of the first paid period, to the earlier of the day the outlet was archived and the invoice's `periodStart`. An outlet added during the trial has no pro rata line. An outlet that is removed mid-period is N6.

### Invoice status transitions

Proposal (N12, N14). `open` is the only state that changes.

| From | To | When |
|---|---|---|
| `open` | `paid` | Lumio staff mark it paid after the transfer arrives (N1). |
| `open` | `void` | `updateSubscriptionInterval` is called while the invoice is open. A new invoice is issued for the new interval. |
| `open` | `void` | An outlet is added or archived, or the interval changes, before the invoice's `periodStart`. A new invoice is issued with the new lines. |
| `open` | `void` | The invoice is paid while the subscription is `read_only`. It is voided at payment, and a new invoice runs from the payment date. |

`paid` and `void` are final. A `void` invoice is kept in `listInvoices` and `getInvoice`, and no state changes on it. An invoice paid while the subscription is `trial`, `active` or in `grace` starts its period at the end of the previous period, the end of the trial for a trial (N12).

### InvoiceTransfer

What a tenant needs to pay an open invoice by bank transfer. Web only, like every billing route. Proposal (N13).

| Field | Type and format | Required or nullable | Constraints | Meaning |
|---|---|---|---|---|
| `bankName` | string | required | max length 100 | Bank of Lumio's account. |
| `accountNumber` | string | required | max length 40 | Lumio's account number. |
| `accountHolder` | string | required | max length 100 | Name on the account. |
| `reference` | string | required | max length 32 | Text the tenant writes in the transfer note so staff can match it: the invoice `number`. |

The amount to transfer is the invoice `total`.

### InvoiceLineKind (enum)

- `outlet_period`: the outlets counted for the period the invoice covers.
- `outlet_pro_rata`: one outlet added in the middle of an earlier period, for the whole days from `coveredFrom` to `coveredTo`. An outlet added during the trial has none. Owner decision of 18 December 2026 (C23). The day-count rule is N14.

### InvoiceLine

| Field | Type and format | Required or nullable | Constraints | Meaning |
|---|---|---|---|---|
| `kind` | string, enum `InvoiceLineKind` | required | | What the line charges. |
| `description` | string | required | max length 200 | Line text, English. Clients translate nothing here. A pro rata line names the outlet and the number of days. |
| `quantity` | integer | required | minimum 1 | Number of outlets. 1 for `outlet_pro_rata`. |
| `unitAmount` | integer, int64 | required | minimum 0 | Rupiah per outlet for the period, or for the days of a pro rata line. |
| `amount` | integer, int64 | required | minimum 0 | `quantity` times `unitAmount`. |
| `coveredFrom` | string, date-time | nullable | | Start of the first day a pro rata line covers, in the outlet's time zone: the later of the day the outlet was added and the start of the first paid period. `null` for `outlet_period`. |
| `coveredTo` | string, date-time | nullable | | End of the days a pro rata line covers: the earlier of the day the outlet was archived and the invoice's `periodStart`. `null` for `outlet_period`. |

### SubscriptionIntervalUpdate (request body)

| Field | Type and format | Required or nullable | Constraints | Meaning |
|---|---|---|---|---|
| `billingInterval` | `BillingInterval` | required | | Interval for the next invoice. |

## Operations

Credentials used below: **web session** is the back-office cookie session with the CSRF header on unsafe methods (team items 3 and 23). **Bearer** is a device or owner-app access token (identity area). Permission names `billing.view` and `billing.manage` follow the `<area>.<action>` rule and wait on the roles first slice (O1).

### getSubscriptionStatus

- Method and path: `GET /api/subscription/status`
- Tag: `billing`
- Caller: web back office, owner app, cashier device.
- Auth and permission: any valid web session or bearer token of the tenant. No permission beyond being signed in. A lapsed tenant may call it. A device past its 7-day lock may call it, because it still pulls and pushes with its credential (sync area). A revoked device credential gets 403: it is accepted by `pushOperations` only.
- Request: no parameters.
- Response: 200, `result` is `SubscriptionStatus`.
- Errors: 401 block 11 when there is no valid credential. 500 `E-100001`, 503 `E-100004`.
- Rules: the same object is embedded in the sync pull response (`SyncDeviceState`) and in the sign-in and current-session responses, so a client needs no extra call (those areas decide the placement). A device stores the last value it saw. A device that cannot reach the server keeps its last value until the 7-day offline lock stops it. Unsynced sales on a device are always accepted on push, including from a `read_only` tenant: selling is blocked, upload is not (`client-needs.md`, "Pushes from blocked devices", assessment). What a blocked device may push beyond sales is O7. The server never sends text, prices or links. The Android apps show a fixed "contact the administrator" message.
- Status: Proposal. Waits on Q4b (lengths), N4 (selling in grace), N11, O7, O1.

### getSubscription

- Method and path: `GET /api/subscription`
- Tag: `billing`
- Caller: web back office.
- Auth and permission: web session, permission `billing.view`. A bearer token gets 403 `E-120001`.
- Request: no parameters.
- Response: 200, `result` is `Subscription`.
- Errors: 401 block 11. 403 block 11 when the role lacks `billing.view`. 403 `E-120001` when the caller is not a web session. 500, 503.
- Rules: works in every state, including `read_only`, so the owner can see what to pay.
- Status: Proposal. Waits on O1, Q4b, N6. The pro rata billing of an added outlet is Decided (owner decision of 18 December 2026).

### getBillingPlan

- Method and path: `GET /api/billing/plan`
- Tag: `billing`
- Caller: web back office.
- Auth and permission: web session, permission `billing.view`. Bearer callers get 403 `E-120001`, so no Android app can show a price (Q6, Google Play rule).
- Request: no parameters.
- Response: 200, `result` is `PlanPrice`.
- Errors: as `getSubscription`.
- Rules: works in `read_only`. One plan only. No add-on prices, because add-ons are phase 2.
- Status: Proposal. Waits on N3 (price amounts), O1.

### updateSubscriptionInterval

- Method and path: `PATCH /api/subscription`
- Tag: `billing`
- Caller: web back office.
- Auth and permission: web session, permission `billing.manage`.
- Request: body `SubscriptionIntervalUpdate`.
- Response: 200, `result` is `Subscription`.
- Errors: 400 shared block 10 code, not assigned yet (bad body), with `field` `billingInterval`. 401, 403 block 11. 403 `E-120001`. 500, 503.
- Rules: works in `read_only`, so a lapsed tenant can still change what its next invoice covers. Sets the interval for the next invoice and changes no state. While an invoice is open, it is voided and reissued for the new interval (see "Invoice status transitions"). Paid and void invoices never change. Moving a tenant to `active` happens only when Lumio staff mark an invoice paid (N1), never here. Idempotent: the same body twice gives the same result. This route stays open in `read_only` as a proposal, because billing is how a lapsed tenant leaves that state. It is the one write this draft opens, and it is not in the N5 list. Cancelling a subscription has no operation here (new question N9).
- Status: Proposal. Waits on N9, O1.

### listInvoices

- Method and path: `GET /api/invoices`
- Tag: `billing`
- Caller: web back office.
- Auth and permission: web session, permission `billing.view`.
- Request: query `status` (optional, `InvoiceStatus`), `page` (integer, minimum 1), `pageSize` (integer, 1 to 200), `sort` (`issuedAt` or `-issuedAt`, default `-issuedAt`).
- Response: 200, `result` is an array of `Invoice`. Offset paging with `meta.page`, `meta.pageSize` and `meta.total`, because the list is bounded (team item 20, working default; the field names are a team point inside item 20).
- Errors: 400 shared block 10 code, not assigned yet (invalid query), for a bad query value. 401, 403 block 11. 403 `E-120001`. 500, 503.
- Rules: only the caller's tenant (row-level security). Works in `read_only`.
- Status: Working default for paging (team item 20), Proposal for the rest. Waits on O1, N7.

### getInvoice

- Method and path: `GET /api/invoices/{invoiceId}`
- Tag: `billing`
- Caller: web back office.
- Auth and permission: web session, permission `billing.view`.
- Request: path `invoiceId` (uuid).
- Response: 200, `result` is `Invoice`.
- Errors: 404 `E-120002` when the invoice does not exist for this tenant. 401, 403 block 11. 403 `E-120001`. 500, 503.
- Rules: works in `read_only`, so a lapsed tenant can see what to transfer. Returns the invoice as issued, never recomputed, with `transfer` while it is open. A PDF or print layout is new question N10.
- Status: Decided for payment by bank transfer marked paid by Lumio staff, and for pro rata billing of an outlet added mid-period (owner decision of 18 December 2026). Proposal for the rest. Waits on O1, N1, N7, N10, N12, N13, N14.

### Operations that do not exist in this draft

- No operation marks an invoice paid. Lumio staff do it outside this HTTP contract (N1). A tenant can pay but cannot mark its own invoice paid.
- No platform sign-in and no platform route exist in release 1.
- No operation creates an invoice: a background job issues it (apalis, team item 6). When it issues the first one is N12.
- No operation changes the subscription state by hand, for example a trial extension. The docs say the state changes only through billing (`client-needs.md`).
- No add-on operation. Platform staff add-ons wait for phase 2, together with the platform credential and the support process.

### Mark invoice paid (Lumio staff, not an HTTP operation)

Owner decision of 18 December 2026 (C7): Lumio staff mark the invoice paid after the transfer arrives. No source defines a platform sign-in, so this draft adds no route for it. How staff do it is N1. Proposal for what the action does, whichever way it is done:

- Input: the invoice number, the date the transfer was received (`paidAt`) and an optional bank reference (`paymentReference`).
- It checks that the invoice is `open` and writes an audit row naming the staff member, in one transaction.
- It sets `status` to `paid`, `paidAt` and `paymentReference`, and clears `transfer`.
- It starts the paid period it covers and moves the subscription to `active` (N12): it sets `currentPeriodStart` and `currentPeriodEnd`, clears `graceEndsAt` and `deletionScheduledAt`, and stamps `changedAt`. This is how a tenant leaves `trial`, `grace` or `read_only`. A payment while the subscription is `trial`, `active` or in `grace` starts the period at the end of the previous period. A payment in `read_only` voids the invoice at payment, and a new invoice runs from the payment date.
- Devices and the back office learn the new `SubscriptionStatus` at their next pull or request. A tenant in `read_only` can sell again from then.

### Errors added by this area

Block `12`. Each needs a line in the `ApiError` doc comment.

| Code | Status | When |
|---|---|---|
| `E-120001` | 403 | A billing route is called with a bearer token. Billing is web only. |
| `E-120002` | 404 | The invoice does not exist for this tenant. |

The refusal of a back-office write because the tenant is `read_only` is a shared block 10 code, not assigned yet. Every area that writes uses it, and the sync area never uses it to refuse a sale. Which writes it covers is N5. Unknown path 404 and wrong method 405 stay `E-100002` and `E-100003`.

## Open questions

| Id | Question | Who decides | Operations that wait |
|---|---|---|---|
| Q4b | How long is the grace period, and how long is data kept after read-only? The 7 days and 12 months in the option text are not confirmed. | Owner | getSubscriptionStatus, getSubscription |
| O1 | Review the first slice of billing: the read shape, the permission names, the invoice fields. | Owner | all |
| O7 | What may a blocked device still push beyond sales, and what happens to its open shift? An owner question in `docs/open-questions.md` that this draft does not own. The sync and shifts drafts wait on it too. | Owner | getSubscriptionStatus |
| N1 (new) | How do Lumio staff mark an invoice paid? Option A: an operator command run on the server, outside the HTTP contract, run by named staff, with an audit row. Option B: an HTTP operation behind a platform credential, which would also have to be designed (a platform sign-in, its permission and its audit). Recommendation (assessment): A. It adds no route and no new credential. | Team | invoice `paidAt` and `paymentReference`, the whole state machine |
| N3 (new) | What is the price per outlet per month and per year? Is there a yearly discount? | Owner | getBillingPlan, invoice lines |
| N4 (new) | May a cashier sell during the grace period? The 10 December decision blocks selling at `read_only` and names no block for grace. A reading of it is that grace keeps selling allowed. Does the owner confirm that reading? | Owner | getSubscriptionStatus, `sellingAllowed` in every client |
| N5 (new) | Which writes may a `read_only` tenant still do? See below. | Owner | every write operation of the areas named below |
| N6 (new) | Which outlets count for `billableOutlets`, and what happens when an outlet is removed (archived) in the middle of a period? The addition is decided (pro rata on the next invoice). Proposal: active outlets count, and an archived outlet is billed to the end of its period with no refund and no credit. | Owner to confirm | getSubscription, invoice lines |
| N7 (new) | Invoice number format and whether numbers may have gaps. | Team | listInvoices, getInvoice |
| N8 (new) | Where do the buyer name and tax number on an invoice come from: the tenant or the optional legal entity? | Team | getInvoice |
| N9 (new) | Can a tenant cancel, and what happens at the end of the paid period after cancelling? | Owner | updateSubscriptionInterval |
| N10 (new) | Does the web back office need a PDF of an invoice from the API, or does it print from the JSON? | Team | getInvoice |
| N11 (new) | When the 30-day trial ends unpaid, does the tenant go to grace or straight to `read_only`? Q4b speaks of a lapse, not of the trial. | Owner | getSubscriptionStatus |
| N12 (new) | When is an invoice issued, which interval does the first one use when the tenant chose none, where does a paid period start when payment arrives, and what voids an invoice? Proposal (C102): issued 14 days before the trial or period ends, monthly when no interval was chosen. An invoice paid while the subscription is `active` or in `grace` starts its period at the end of the previous period. An invoice paid in `read_only` is voided at payment and a new one runs from the payment date. An outlet added, an outlet archived or an interval change before `periodStart` voids the open invoice and reissues it. | Owner to confirm, because it sets what a tenant pays | invoice `dueAt`, `Subscription` period fields, the state machine, `updateSubscriptionInterval` |
| N13 (new) | Where do the bank details on an open invoice come from? Proposal: server configuration, one account of Lumio for every tenant, and the transfer reference is the invoice number. The account goes on the launch checklist. | Team | getInvoice, `InvoiceTransfer` |
| N14 (new) | How are the days of a pro rata line counted? Proposal (C104): whole days in the outlet's time zone. `coveredFrom` is the later of the day the outlet was added and the start of the first paid period. `coveredTo` is the earlier of the day the outlet was archived and `periodStart`. An outlet added during the trial has no pro rata line. The amount is the per-outlet price of the interval times the days over the days of the period it was added in, rounded half up to whole rupiah (team item 18). | Owner to confirm, because it sets what a tenant pays | getInvoice, invoice lines |
| Item 3, 22, 23 | Web session, path prefix, cookie and CSRF contract. | Team (owner confirms the prefix) | every web operation |
| Item 20 | Names of the paging fields in `meta`. | Team | listInvoices |

### N5 in full

Decided on 10 December 2026: when a tenant is in `read_only`, selling is blocked, and reports and export stay available. Nothing says what else a `read_only` tenant may do. Sales already made on a device still upload, so no sale is lost (sync area, assessment).

Question for the owner: when a tenant is `read_only`, which writes may it still do?

Proposed answer (assessment, row C1 of the questions file): a read-only tenant keeps

- reads, reports and export,
- the device ops that close what selling left open (O7), and
- security actions: revoke a device, deactivate or lock a staff member, and
- billing operations: `getSubscriptionStatus`, `getSubscription`, `getBillingPlan`, `updateSubscriptionInterval`, `listInvoices` and `getInvoice`, so the tenant can see what to pay and choose its interval.

Every other back-office write is refused, refunds included, whether made in the back office or in the cashier app. The owner dashboard and push alerts stay, as reads. The refused writes are:

- Catalogue: add or edit items, categories, modifiers, recipes.
- Stock: adjustments, counts, waste, receiving stock.
- Selling settings: tenders, discounts, tax rates, receipt text.
- Sales and refunds: refund an earlier sale. Sales-refunds draft question R6.
- Shifts: force-close a shift from the back office.
- Staff: add or edit staff, reset a PIN.
- Devices: enrol a new device.
- Roles: edit roles and permissions.
- Outlets: add, edit or remove an outlet. This also changes the number of billable outlets (N6).

If the owner says no, the writes the owner names join the allow-list. It is one rule.

What waits: every write operation in the catalogue, stock, selling settings, sales and refunds, shifts, staff, devices, roles and outlets areas. Each of those drafts cites this question and holds its own write operations until it is answered. Until then the refusal is one shared block 10 code, not assigned yet.

## Overlaps

- `SubscriptionStatus` is embedded in the sync pull as part of `SyncDeviceState` (sync area), and in sign-in and current-session responses (auth area). One schema, defined here. The sync area renames its own device-level flag to `deviceSellingAllowed`, so the two flags never share a name.
- The read-only refusal is a shared block 10 code, not assigned yet. Back-office writes in every other area use it once N5 is answered. The sync area owns what a blocked device may push (O7), and ingest never refuses a sale with it.
- The permissions `billing.view` and `billing.manage` belong to the roles area. The Owner template presumably holds both, and the roles area decides the other templates.
- Tenant creation sets `trialEndsAt` and the first `trial` state. The sign-up area performs it.
- The number of billable outlets comes from the outlets area. Creating an outlet adds a pro rata line to the next invoice (owner decision of 18 December 2026, N14). Removing one is N6.
- Export and reports stay available in `read_only`. The reports area owns those operations. This draft only states that they are not blocked.
- Phase 2 add-ons (payment gateway, digital receipts), their platform credential and the support process have no place in release 1. They return when phase 2 is planned.
