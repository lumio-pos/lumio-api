# Documentation

Background for the Lumio API: the chosen stack, the questions still open, and the research
behind both. Each file stands alone.

- `stack.md`: the backend stack the owner fixed on 10 December 2026 and the sync approach decided on 11 December 2026, layer by layer, with versions, risks, sources and the memory budget for the `Standard_B2als_v2` VM (2 vCPU, 4 GB). Layers 3, 4, 11, 13, 15, 17 and 18 hold the choices of 19 December 2026, and layers 5, 13, 15, 16 and 17 those of 22 December 2026 (LUM-72).
- `runbook.md`: how to set up, deploy, roll back, back up, restore and watch the API on the one VM, how to rotate each secret, and the launch checklist of the owner's inputs and the measurements that only the VM can give. The files it installs are in `deploy/`.
- `open-questions.md`: every point still open after 19 December 2026, each with a permanent id (Q, O or a team number), grouped by who decides it (owner or team), with options, a recommendation and what waits on it, and the inputs only the owner has.
- `research/backend-architecture.md`: tenancy in PostgreSQL, the tenant hierarchy, what POS vendors keep online-only, money and time, reports and live dashboards.
- `research/sync.md`: the evidence for the sync decision (Q15, a custom op log, decided on 11 December 2026), the op log and its traps, PowerSync, other engines, and the nine-rule safe-build checklist.
- `research/identity-and-auth.md`: owner and back-office accounts: registration codes, passwords and Argon2id, Google sign-in, sessions and refresh tokens, roles.
- `research/staff-pin-and-device-auth.md`: cashier PINs on shared tills, PIN length, device enrolment and revocation, device keys and device-signed refresh.
- `research/data-protection.md`: UU PDP and PP 33/2026, controller and processor roles, data residency, PSE registration.
- `research/indonesia-payments-and-tax.md`: QRIS and manual tenders, who may hold merchant funds, PPN and PKP, PBJT and service charge, cash rounding, tapping boxes, Google Play billing.
- `research/fnb-and-retail-logic.md`: recipes and prep items, units, costing, stock deduction and voids, waste and counts, shifts and cash, retail prices and promotions, scale barcodes.
- `research/client-needs.md`: what the Android cashier app, the owner app, the web back office and the later desktop cashier need from the API, by the release split the owner confirmed on 11 December 2026, and which first-slice details are still a proposal.
- `contract/`: the rules of the HTTP contract, one file per area. All of release 1 is built, and all of `platform.md` but till health and support access (LUM-360) and the sign-in without a password (LUM-361). `support-access.md` is not built yet. `openapi.json` stays the contract of what the code does.
- `contract/conventions.md`: the rules the area files share: path prefix, envelope and errors, paging, names, device credentials, outlet scope, the read-only allow-list and the error blocks.
- `contract/catalogue.md`: categories, items, the item import, product photos, modifier groups and recipe versions.
- `contract/stock.md`: stock levels, the stock ledger, goods in, adjustments, waste, stock counts and low-stock alerts.
- `contract/sync.md`: the push and pull operations of the operation log, the operation types and the sale payload.
- `contract/shifts-till-close.md`: shifts, cash movements, the shift report, the day-close report and tender matching.
- `contract/selling-settings.md`: tenders, bill settings with PBJT, discounts, receipt settings and printers.
- `contract/sales-refunds.md`: listing and reading synced sales, and refunds.
- `contract/reports-owner-app.md`: sales reports and export, the cash records of the tills, the net profit, the costs not paid from the drawer, the owner dashboard, push tokens and the browser error endpoint.
- `contract/billing.md`: the subscription, its states, invoices and bank transfer payment.
- `contract/auth.md`: registration, sign-in with a cookie session or owner app tokens, password reset and change, and invitations.
- `contract/roles.md`: the permission list, roles and their templates, and the audit log.
- `contract/outlets.md`: the tenant, outlets with their time zone and business-day cut-off, and legal entities.
- `contract/staff.md`: staff profiles, the 6-digit PIN rules, the PIN verifier, wrong-PIN locks and the staff pull body.
- `contract/devices.md`: enrolment codes, the device credential and its signed refresh, how a till acts for its staff member, and listing, renaming and revoking devices.
- `contract/platform.md`: the sign-in, staff, roles, shops, invoices and log of the console of Lumio staff, the state of the tills of a shop, and how support reads its sales after the shop allowed it.
- `contract/support-access.md`: how a shop allows, refuses and ends the access of Lumio support, and the history of what support read.
- `contract/questions.md`: every question the drafts raised: the six the owner answered on 18 December 2026, and a proposed answer for each of the others, accepted on 19 December 2026 as the basis to build on.
