# What the clients need from the API

This file lists what the API's clients need from the server, drawn from the release scope
proposal and the stack notes of the Android, web and desktop repositories, with duplicates
removed. The clients:

- The Android cashier app, which sells offline and syncs.
- The Android owner app, which is read-only at launch.
- The web back office. Decided by the owner on 11 December 2026: in release 1 it is the full back office, where reports, outlets, catalogue, staff, devices and billing are managed. It is built with React and Meta's Astryx design system, by the web developer, in the repository `lumio-web`. Assessment: it is online-only and uses the back-office sessions of team choice 3. Its framework, build tool and hosting are still being researched.
- The desktop cashier for Windows and Linux. Decided by the owner on 11 December 2026: it lives in the repository `lumio-desktop`, Claude Code sessions build it, and it is released after release 1. It is written in Rust with GPUI, the UI framework of the Zed editor, and the one repository holds both the Windows and the Linux cashier. Assessment: it uses the same sync contract as the Android cashier.

These are the needs as listed before the API was built, kept for their reasons. Release 1 of the API
is built and answers some of them in another way: no Google sign-in, no new session id at a role
change, no key attestation, security level or platform at enrolment, and no resume by event id.
Points called open below are mostly settled in `../contract/questions.md`. Build against
`../../openapi.json` and `../contract/`, not against this file.

Decided by the owner on 11 December 2026: the release split of the scope proposal is confirmed.
Release 1 is the Android apps and the web back office, with multiple outlets per business, stock
records, shift open and close, till close, roles and permissions, thermal receipt printing,
offline selling with automatic sync, modifiers and order notes, a printed queue number,
promotions, staff user management and an employee discount. Phase 2 holds stocked prep items,
sending orders to the kitchen, attendance, a payment gateway, customers and loyalty, vouchers and
digital receipts. Phase 3 holds QR table ordering and delivery and marketplace integrations.
Bring-your-own-key text and speech features are not planned. GoFood is the first integration
built after release 1, ahead of the payment gateway, digital receipts and accounting export.
Assessment: the phase labels stay, and only the order of integration work changes. GoFood needs a
GoBiz partner agreement, which takes time to obtain, so the application should start early.

What each release 1 feature does in its first version is decided only where an owner decision
covers it. A need marked "First slice is a proposal" names details that rest on the proposal
alone and may change when the owner or the team reviews them (O1). Every question of the API
named below has an id (Q, O or a team number). `../open-questions.md` holds it while it is open,
and `../contract/questions.md` holds its answer once it is settled. This file cites that id.
Questions of other repositories are named by their own id, for example
`lumio-web` O5.

How to read this file. Each need has a "Why" and a "Basis". A basis is an owner decision (a Q
number from the owner's list of 24 questions, answered on 10 December 2026, or an answer of 11 or
17 December 2026), a sourced fact with its link and check date, or "assessment" for a judgement.

## Tenancy and configuration

### Tenant, outlet and device hierarchy

- **Need.** `outlet_id` on every outlet-scoped row. Short-lived enrolment codes bound to one outlet. A time zone and business-day cut-off per outlet. Item availability and the tender list per outlet. The outlet time zone and the PBJT setting in each device's configuration.
- **Why.** Shifts and day totals group by outlet and by a business date computed once at ingest. Business days differ across WIB, WITA and WIT, and the tenant enters its own PBJT rate, which an outlet can override. Outlets are managed in the web back office.
- **Basis.** The hierarchy is decided (Q17: tenant, optional legal entity, outlet, device). Multiple outlets per business are in release 1 (decided by the owner on 11 December 2026). The PBJT rate is set per tenant and an outlet can override it (decided by the owner on 17 December 2026). The rest is assessment.
- **First slice is a proposal.** Per-outlet item availability and per-outlet tenders.

### Subscription state

