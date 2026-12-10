# Documentation

Background for the Lumio API: the chosen stack, the questions still open, and the research
behind both. Each file stands alone.

- `stack.md`: the backend stack the owner fixed on 10 December 2026 and the sync approach decided on 11 December 2026, layer by layer, with versions, risks, sources and the memory budget for the 1 vCPU, 1 GB VM.
- `open-questions.md`: every point not decided yet, each with a permanent id (Q, O or a team number), grouped by who decides it (owner or team), with options, a recommendation and what waits on it.
- `research/backend-architecture.md`: tenancy in PostgreSQL, the tenant hierarchy, what POS vendors keep online-only, money and time, reports and live dashboards.
- `research/sync.md`: the evidence for the sync decision (Q15, a custom op log, decided on 11 December 2026), the op log and its traps, PowerSync, other engines, and the nine-rule safe-build checklist.
- `research/identity-and-auth.md`: owner and back-office accounts: registration codes, passwords and Argon2id, Google sign-in, sessions and refresh tokens, roles.
- `research/staff-pin-and-device-auth.md`: cashier PINs on shared tills, PIN length, device enrolment and revocation, device keys and device-signed refresh.
- `research/data-protection.md`: UU PDP and PP 33/2026, controller and processor roles, data residency, PSE registration.
- `research/indonesia-payments-and-tax.md`: QRIS and manual tenders, who may hold merchant funds, PPN and PKP, PBJT and service charge, cash rounding, tapping boxes, Google Play billing.
- `research/fnb-and-retail-logic.md`: recipes and prep items, units, costing, stock deduction and voids, waste and counts, shifts and cash, retail prices and promotions, scale barcodes.
- `research/client-needs.md`: what the Android cashier app, the owner app, the web back office and the later desktop cashier need from the API, by the release split the owner confirmed on 11 December 2026, and which first-slice details are still a proposal.
