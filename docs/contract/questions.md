# Release 1 contract: questions and answers

Every question the eight drafts in this folder raise. The six decisions of 18 December 2026 come first, then a proposed answer for each other question, with the conflicts with the four PRDs in YouTrack (LUM-A-29, LUM-A-32, LUM-A-33, LUM-A-34). Source ids: CAT `catalogue.md`, STK `stock.md`, SYN `sync.md`, SHF `shifts-till-close.md`, SEL `selling-settings.md`, SAL `sales-refunds.md`, REP `reports-owner-app.md`, BIL `billing.md`, PRD the four PRDs. Ids O, Q and team numbers come from `../open-questions.md`. C ids are this file's own. The rules every draft shares are in `conventions.md`.

The decisions of 18 December 2026 are the owner's. Every other proposed answer below is an assessment. None is an owner decision until the owner confirms it.

## Decided by the owner on 18 December 2026

The decision column quotes `CLAUDE.md`, "Fixed". The column "In the drafts" holds the API consequences. Each is a proposal of the drafts unless the decision says it.

| Id | Question | Decision | In the drafts |
|---|---|---|---|
| C4 | Do item prices already include PBJT? | Each tenant picks, with one switch, whether its item prices include PBJT or PBJT is added on top. | Proposal: the switch is `isTaxInclusive` in the bill settings. Proposal: an outlet cannot override it. Proposal: each sale records the mode it was billed with. |
| C7 | How does a tenant pay its Lumio subscription in release 1? | Tenants pay the subscription by bank transfer, and Lumio staff mark the invoice paid. | No payment gateway and no route that marks an invoice paid (C66). |
| C25 | Where is a refund made? | A refund is made in the web back office and in the cashier app while it is online, by a staff member whose role has the refund permission. | One operation, `createRefund`, for both callers. Proposal: the device names the staff member in `staffId` (C99). |
| C23 | An outlet added in the middle of a paid period: when is it billed? | An outlet added in the middle of a paid period is billed pro rata on the next invoice. | Proposal: the day count is C104. |
| C107 | Does PBJT apply to every item? | PBJT is set per item. Each item has a flag, on by default, and a shop that also sells goods PBJT does not cover turns it off for them. | Proposal: the flag is `isTaxed`. Proposal: the bill applies PBJT only to taxed lines, and a sale line keeps its own answer if the flag changes later. |
| C8 | Are "promotions" the same as discounts? | Promotions in release 1 are the discounts a manager creates and a cashier picks. Automatic promotions wait for a later phase. | Proposal: no automatic promotion, such as a time window or a buy-two-get-one rule, in the contract. |

## Needs the owner

No question of these drafts waits on the owner. `../open-questions.md` holds the owner questions outside the drafts.

## Answered for the owner to confirm

The parts of O1 (first slice of each feature) are split per area. Each area's draft is its proposed first slice. The parts the owner has decided are named and sit in the first section.