- **Need.** A subscription state per tenant (trial, active, grace, read-only), changed only through billing in the web back office and returned to devices on every sync. The state carries no prices and no links to a payment page.
- **Why.** Devices stop selling after a lapse and show only a message to contact the administrator.
- **Basis.** Owner decisions Q4a (30-day trial), Q4b (grace, then read-only), Q5 (one plan) and Q6 (web-only billing). Billing is managed in the web back office (decided by the owner on 11 December 2026). Google Play allows a consumption-only app for a paid service but forbids direct links that lead to another payment method ([Google Play: understanding the payments policy](https://support.google.com/googleplay/android-developer/answer/10281818), checked 2026-12-11).

### Add-ons switched on by platform staff

- **Need.** A per-tenant switch for the payment gateway and for digital receipts that only platform staff can set, and a platform-side tool or procedure to set it. A tenant cannot set it.
- **Why.** Lumio customer service switches these features on when a tenant asks.
- **Basis.** Decided by the owner on 11 December 2026. The switch and the platform-side tool are assessment. Switching on costs nothing extra: both features are in the one plan (O2, settled by the session on 19 December 2026, `CLAUDE.md`).
- **When.** Phase 2, with the two features. Nothing in release 1 depends on it.

## Sync

Decided by the owner on 11 December 2026 (Q15): cashier devices sync through a custom operation
log built in this API on the current VM. PowerSync is not used. The Android cashier uses it in
release 1, and the desktop cashier syncs after release 1. Assessment: both cashiers use one
contract. The web back office is online-only and does not sync. `sync.md` names the conditions for looking at the choice again,
such as offline editing of shared open bills.

### Push

- **Need.** Idempotent ingest: an id made on the client for each sale and op, a per-device sequence, an acknowledgement per op written in the same transaction, and server-side quarantine of ops that fail for good. Push pages sized so one background run can send one, paging until a 7-day backlog drains, and ingest concurrency of 1 to 2. An explicit body limit on the push route. A throttled push (429) still counts as contact for the 7-day lock. The last contact time stored per device.
- **Why.** The device deletes an outbox row only after an acknowledgement and retries freely, so the server must upsert by id and never drop a sale. A throttled device must not drift toward its lock.
- **Basis.** Offline selling for 7 days (Q13) and the custom op log (Q15). The ingest rules follow the sync research in `sync.md`. axum rejects bodies larger than 2 MB by default ([docs.rs: axum DefaultBodyLimit](https://docs.rs/axum/latest/axum/extract/struct.DefaultBodyLimit.html), checked 2026-12-11). The page sizes and contact rule are assessment.

### Pushes from blocked devices

- **Need.** A revoked device and a device of a read-only tenant may still push their queue.
- **Why.** Unsynced sales on such a device must not be lost. Selling is blocked, upload is not.
- **Basis.** Assessment, consistent with Q4b (read-only blocks selling, reports stay).

### Pull

- **Need.** A pull cursor that cannot skip rows, tombstones kept longer than the offline lock, a reset response, a device epoch, a minimum client version per cashier app that still accepts pushes from older clients, and a role snapshot for offline permission checks.
- **Why.** A device below the minimum version must be able to push its backlog before it is forced to update, so the server keeps accepting old op versions. The Android and desktop cashiers release on their own schedules.
- **Basis.** Assessment, from the nine-rule checklist in `sync.md`.

### Server time

- **Need.** Server time on every sync response, and optionally a signed lease with an expiry.
- **Why.** The 7-day lock anchors to the last server contact, because the device's wall clock can be changed.
- **Basis.** Android says the wall clock "can be set by the user or the phone network", so it may jump backwards or forwards ([Android: SystemClock](https://developer.android.com/reference/android/os/SystemClock), checked 2026-12-11).

## Sales and stock

### Order and receipt numbers

- **Need.** A short daily order number per sale, stored for display only, printed large on the receipt and printed on the order ticket. The device makes it as a device letter plus the device's own daily sequence. A receipt number unique per device. Any uniqueness rule uses the device and its sequence, never the business date that the server derives at ingest.
- **Why.** Staff call the order number out. Numbers made offline must never be rejected at ingest because of clock skew across time zones.
- **Basis.** Decided by the owner on 11 December 2026: the queue feature in release 1 is a short daily order number printed large on the receipt and called out. A screen that shows or calls numbers is phase 2, and a waiting list comes with tables. The numbering scheme is assessment. Shopify POS also numbers offline orders with a register prefix, for example `#1-1005` ([Shopify: POS offline features](https://help.shopify.com/en/manual/sell-in-person/shopify-pos/selling-offline/offline-features), checked 2026-12-09).
- **When.** A calling screen in phase 2 may need a server push channel (assessment).

### Sale line snapshots

- **Need.** Each sale line stores the name, list price, applied price, modifiers, note text, discount allocation with reason and beneficiary, tax and cost.
- **Why.** Reports and refunds must not change when the catalogue changes later, and PBJT is computed on the price after discount.
- **Basis.** Assessment. PBJT's base is the payment received after discounts ([Ortax: PBJT makanan dan minuman](https://ortax.org/pbjt-makanan-minuman), checked 2026-12-09). Modifiers and order notes, promotions and the employee discount are in release 1 (decided by the owner on 11 December 2026). A manager creates the discounts, a cashier picks from them, and they have no ceiling (decided by the owner on 17 December 2026).
- **First slice is a proposal.** The employee discount rules (O6), and whether a drink size is a modifier or a separate item (O4).

### Retail items

- **Need.** One barcode per item, one unit per item and one price per item. No variants, multiple units, price levels or customer debt (kasbon) in release 1.
- **Why.** Retail in release 1 is simple, so stock is kept per item and the price comes from the item, less any discount.
- **Basis.** Decided by the owner on 11 December 2026 (Q22): single items, one unit per item, one barcode per item, no kasbon, and no variants, multiple units or price levels in release 1. That the price resolution reduces to item price and discount is assessment, see `fnb-and-retail-logic.md`.

### Stock ledger

- **Need.** An append-only stock ledger per outlet with moving-average cost, one row per ingredient of the recipe used (modifier changes included), negative stock flagged and never rejected, opname snapshots, waste reason codes, and an `is_stocked` flag per item kept for the prep items of phase 2.
- **Why.** Stock deltas from several offline devices must commute, and the owner chose deduction at payment.
- **Basis.** Q20 (deduct at payment, allow and flag negative stock, moving average, versioned recipes). Decided by the owner on 11 December 2026: stock records are in release 1 with recipes mixed per order only, and stocked prep items and production batches are phase 2. Assessment: the head bar interview should still check whether the first cafes need stocked batches from day one. Ledger shape is assessment, see `fnb-and-retail-logic.md`.
- **First slice is a proposal.** Modifiers that change ingredients, and staff meals booked as waste.

### Refunds

- **Need.** Online-only refund records linked to the original sale, the tender paid back, a cash movement in the open shift, and either a stock reversal or a waste entry.
- **Why.** Refunds are online-only at launch.
- **Basis.** Q13.

### Tenders

- **Need.** A tender with its type, an optional reference number and a fee field per payment kept for later.
- **Why.** Non-cash tenders are matched by hand by reference number at till close. A delivery commission (GoFood is the first integration after release 1) or a gateway fee comes later.
- **Basis.** Q8 (manual tenders only at launch). Till close and the order of integrations were decided by the owner on 11 December 2026. The fee field is assessment.

## Shifts and reports

### Shifts and cash

- **Need.** Shift open, cash movements and shift counts arriving as ops. Each shift belongs to one device and records who opened it and who closed it. Every sale links to the open shift on its device and names the staff member signed in. Expected totals per tender, and a push notification to the owner when a shift closes.
- **Why.** Shifts are opened and closed offline, and several people can work one till in a shift.
- **Basis.** Decided by the owner on 11 December 2026: a shift belongs to the till (the cashier device), not to a person, it records who opened and who closed it, and selling needs an open shift. Naming the staff member on each sale is assessment. What happens to an open shift when selling is blocked is open (O7).

### Rollups, day close and stale devices

- **Need.** Daily rollup jobs per tenant, outlet and business date. A day-close report per outlet and business date with totals per tender, the non-cash tenders with their reference numbers, and each device's last sync. An alert when a device has gone too long without contact. No day lock in release 1.
- **Why.** The owner matches non-cash tenders by hand against the bank statement or the EDC slip. The server cannot see sales still pending on an offline device, so the owner must see which devices have not synced.
- **Basis.** Decided by the owner on 11 December 2026: till close in release 1 is the shift close, a day-close report per outlet and business date with totals per tender, and manual matching of non-cash tenders by reference number. A day lock that blocks later edits and automatic matching against gateway data come later. The rest is assessment. No decision says whether the back office records a tender as matched or only lists it for checking (team choice 26).

### Owner dashboard

- **Need.** An SSE stream capped by a semaphore, which accepts a bearer token, closes cleanly when the token expires and resumes by event id. Push alerts are a separate need, below.
- **Why.** The owner app is read-only (Q12) and needs live totals across outlets. Access tokens are short-lived. Assessment: the client library reconnects but does not resume on its own.
- **Basis.** Q12. The rest is assessment. Assessment: the Android SSE client (Ktor) reconnects but does not resume, which is a reading of its docs. The web back office has reports as well, and no decision says whether it uses the same stream (team choice 27). Who sends the push notifications is in `../contract/reports-owner-app.md` and `../stack.md`, layer 11.

### Push alerts to the owner app

- **Need.** An endpoint where an owner phone registers its Firebase Cloud Messaging (FCM) token after sign-in and updates it when the token changes. A sender on the server, which needs FCM credentials and a background job, for three alerts: a shift closed, low stock, and a device that has gone too long without syncing.
- **Why.** The owner phone app is opened rarely and can fall into the restricted background bucket, so a push is the only way an alert reaches a closed app. The cashier app does not use FCM.
- **Basis.** The Android notes plan FCM for the owner app only, and call the design assessment. The sender, its credentials and its job are in `../contract/reports-owner-app.md` and `../stack.md`, layer 11. FCM is an outside service, so the residency check in `data-protection.md` applies (assessment).

## People and devices

### Back-office sessions

- **Need.** Sign-in for owners and managers with an email account (password, and Google if team choice 28 adds it, see `identity-and-auth.md`), and web sessions for the back office: an own opaque-token session table, Secure, HttpOnly and SameSite cookie flags, a new session ID at sign-in and at any role change, no Domain attribute and `Path=/`, and CSRF protection. The contract states the session in `openapi.json`: a security scheme, the cookie name, the sign-in, sign-out and current-session routes and the CSRF header name. The server enforces an idle and an absolute timeout and ends the session at sign-out.
- **Why.** The web back office is the full back office in release 1, and it is online-only. Its generated client and request layer follow the spec, and the session code is built in-house, so each cookie flag needs a test.
- **Basis.** Decided by the owner on 11 December 2026: the web back office, and an email only for people who sign in to the back office. The session table and the cookie and CSRF points are in layer 4 of `../stack.md`. The timeouts, cookie and CSRF contract are team choice 23, raised by `lumio-web` O4 and T5. Assessment: if the web app is served from another origin than the API, CORS and the SameSite setting depend on that (team choice 22, raised by `lumio-web` O3), and its hosting is still being researched.

### Owner app sign-in

- **Need.** Sign-in for the Android owner app with an email and password, and with a Google ID token that the app gets through Credential Manager. The API validates the token on the server. Email and password must always work.
- **Why.** A token from the phone proves nothing until the server has validated it. Phones without Google Play services cannot rely on Sign in with Google (assessment).
- **Basis.** The Android notes record that the ID token from Credential Manager must be validated on the server ([Android: Sign in with Google with Credential Manager](https://developer.android.com/identity/sign-in/credential-manager-siwg), checked 2026-12-11 for those notes). The Android notes list Google sign-in as a default that the owner has not confirmed. The Google part of owner and manager accounts is in `identity-and-auth.md`.

### Roles and approvals

- **Need.** Role templates (Owner, Manager, Cashier) that a tenant clones and edits, roles with fixed permission strings, memberships with an outlet scope, audit events written in the same transaction, and a role version stamped on the role snapshot that devices pull.
- **Why.** Permission checks must work offline. Roles are edited in the web back office.
- **Basis.** Decided by the owner on 11 December 2026: release 1 ships generic role templates (Owner, Manager, Cashier) that a tenant clones and edits, and the cafe defaults are tuned after the head bar interview. The default permissions of each template are part of the roles first slice (O1). No action needs a supervisor approval, a staff member can work in several outlets, and a manual discount is a permission in the role (decided by the owner on 17 December 2026). The table shapes are assessment.

### Staff profiles and PINs

- **Need.** Staff profiles with a name, an email only for people who sign in to the back office, and a verifier of a 6-digit PIN synced to the enrolled devices of every outlet the staff member works in, with the verifier algorithm, its parameters and its salt encoding stated in the contract (team choice 17). A blocklist check that rejects easily guessed PINs such as 123456 and 000000 when a PIN is set. A per-profile lock after repeated wrong PINs, with lock events reported on sync. Invitations with hashed single-use tokens for back-office users, online PIN reset, device revoke, and a bounded pool for Argon2id hashing on the server (owner and manager passwords).
- **Why.** A cashier picks their profile name on a shared till and enters the PIN, with no email. A PIN works only on a device enrolled to the outlet. The till checks the PIN offline, so both cashiers must check exactly what the server creates, and the Android cashier (release 1) waits for the algorithm. The server has 1 vCPU and 1 GB RAM (Q16). Staff are managed in the web back office.
- **Basis.** Decided by the owner on 11 December 2026 (Q18b): every staff PIN has 6 digits, a cashier picks the profile name and enters the PIN without an email, an email is required only for back-office users, easily guessed PINs are rejected, a PIN works only on an enrolled device of the outlet, and repeated wrong PINs lock the profile. The number of wrong PINs before the lock, and how a locked profile is released, are team choice 16 in `../open-questions.md`. The verifier algorithm is team choice 17, and the 6-digit PIN rule needs a field error code (team choice 19). The rest is assessment, see `staff-pin-and-device-auth.md`. The memory per hash depends on the Argon2id row, which is team choice 9: OWASP lists rows from 46 MiB down to 7 MiB with equal defence ([OWASP Password Storage](https://cheatsheetseries.owasp.org/cheatsheets/Password_Storage_Cheat_Sheet.html), checked 2026-12-10).

### Device enrolment and refresh

- **Need.** Enrolment codes created in the web back office. Enrolment that accepts a public key, its security level, its platform and an optional attestation chain. The Android cashier sends an EC P-256 key. The key type of the desktop cashier is to be agreed with the desktop cashier. A documented signature format for the device-signed refresh. A short grace window for the previous refresh token when a refresh response is lost.
- **Why.** The Android device key lives in Keystore, and attestation must be checked on a server. With strict rotation, a lost response would make the next refresh look like reuse and revoke a till that holds unsynced sales. After release 1 the desktop cashier enrols with a key from the Windows or Linux key store, in the same flow (assessment).
- **Basis.** Android says attestation must be validated on a trusted server and each certificate checked against the revocation list ([Android: key attestation](https://developer.android.com/privacy-and-security/security-key-attestation), checked 2026-12-10). Google's verifier library is Kotlin, and no Rust crate for it was checked. The grace window is assessment. The key stores for Windows and Linux are in `staff-pin-and-device-auth.md`. Assessment: P-256 may suit every client, but the desktop notes say that whether TPM 2.0 chips accept ECDSA P-256 through the Windows Platform Crypto Provider is not established, so the key type for the desktop cashier is to be agreed with it.

## The web back office contract

The web back office builds its TypeScript client from `openapi.json` and holds a cookie session. The needs below are the ones its repository lists for the API. Each names the web question that raised it. Session needs are under "Back-office sessions" above.

### API paths and origin

- **Need.** A way to tell API paths from app paths when one site serves both: a path prefix such as `/api`, or a fixed list of API paths. If the app and the API are on two origins instead, CORS with credentials, one exact allowed origin, `Vary: Origin`, preflight handling and an explicit `max_age`.
- **Why.** When one site serves both, Caddy must know which paths are the API's. The API host serves nothing else, so only the web host needs the rule.
- **Basis.** Raised by `lumio-web` O3. It is team choice 22 here. Assessment: one origin with a prefix is the simplest. Decided by the owner on 22 December 2026 (LUM-105): the API has its own host and no prefix, and the web host proxies `/api/*` to it with the prefix removed, so the browser still sees one origin.

### Money, field errors and paging

- **Need.** One money representation, with its integer format declared in the spec (team choice 18). A list of field errors with codes in `ErrorBody`, and a stable list of codes (team choice 19). A paging style per list, offset with a total or cursor with `hasMore`, and server-side sort (team choice 20).
- **Why.** JavaScript numbers are exact up to 2^53, and a code generator may type 64-bit integers as `bigint` unless the format is declared. A form must set the error of one field from an error response, and the `message` is English for developers, so the app translates codes. Each list must say which paging it uses.
- **Basis.** Raised by `lumio-web` T1, T2 and T3, all open there. The Android cashier holds whole rupiah as a 64-bit integer, so a money answer must suit both.

### Reports, time zones and caching

- **Need.** Report endpoints that take business dates and the outlet, apply the business day cut-off on the server, and say whether a row carries an instant or a business date (team choice 21). The IANA time zone of each outlet in the outlet resource. Instants returned with their offset. `Cache-Control: no-store` on responses that carry business data.
- **Why.** An owner may sit in another zone than the outlet, and the web app shows every instant in the outlet's zone. The API stores instants as `timestamptz`. Business data should not stay in a browser cache (assessment).
- **Basis.** Raised by `lumio-web` T4. The day-close report per outlet and business date was decided by the owner on 11 December 2026. The rest is assessment.

### Browser error endpoint

- **Need.** A first-party endpoint that takes browser errors, and may also take Content Security Policy reports, and writes them to the API's JSON logs. A report carries no page contents, form values or session identifiers.
- **Why.** Nothing else on the VM can take them. Self-hosted error trackers ask for far more memory than the VM has (assessment, written for 1 GB and not checked again for 4 GB).
- **Basis.** Raised by `lumio-web` O5, an owner question there. It is needed only if that question picks this route. Where a hosted error service would send data is the residency check of `../contract/questions.md`, row 11.

## Catalogue, printing and app delivery

### Product photos

- **Need.** Photo storage, an upload endpoint with its own body limit and size cap, thumbnails in a few fixed small sizes, and a thumbnail list the app can prefetch. A changed photo gets a new URL.
- **Why.** The catalogue is managed in the web back office, which uploads the photos. The product grid needs thumbnails offline. The Android image library does not respect `Cache-Control` by default, so a changed photo at the same URL would stay stale. Assessment: the desktop cashier should never download a large photo to show a card, because its image call decodes at full size.
- **Basis.** Coil 3 "does not respect `Cache-Control` headers" by default and always saves a response to its disk cache ([Coil: network images](https://coil-kt.github.io/coil/network/), checked 2026-12-11). axum's default body limit is 2 MB ([docs.rs: axum DefaultBodyLimit](https://docs.rs/axum/latest/axum/extract/struct.DefaultBodyLimit.html), checked 2026-12-11). Where photos are stored, and who makes the thumbnails, is not decided (team choice 25).

### Receipt and printer settings

- **Need.** Receipt settings per outlet (header, footer, paper width), a switch per outlet for the order ticket, and printer records per device. No printing on the server.
- **Why.** Printing happens on the device. The order ticket (order number and notes) prints as a second slip on the same counter printer.
- **Basis.** Decided by the owner on 11 December 2026: release 1 has thermal receipt printing and prints an order ticket as a second slip on the counter printer, and the outlet can switch the ticket off. A kitchen display comes in phase 2 with sending orders to the kitchen. Cable printing on Windows comes with the desktop cashier after release 1. The settings shape is assessment.

### APK hosting

- **Need.** A place to serve APK files, only if the app updates itself outside Google Play.
- **Why.** Release files in a private GitHub repository need credentials, so devices cannot fetch them directly.
- **Basis.** Assessment.

### Installer and update manifest hosting

- **Need.** A place for the update manifest and the installers of the desktop cashier that tills can read without repository credentials. The manifest is a JSON reply with the version, the download URL, a signature and the format, and it can be one static file. A `204` reply means no update.
- **Why.** The Windows updater of the desktop cashier reads such a reply. Release assets in a private GitHub repository need credentials, so a till cannot fetch them directly (assessment).
- **Basis.** The desktop repository lists this as a need of the API, and where installers and manifests are hosted is `lumio-desktop` O11. The desktop cashier is released after release 1, so nothing in release 1 waits on it (assessment).

### Certificate pinning

- **Need.** A rotation plan if the app pins keys: pin the CA or intermediate with spare pins, or do not pin.
- **Why.** The apps do not see the certificate of the VM. Cloudflare ends their TLS connection and shows its own edge certificate, which Cloudflare renews and changes on its own schedule (not checked), and the Origin CA certificate on the VM is seen by Cloudflare only. A pin on the leaf or on one CA would break when Cloudflare rotates, and a device offline for 7 days could miss a pin change (LUM-104).
- **Basis.** Android advises always including a backup pin, otherwise a key or CA change needs an app update to restore connectivity, and notes that a pin expiry date can let attackers bypass pinning ([Android: network security configuration](https://developer.android.com/privacy-and-security/security-config), checked 2026-12-11).

### Crash reports

- **Need.** A crash ingest endpoint, only if a client uses one: the Android app with ACRA, or the desktop cashier if it sends minidumps and logs to an own endpoint through its outbox after sync.
- **Why.** ACRA offers an HTTP sender, which needs a server endpoint to post to. A till can be offline for days, so the desktop cashier would keep dumps on the till and send them after sync (assessment).
- **Basis.** ACRA's setup page lists HTTP, email and custom senders ([ACRA: setup](https://www.acra.ch/docs/Setup), checked 2026-12-11). For the desktop cashier, where crash reports go is `lumio-desktop` O14, and the endpoint waits on that answer.

## The API contract

### OpenAPI shape

- **Need.** OpenAPI 3.1.0, which `openapi.json` declares, and a schema shape that a Kotlin code tool accepts: discriminated enums, and no untagged unions. The web back office adds a TypeScript tool, which needs no `oneOf` with sibling `properties` and every integer format declared.
- **Why.** Kotlin client code is built from `GET /openapi.json`, and the tools have gaps. The web back office builds a TypeScript client from the same spec, with a tool not yet researched (`../stack.md`, layer 6).
- **Basis.** OpenAPI Generator lists OpenAPI 3.1 as "beta support" ([OpenAPI Generator README](https://github.com/OpenAPITools/openapi-generator/blob/master/README.md), checked 2026-12-11). Its Kotlin generator marks oneOf, anyOf and allOf as not supported ([OpenAPI Generator: Kotlin](https://openapi-generator.tech/docs/generators/kotlin/), checked 2026-12-11). The utoipa 6.0.0 docs list "OpenAPI 3.1" as a feature and describe the `openapi` module as an implementation of OpenAPI 3.2 ([docs.rs: utoipa](https://docs.rs/utoipa/latest/utoipa/), checked 2026-12-11). The code settles which version is declared: `openapi.json` declares "openapi": "3.1.0", so the beta note above applies. Whether a Kotlin tool handles the real spec is not known.
- **Depends on.** How client developers get `openapi.json` (O8, settled by the session on 19 December 2026, `CLAUDE.md`): a copy committed in each client repository, and the file attached to every API GitHub Release.

### Shared Rust crates and test vectors

- **Need.** If the team chooses it: Rust crates in the API workspace for money, operation and model types, with no HTTP or database dependency, that the desktop cashier pins to an API release. Shared JSON test vectors for money and tax rounding, receipt bytes and sync ordering, which every client must pass.
- **Why.** The desktop cashier is written in Rust like the API, so shared crates need no bridge. Requests and models must follow the contract file.
- **Basis.** Assessment, from the question on this in the desktop repository (`lumio-desktop` T2). It depends on O8, and on the money format (team choice 18).