| Id | Question | Proposed answer | Basis | What changes if the answer is no |
|---|---|---|---|---|
| O1.CAT | Catalogue first slice | The catalogue draft: categories, items with one price, unit and barcode, `isStocked`, photo, modifier groups with minimum and maximum choices and price deltas, per-outlet availability, versioned recipes. | Fixed 10 Dec (recipes versioned), 11 Dec (modifiers and notes, retail scope, recipes per order); `client-needs.md` "Tenancy and configuration" | The named part is reshaped before the catalogue milestone. |
| O1.STK | Stock first slice | The stock draft: levels per outlet with moving-average cost and a low-stock threshold, one append-only ledger (`sale`, `refund_return`, `goods_in`, `adjustment`, `waste`, `count`), goods in, adjustments, waste with reasons and counts in the back office. | Q20 (10 Dec); release 1 list (11 Dec); `client-needs.md` "Stock ledger"; `fnb-and-retail-logic.md` "Waste and stock counts" | The named movement type or operation is dropped or added. |
| O1.SYN | Sync first slice | Push and pull routes; op types `sale.create`, `shift.open`, `shift.close`, `cash_movement.create`, `staff_lock.report`; quarantine only for ops the server cannot read, with every other payload problem accepted and flagged; reset; tombstones kept 30 days. | Q13, Q15 (11 Dec); `research/sync.md` assessments | The protocol changes before the sync milestone. |
| O1.SHF | Shifts and till close first slice | Shift ops from the device; shift list, detail, cash movements and report; day-close report with totals per tender, the non-cash tenders with reference numbers and each device's last sync; manager force close (C30). | Fixed 11 Dec (shift per till, till close); `fnb-and-retail-logic.md` "Shifts and cash"; team 26 | The named report field or route is dropped. |
| O1.SEL | Selling settings first slice | Tenders with a per-outlet list; tenant PBJT rate with an outlet override; one tenant switch for prices with or without PBJT, with no outlet override (C4); per-item PBJT flag (C107); discounts that managers create, which are the release 1 promotions (C8); receipt settings and the order ticket switch per outlet; printer records per device. | Fixed 10 Dec (tenders), 11 Dec (ticket), 17 Dec (PBJT, discounts), owner decision of 18 Dec (C4, C107, C8); `client-needs.md` "Receipt and printer settings" | The named setting is dropped or reshaped. |
| O1.SAL | Sales and refunds first slice | List and read pushed sales; online refunds linked to the sale, made in the back office or in the cashier app while online (C25); no void operation, because a sale exists only after payment and a void after payment is a refund with a reason. | Q13; Fixed 17 Dec; owner decision of 18 Dec (C25); `fnb-and-retail-logic.md` "When stock is deducted, voids and negative stock" | A void route is added. |
| O1.REP | Reports and owner app first slice | Two reports, sales summary and item sales, plus the day-close report of the shifts area; CSV export; owner dashboard snapshot and live stream; push token registration. No tender, hour or staff report yet. | Fixed 10 Dec (owner app read-only, reports and export); Q12; team 15, 21, 24 | More reports are added, which is additive. |
| O1.BIL | Billing first slice | Status read for every client, subscription and plan reads, interval change, invoice list and detail. No add-ons. Payment by bank transfer marked paid by Lumio staff (C7) and pro rata billing of an outlet added mid-period (C23). | Q4a, Q4b, Q5, Q6, Q7 (10 Dec); owner decision of 18 Dec (C7, C23); `client-needs.md` "Subscription state" | The named read is reshaped. |
| O1.ROL | Permission list and template grants | LUM-A-32's list, corrected (see PRD corrections), with `<area>.<action>` names. Owner template: all. Manager: all but outlets, roles and billing. Cashier: sell, open and close a shift, pay-in and pay-out, no manual discount. Proposed names: `sales.sell`, `sales.manual-discount` and `costs.view` (cost fields). | Fixed 11 Dec (templates a tenant clones and edits), 17 Dec (no approvals, manual discount is a permission the Cashier template lacks); LUM-A-32 default grants | Template defaults change. Tenants can edit them anyway. |
| O1.OUT | Are per-outlet item availability and per-outlet tenders in the first version? | Yes, both. | `client-needs.md` "Tenancy and configuration"; `indonesia-payments-and-tax.md` "QRIS and other tenders" (assessment) | `unavailableOutletIds` and the two outlet tender operations are dropped. |
| C1 | Which writes may a read-only tenant still do? | Reads, reports and export; the device ops that close what selling left open (O7); security actions (revoke a device, deactivate or lock a staff member); billing operations (`getSubscriptionStatus`, `getSubscription`, `getBillingPlan`, `updateSubscriptionInterval`, `listInvoices`, `getInvoice`), so the tenant can return to active. Every other back-office write is refused, refunds included, whether made in the back office or in the cashier app. Owner dashboard and push alerts stay, as reads. | Fixed 10 Dec ("read-only: selling is blocked, reports and export stay available"); O7 recommendation | Writes named by the owner join the allow-list. One rule, cheap to change. |
| Q21 | Cash rounding and bill order | No cash rounding in release 1. Order: discounts, then PBJT on the amount after discounts, each rounded per bill and stored as its own amount (the split is C97). | `docs/open-questions.md` Q21 (recommends confirm); `indonesia-payments-and-tax.md` "PBJT" (base after discounts) | A rounding mode and step are added to bill settings and the sale. |
| Q4b | Grace and retention lengths | Grace 7 days, data kept 12 months after read-only starts. | `docs/open-questions.md` Q4b (recommends confirm) | Two values in the state machine and the purge job. |
| C2 | Which business date does a refund count on, and is it netted? | The refund's own business date. Reports show gross sales, refunds and net. | Fixed 11 Dec: day close per business date with totals per tender, which must match the cash in the drawer that day; team 21 (dates stored at ingest) | Past days' reports change when a refund is made. |
| O4 | Drink size: modifier or separate item? | A modifier (a size group with one choice and price deltas). A tenant may still make one item per size. | Smallest slice: the catalogue draft needs nothing new for it (CAT O4 note); no variants in release 1 (Fixed 11 Dec) | A link field between items, grouping in reports, and size recipes per item. |
| O7 | Open shift when selling is blocked | The device may still close the shift, add pay-ins and pay-outs and print reports. The server takes every op type from a blocked device. | `docs/open-questions.md` O7 (recommends this) | Shifts stay open until the block lifts. |
| C3 | Who sees cost and margin fields? | Holders of one permission for cost fields (`costs.view`, a proposed name), in the Owner and Manager templates only. | Fixed 11 Dec (templates are cloned and edited); permission mechanism of Fixed 17 Dec | Template default changes. No API change. |
| O6 | Employee discount | A discount a manager creates (with `requiresBeneficiary` set), applied with the staff member picked as beneficiary by someone whose role allows it. Free staff meals are booked as waste with a staff-meal reason. | `docs/open-questions.md` O6 (the proposal's own recommendation) | Discount records and the waste reasons change. |
| C5 | Is a service charge in release 1? | No. | Release 1 list (11 Dec) does not name it; Lumio serves counter service, tables wait for phase 2 (Fixed 10 Dec) | Service charge fields in bill settings and the sale, and C6 applies. |
| C6 | If there is a service charge, where in the bill order? | After discounts, and inside the PBJT base. Only if C5 is answered yes. | `indonesia-payments-and-tax.md` "PBJT" (Bapenda Jakarta guide) | Two settings instead of one fixed order. |
| C9 | Who may sign in to the owner app? | Any back-office account. Each screen needs its permission, for example the dashboard needs the reports permission. | Fixed 17 Dec (a role decides what a person may do); LUM-A-32 ("owner app shows only what the role allows") | One check limits sign-in to the Owner role. |
| C10 | A synced op whose staff member's role lacked the permission | The till refuses the action with its role snapshot, which applies "refused" from Fixed 17 Dec. A pushed op is a fact that already happened, so the server keeps it and flags it. | Fixed 17 Dec; `research/sync.md` (never drop a sale) | The server quarantines such ops, which hides cash facts. |
| C11 | Discount on a line, on the order, or both; limited to outlets? | Both scopes. No outlet limit: a discount applies in every outlet. | O6 (employee discount is per order); CAT overlaps (a discount may target an item); simplest slice for the outlet part | One scope is removed, or an outlet list is added. |
| C12 | Must every outlet accept cash? | Yes. Cash cannot be switched off. | Fixed 10 Dec ("cash plus configurable non-cash tenders"); expected cash at shift close | Cash becomes a tender like the others. |
| C13 | Which stock writes may a cashier device do offline? | None. Goods in, waste, adjustments and counts are back-office writes. | Smallest slice; the sync op list has no stock op | Stock ops are added to sync. |
| C15 | Do reports show outlets with unsynced devices? | The day-close report lists each device's last sync and flags stale ones. Other reports show `dataAsOf` only. | `client-needs.md` "Rollups, day close and stale devices" | A stale-device flag is added to every report. |
| C16 | A shift open across the business-day cut-off | The shift takes the business date of its open time and is not split. `tenderTotals`, `cash` and `listDayCloseTenderPayments` of the day-close report all cover the shifts whose `businessDate` is the day, refunds with a `shiftId` included. Sales reports keep the sale's own date. | Team 21; `backend-architecture.md` (business date computed once at ingest) | Shifts are split at the cut-off. |
| O10 | Azure region | Record the region of the existing VM. If it can still be chosen, Indonesia Central. | `docs/open-questions.md` O10 (recommends this) | Data transfer checks apply to photo storage and FCM. |
| C18 | One business type per tenant? | No business-type setting. Every tenant can use modifiers and recipes, and a shop that needs none creates none. `getCatalogueSettings`, `updateCatalogueSettings` and `E-210008` are dropped. | Fixed 10 Dec (Lumio serves retail and counter-service F&B, no switch named); `code-quality.md` (no option for a need that does not exist) | The setting and its checks come back. |
| C19 | Weighed items and scale barcodes | Not in release 1. | Fixed 11 Dec (retail: one unit per item); release 1 list does not name scales | Decimal sale quantity and a scale barcode layout per tenant. |
| C20 | Who sees a quarantined sync op? | Lumio staff, through the alert and the logs. No back-office route. | `stack.md` layer 13 (alert on quarantined sales); `research/sync.md` (quarantine and alert) | A back-office list route. |
| C21 | All-outlets dashboard across business dates | Each outlet's current business date, summed. | Team 21 (business dates per outlet) | One calendar date for all outlets. |
| C22 | Price per outlet, and a yearly discount | No build waits: the plan stores a monthly and a yearly price per outlet as data. The amounts go on the launch checklist. | Fixed 10 Dec (priced per outlet, monthly or yearly); BIL `PlanPrice` | None for the contract. |
| C26 | Must the refund tender equal the sale's tender? | No. Any tender the outlet accepts. The client suggests the sale's tender. | Fixed 10 Dec (manual tenders, no gateway, so a non-cash payment cannot be reversed automatically) | A check against the sale's tenders. |
| C27 | Partial refunds by quantity | Yes. A refund line is prorated from `SaleLine.totalAmount`, tax included, in proportion to the refunded quantity, rounded half up. The last remaining quantity takes the rest. | SAL-R3 proposal; returning one item of a basket is the common case (assessment) | Whole-sale refunds only. |
| C28 | Refunded item: back to stock or waste? | Staff pick per line (`stockAction`). | `client-needs.md` "Refunds"; `fnb-and-retail-logic.md` "voids" | A fixed rule. |
| C29 | Split payment | Yes, up to 5 tenders on one sale. | The sync payload is an array either way; till close already totals per tender (Fixed 11 Dec) | `maxItems` 1. |
| C30 | Force close of a shift on a lost or silent device | Yes, by a role with the permission. The shift is flagged. | SHF-N1; without it the shift stays open forever | The shift stays open. |
| C31 | Blind close | No setting: the till always takes the count first, then shows the difference. A count is required to close. | `fnb-and-retail-logic.md` "Shifts and cash" (Loyverse); `code-quality.md` | An outlet setting or a permission. |
| C32 | Is a note on a pay-in or pay-out required? | Required. It is the only record of why cash moved, which the owner checks at close. | Fixed 11 Dec (till close) | Optional note. |
| C33 | Preset quick notes | No. Free text only. | Release 1 list ("order notes") | A notes resource in the catalogue. |
| C34 | Does the cashier app show stock or sold-out? | No. Stock is not pulled to devices. | Fixed (negative stock allowed, never blocks a sale); `fnb-and-retail-logic.md` (an offline device cannot know the count) | Stock levels join the pull. |
| C35 | Export file format | CSV, UTF-8. | Smallest slice | XLSX is added. |
| C36 | Selling during grace | Allowed. | Fixed 10 Dec blocks selling only in read-only | Grace blocks selling. |
| C37 | Trial ends unpaid | Grace, then read-only, like any lapse. | Fixed 10 Dec (lapse path); one state machine | Straight to read-only. |
| C38 | Can a tenant cancel? | No cancel action. A tenant that stops paying lapses to grace, then read-only. | Fixed 10 Dec (lapse path); smallest slice | A cancel route and an end-of-period rule. |
| C39 | Which outlets does the trial cover? | All outlets, no limit. | Fixed 10 Dec (30-day trial, one plan, everything included) | A trial outlet cap. |
| C40 | Stock transfers between outlets | Not in release 1. Record goods in at one outlet and an adjustment at the other. | Release 1 list does not name transfers | Transfer movement types and a route. |
| C41 | Alert inbox in the owner app | No inbox. A tap opens the existing screen. | Team 24 (a push carries only the event type) | An alert list route. |
| C42 | A different role per outlet? | No. One role per person in the tenant, with a list of outlets. | `backend-architecture.md` (a role per tenant with an optional outlet list); LUM-A-32 story 3 | Memberships per outlet and a role snapshot per outlet. |
| C43 | May a manager edit roles? | No. Only the Owner template holds the roles permission. | LUM-A-32 default grants | Manager template gains it. |
| C44 | Extra back-office account actions | Change password while signed in. The rest waits: password reset covers a lost password, and an account deletion request goes through support. | Smallest slice; `data-protection.md` (deletion on request) | The named routes are added. |
| C45 | Sign-up in the owner app? | Web only. | Fixed 10 Dec (owner app read-only, billing on the web); LUM-A-29 | A sign-up flow in the owner app. |
| C46 | Delete or deactivate staff, and how long a former staff member's name is kept | Deactivate always. Delete only a profile with no records. The name stays on records as long as the tenant's data is kept (Q4b). Not legal advice. | LUM-A-33 proposal; `data-protection.md` (delete when no longer needed) | A purge or anonymise job. |
| C47 | Two staff with the same display name in one outlet | Allowed, with a warning. | LUM-A-33 proposal | A uniqueness check. |
| C48 | Outlet defaults | Cut-off 00:00, editable. Only name and time zone required. | LUM-A-34 proposal | Other defaults. |
| C82 | A device's `shift.close` arrives after a force close: which count shows? | The device's count, because it is the counted drawer. Both are kept and the shift is flagged. | SHF-N10; `research/sync.md` (never drop a fact) | The manager's count shows. |
| C95 | Export of sales and refunds | Yes: the export also offers a sales and refunds list, one row per sale line and refund line, in the same date range limit. | Fixed 10 Dec ("reports and export stay available" to a lapsed tenant, who needs its records); REP-R17 | Export covers the two reports only. |
| Q18a | External security test before the paid launch | Yes. | `docs/open-questions.md` Q18a (recommends confirm) | Launch checklist only. |
| 22 and `lumio-web` O3 | Path prefix and origin | One origin, `/api` prefix. | Team 22 working default; LUM-A-29 uses it | Every path changes. Cheapest to settle now. |
| 23 and `lumio-web` O4 | Session timeouts | 30 minutes idle, 12 hours absolute. | LUM-A-29 temporary values; team 23 | Two values. |
| 28 | Google sign-in | Not in release 1. Email and password only. PRD Auth questions 5 to 7 fall away with it. | Team 28 (email and password always work, Google undecided); smallest slice | Flow C routes, Google client ids and account linking. |
| `lumio-web` O5 | Does the web app send browser errors to this API? | Yes, browser errors only, no CSP reports. | `client-needs.md` "Browser error endpoint" (nothing else on the VM can take them) | `createBrowserError` is dropped. |
| Client repos | Android crash ingest and APK hosting | No endpoint in release 1 until `lumio-android` asks for one. | `client-needs.md` "Crash reports", "APK hosting" | An endpoint is drafted. |
| C96 | Initial value of the tax-inclusive switch for a new tenant | `isTaxInclusive` is `false`: PBJT is added on top. | The initial PBJT rate is 0, so the switch changes nothing until the tenant sets both. No source says which style Lumio's tenants use (assessment). | The initial value is `true`. |
| C97 | How PBJT is split out of an inclusive price | The tax split of an inclusive or exclusive price, and how an order discount and the tax spread over the lines, is stated once in `sync.md` (rounded half up per bill). Each sale stores `isTaxInclusive`, also when it has no tax line. | `indonesia-payments-and-tax.md` "PBJT" (base after discounts); team item 18; Q21 order | `SaleTax.baseAmount` and `SaleLine.totalAmount` change meaning. |
| C98 | A tenant flips the switch: what happens to the item prices | Prices stay as typed, and the web back office warns. Old sales keep the mode they were billed with. | The API cannot know the intended shelf price, and a conversion would rewrite every price (assessment). | A conversion with a rounding rule runs at the switch. |
| C17 | Which shift the cash of a refund leaves from. | Proposal (C17): a cash refund on a device leaves that device's open shift. For a back-office refund the manager names an open shift of the sale's outlet. With none open, a cash refund from the back office is refused and the manager pays back with another tender. | Fixed 11 Dec (day close totals per tender must match the cash in the drawer); smallest slice | The cash is recorded outside any shift. |
| C105 | Which outlets count for the price, and an outlet removed mid-period | Active outlets count. An archived outlet is billed to the end of its period, with no refund and no credit. | Earlier recommendation for C23 (assessment); BIL-N6 | A credit on the next invoice. |
| C102 | When an invoice is issued, the interval of the first one, where a paid period starts, and what voids an invoice | The invoice period rule is stated once in `billing.md`: an invoice is issued 14 days before the period ends, a paid period starts where the previous one ends, and an invoice that no longer fits is voided and reissued. | Bank transfers and manual marking take days (assessment). One state machine (C37). It sets what a tenant pays. | The dates of the periods and the voiding rules change. |
| C104 | Day count of a pro rata line | A pro rata line counts whole days in the outlet's time zone, as `billing.md` states once. | Rounding half up per bill (row 18). No source gives a day-count rule (assessment). It sets what a tenant pays. | The day count and the pro rata amount change. |

## Team working defaults

| Id | Question | Working default | Reason |
|---|---|---|---|
| 19 | Status, code and path for a field validation failure | 400 with a block 10 or area code, 409 for state conflicts, nested path as a dot path (`items.0.price`). | LUM-A-29 uses 400; core sends dot paths. |
| 20 | Paging names, sort syntax, page sizes | Offset: `page` (from 1), `pageSize` (default 50, max 200), `meta.page`, `meta.pageSize`, `meta.total`. Cursor: `cursor`, `limit` (same sizes), `meta.nextCursor`, `meta.hasMore`. Sort: `sort=<field>`, `-<field>` for descending. The sync pull is not a list and keeps its cursor in `result`. | One style per kind. |
| 18 | Rounding of percent amounts and fractions | Round half up to whole rupiah, per bill. Quantities 3 decimals. Unit costs 4 decimals, half up. | Item 18 leaves the rounding rule open, so rounding half up per bill is a proposal of the drafts. It matches the bill order of Q21. Stock and sync already use 3 and 4 decimals. |
| 5 | Push budget numbers | 50 ops or 1 MiB per push, one push in flight per device, ingest concurrency 2. Load-test a 7-day backlog before release. | Item 5 working default with the draft's values. |
| 11 | Where error data goes | Own JSON logs. No hosted service until a residency check. | Item 11; `data-protection.md`. |
| 12 | Device re-push window N | N = 14 days. RPO, RTO and retention go in the backup runbook. | `stack.md`: N at least backup interval plus detection plus 7 days. |
| 15 | Stream cap and keep-alive | Start at 50 open streams and a 15-second keep-alive, then measure on the VM. | Item 15 asks for measured values; these are starting values. |
| 17 | PIN verifier parameters | PBKDF2-HMAC-SHA256, 16-byte random salt, base64 encoding. Iteration count set by timing on the weakest supported till. | Item 17 working default. |
| 24 | Alert thresholds | Device silent: no contact for 24 hours. Report flag: not synced since its business day ended. Low stock: on-hand at or below the threshold. | Item 24; SHF-N8. |
| 25 | Photo limits | JPEG, PNG or WebP up to 5 MiB; thumbnails at 160 and 320 px; upload body limit 6 MiB. | Item 25 working default; starting values. |
| 3, 16, 26 | Session store, wrong-PIN lock, tender matching | Already working defaults: own token table; 5 then timed lock, 10 then hard lock released online; list only. | `docs/open-questions.md` items 3, 16, 26. |
| C49 | UUID version | Server accepts any valid UUID. Clients send v4, a platform call on Android and in Rust. | Simplest; no client needs v7. |
| C50 | Permission names | `<area>.<action>`, area plural kebab-case, `view` and `manage` plus named exceptions (`sales.refund`). | One rule for every area. |
| C51 | Error blocks and the read-only code | The block table of `conventions.md`, "Error blocks". One shared failure name for "tenant read-only", `tenant_read_only`. | One table for every area. |
| C52 | What an ingredient is (CAT-N6, STK-N2) | An `Item` with a flag that hides it from the cashier grid; price and barcode nullable for it. Stock uses one `itemId`. | One stock key for goods, ingredients and the phase 2 prep items; no second resource. |
| C53 | Archive or delete catalogue rows | Archive only (`isActive`), never delete. | CAT draft; sync sends archived rows as upserts. |
| C54 | Free-text limits | Sale line note 200, cash movement note 200, FCM token 4096, browser error message 1000, stack 8000 characters. | Starting values. |
| C55 | Waste, adjustment, refund reasons | Fixed enum. | STK draft; simplest. |
| C56 | Date range cap and report timeout | 93 days per report, export and day list call; `statement_timeout` 10 seconds. | SHF uses 93 days; protects the 1 vCPU database. |
| C57 | Do reports include today? | Yes. Daily rollup rows are updated at ingest, so reports and the dashboard read one source. | No raw scans per request (`backend-architecture.md`). |
| C58 | Who creates printer records | The back office and the device. | Bluetooth pairing happens on the device. |
| C59 | Average cost at zero or negative on-hand | The receipt price becomes the average. Cost before any receipt is `"0"`. | STK draft. |
| C60 | `offlineLockAt` | A plain value. Any authenticated sync call counts as contact, a throttled one included. | `client-needs.md` "Push" and "Server time". |
| C61 | Cost of a refunded item returned to stock | The return is booked at the original line cost, and it recomputes the average as `goods_in` does, so on-hand times average still matches the ledger sum. | STK and SAL drafts. A return at the original cost that leaves the average unchanged breaks on-hand times average against the ledger sum. |
| C62 | Modifier ingredient deltas (CAT-N4, STK-N14) | The sale line copies the deltas it used. Negative deltas allowed. | A late sync must not use changed deltas. |
| C63 | How clients fetch a photo | Public blob URL with a new name per version. | Product photos are not secret; a new URL per change suits the Android image cache. |
| C64 | Push token binding | One per sign-in session, deleted at sign-out. No per-outlet alert switch. | REP draft; simplest. |
| C65 | Invoice number | Platform-wide sequence, gaps allowed. | Lumio is not PKP (Fixed 10 Dec). |
| C66 | How Lumio staff mark an invoice paid (C7 is decided: bank transfer, Lumio staff mark it) | Option A: an operator command on the server, outside the HTTP contract, run by named Lumio staff, with an audit row. Option B, an HTTP operation behind a platform credential, would also need a platform sign-in designed. Recommended: A. | A adds no route and no new credential to secure. No source defines a platform sign-in, and Lumio staff are not tenant users. |
| C67 | Sale arithmetic check at ingest | Check and flag. Never quarantine for arithmetic. | Never drop a sale. |
| C68 | Clock rule for `soldAt` | Accept. Store device time and receive time. Flag a time in the future or older than the lock. | `backend-architecture.md` (keep both times). |
| C69 | Revoked device push | Push only, no pull, until the device reports an empty outbox, for at most 7 days. Wipe after that push. | `client-needs.md` "Pushes from blocked devices". |
| C70 | Sale line cost | Filled by the server at ingest. | STK draft; the device has no cost. |
| C71 | Stock count draft | One submit. | STK draft; simplest. |
| C72 | Printed refund number | None. The refund slip carries the original receipt number. | Simplest. |
| C73 | Export transport | Direct download within the C56 range cap. | No job, link or file storage needed. |
| C74 | SSE frame and envelope exceptions (REP-R8, R16) | Bare JSON per event, a full snapshot on every reconnect, no replay. SSE frames and file downloads are the recorded exceptions to the envelope. | Simplest resume rule. |
| C75 | Browser error anti-abuse | No CSP reports. `Origin` check, Fetch Metadata and a rate limit per IP. | Team 23 checks apply to every unsafe method. |
| C76 | Invoice buyer name and tax number | From the tenant. | One subscription per tenant. |
| C77 | Invoice PDF | None. The back office prints from the JSON. | Simplest. |
| C78 | Low-stock push without a threshold | No push. | An unset threshold means no alert. |
| C79 | Mail service and sign-in limits cited as items 29 and 30 | Record them in `docs/open-questions.md` as written in LUM-A-29 (Resend; its limits). | PRD cites items the file lacks. |
| C80 | Enrolment code | Valid 10 minutes, 5 attempts, single use. | `staff-pin-and-device-auth.md` (minutes, a bearer secret). |
| C81 | Token lifetimes | Access tokens 15 minutes. Refresh tokens 30 days, rotating, 60-second grace for the previous one. | Refresh must outlive the 7-day offline window. |
| C83 | Minimum client version | One value per app (cashier Android, owner Android, desktop), set in configuration, sent in the sync state. Requests name their app and version in a header. | SYN-N10; apps release on their own schedules. |
| C84 | Flat op and change schemas instead of `oneOf` | Flat: one schema, a `type` enum and one nullable payload field per type. | The Kotlin generator does not support `oneOf` (`client-needs.md` "OpenAPI shape"). |
| C85 | Action paths (`/sync/push`, `/shifts/{id}/close`, `/items/{id}/photo`, `/export`, the better-auth paths of LUM-A-29) | Allowed as `POST /{id}/<action>` and the listed auth paths. | Every draft needs some. |
| C86 | Client-made id on every create | Yes. A repeat with the same body returns the record; another body is 409. | STK and CAT drafts; retries never double. |
| C87 | Refund line with `stockAction` waste | A `refund_return` row and a `waste` row of equal quantity. | The ledger shows both facts. |
| C88 | Audit log read (PRD gap 8) | One filtered list route, owned by the roles area. | LUM-A-32 story 8 and LUM-A-33 story 16 need it. |
| C89 | Time zone list (PRD gap 14) | No route. Clients hold the three IANA zones. | LUM-A-34 allows only three. |
| C90 | Outlet archive check (PRD gap 10) | Archive answers 409 while the outlet has devices not revoked. The device list shows last sync. | LUM-A-34 asks for "outlet has active devices". |
| C91 | Current-user context (PRD gap 1) | The session result also returns role, permissions and outlets. | The switcher and owner app need it; no new route. |
| C92 | Who generates a random staff PIN (PRD gap 12) | The back office generates it in the browser. The API checks the PIN rules. | No PIN in a response body. |
| C93 | Invitation management (PRD gap 3) | List and cancel. Resend is cancel and invite again. | Smallest slice. |
| C99 | Who is refunding on a cashier device | The body carries `staffId`. The server checks that the staff member is active in the sale's outlet and that the role holds the refund permission, as for a pushed op (C10). No PIN travels. | The device credential names only the device, and the PIN is checked on the device (Fixed 11 Dec). |
| C106 | How the cashier finds a sale to refund and sees a refund's cash | `listSales` and `getSale` also take a device credential, limited to the device's outlet. The device pushes its outbox before it refunds. The cash movement of a refund reaches the device as a `cash_refund` pull entity. | Sales are not pulled to devices, so the device cannot otherwise see sales of other devices. |
| C101 | Bank details on an open invoice | Server configuration: one Lumio account for every tenant. The transfer reference is the invoice number. The account goes on the launch checklist. | Same handling as the plan amounts (C22). |
| C108 | Names of the shared failures | `invalid_body` 400, `invalid_query` 400, `invalid_cursor` 400, `id_conflict` 409, `tenant_read_only` 403, `payload_too_large` 413 and `rate_limited` 429. Each becomes a block 10 code when the code is built. | The drafts need one name per failure before any code exists. |
| C109 | Device credential states | `active`, `locked` and `revoked`, with the operations each may call, in the table of `conventions.md`, "Credentials and permissions". | The sync and sales drafts already limit a revoked device to `pushOperations`. One table keeps the other areas in line. |
| C110 | Status for an outlet outside the caller's scope | 403 when the outlet is named in the path or the query. 404 when a record is looked up by its id, the same as an unknown id. | A 404 does not tell a caller that a record exists in another outlet. |
| C111 | Cost fields | Every field ending in `CostAmount` is null without the cost permission (C3). A device credential never holds it. | One rule for every area that shows cost. |
| C112 | Caching | Every response carries `Cache-Control: no-store`. | Responses hold sales and money data of one tenant. |
| C113 | Field and sort names | Money fields end in `Amount`. Booleans start with `is` or `has`. Enum values are snake_case. Tags are lowercase kebab-case. Date filters are `businessDateFrom` and `businessDateTo`. Sort values are camelCase field names. | One style for the generated clients. |
| C114 | Who acted, and the audit entry | A device call names the staff member in `staffId`. A back-office call takes the user from the session. Every write records its audit entry in the same transaction. | The device credential names only the device (Fixed 11 Dec). An audit entry outside the transaction can be lost. |

## PRD corrections

| PRD | What it says | Decision it must follow |
|---|---|---|
| LUM-A-32 Roles | Supervisor override: another staff member's PIN approves an action the cashier lacks (scope, flow B, stories 4 and 5, "Override by supervisor" column, approval records in sync push, audit of every approval). | Fixed 17 Dec: no action needs a supervisor approval; an action the role lacks is refused. |
| LUM-A-33 Staff | Supervisor PIN approval on the same till (scope, story 14, flow, offline table, "Supervisor" role, approval records). | Fixed 17 Dec, as above. |
| LUM-A-29 Auth | Section 7 lists a "Supervisor" role and a "Supervisor approval" column. | Fixed 17 Dec, as above. |
| LUM-A-32 Roles | Story 9 and the permission list: a discount ceiling per role, supervisor override above it, and the Cashier template holds "Discount". | Fixed 17 Dec: no ceiling; a manager creates discounts and a cashier picks from them; manual discount is a permission the Cashier template lacks. |
| LUM-A-32, LUM-A-33, LUM-A-34 | Staff in several outlets (O3) is open (LUM-A-32 story 10, LUM-A-33 sections 9 and 13, LUM-A-34 section 13). | Fixed 17 Dec: a staff member can work in several outlets. Role per outlet: C42. |
| LUM-A-34 Outlets | Section 9 and story 9: PBJT rate per outlet only. | Fixed 17 Dec: PBJT rate per tenant, and an outlet can override it. |
| LUM-A-32 Roles | Story 6 AC2: a till op by a staff member who lost the permission is accepted and flagged. | Fixed 17 Dec: refused. The till refuses with its role snapshot; the server keeps a pushed fact and flags it (C10). |
| LUM-A-32, LUM-A-33, LUM-A-34 | Q19, O3 and O5 listed as open owner questions. | Answered 17 Dec; remove them. |

## Not release 1

- O2, price of the add-ons: both add-ons are phase 2.
- Q24, customer service switching add-ons on: phase 2. Its launch date, team and support parts belong to the launch checklist, and no endpoint waits on them.
- Platform add-on operations (`getAddOns` and the two platform routes): phase 2, removed from the billing draft.
- `lumio-desktop` O14 (crash ingest) and O11 (installer and update manifest): the desktop cashier ships after release 1.
