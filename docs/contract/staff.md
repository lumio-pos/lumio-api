# Staff and PINs contract draft

Release 1, built. Paths follow `conventions.md`, "Path prefix". It follows the PRD LUM-A-33 as corrected by `questions.md`, "PRD corrections", and gives the PIN rules and the PIN verifier that both cashier apps wait for (team item 17, answered under "The PIN verifier"). Error codes use block `16`.

## Scope

- A staff profile is a person who works in the tenant: a name, one role, the outlets they work in, an active flag and, optionally, a PIN and a back-office account. Basis: PRD LUM-A-33, C42 (one role per person).
- Staff management is online-only (owner decision of 10 December 2026). It is done in the web back office, and on a till for the staff member who is signed in on it. The desktop cashier does so by role. Decided by the owner on 24 December 2026 (LUM-288). A till without internet holds the change until it is online (`conventions.md`, "Creating a record" and "Replacing a record"). Giving back access, deleting a profile and the invitations stay in the back office. Settled by the session on 25 December 2026 (LUM-297).
- A cashier picks their own profile on the till and enters a PIN of 6 digits, with no email. A PIN works only on a device enrolled to one of the outlets of the profile. An email is needed only to sign in to the back office. Easy PINs are rejected and repeated wrong PINs lock the profile. Basis: `CLAUDE.md` "Fixed" (11 December 2026).
- A profile is deactivated, and deleted only when no record names it. Basis: C46. Two profiles may share a display name, and the web client warns. Basis: C47.
- The PIN is set by a manager. The browser makes a random PIN and shows it once, and the API checks the rules and never makes or returns a PIN. Basis: C92. On a till the PIN can be set without internet too (`setStaffPin`).
- Tills check the PIN offline against a verifier they pull, and lock a profile after wrong PINs. The format and the counts are under "The PIN verifier" and "Wrong PINs and locks". Basis: working default of team item 16 and the count of team item 17, settled by the session on 19 December 2026 ("The PIN verifier"). The length of the timed lock is a proposal (C121).
- The server checks a PIN itself for one operation, `createRefund` on a device (`sales-refunds.md`, C99). It uses the same verifier and the same lock counts, kept on the server. A till asks for no PIN for a refund that it pushes (`sync.md`, "How a till refunds").
- A role change or a deactivation cancels the pending back-office invitation of the profile (`auth.md`). A deactivation also cancels the pending invitations that the profile made, so no link outlives its maker. Settled by the session on 22 December 2026 (LUM-109). A deactivation ends the back-office sessions and app tokens of the linked account at once.
- Never above your own rights (`roles.md`, "Scope", `E-130005`). Nobody can leave the tenant without an active Owner profile (`E-130007`). Only an active profile with a back-office account keeps the tenant owned, so an Owner profile without an account does not count. Settled by the session on 19 December 2026. At least one of them also works in all outlets, because the catalogue, the settings and the outlets need all outlets. Settled by the session on 22 December 2026 (LUM-109).
- No supervisor PIN approval exists. Basis: owner decision of 17 December 2026.
- Not in this draft: the invitation and the account link (`auth.md`), roles and permissions (`roles.md`), enrolment and devices (`devices.md`), the sync pull mechanics (`sync.md`), a till-side sign-out, a staff photo, a staff report and any retention job for the name of a former staff member (C46).

## Resources

Types, formats and naming follow `conventions.md`, "Money, quantities, dates and names". The outlet scope rule is `conventions.md`, "Outlet scope".

### Staff

A staff profile, as the back office sees it. It never holds a PIN or a verifier.

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `id` | string, uuid | required | read-only | Staff profile id. |
| `name` | string | required | 1 to 100 characters, no blank at either end, no control character | Display name on the till and in reports. Not unique (C47). |
| `roleId` | string, uuid | required | a role of the tenant | The one role of the person (`roles.md`). |
| `hasAllOutlets` | boolean | required | | `true` when the person works in every outlet of the tenant, also in outlets created later. |
| `outletIds` | array of string, uuid | required | unique values, 0 to 50 items | The outlets the person works in. Empty when `hasAllOutlets` is `true`. |
| `isActive` | boolean | required | read-only | `false` means deactivated: no sign-in on a till or in the back office, kept for history. |
| `hasBackOfficeAccess` | boolean | required | read-only | `true` when the profile is linked to a back-office account (`auth.md`, `acceptInvitation`). |
| `isPinSet` | boolean | required | read-only | `true` when the profile has a PIN verifier. |
| `lockState` | string, enum `StaffLockState` | required | read-only | The lock that the server holds. A timed lock lives on the till and on the refund check only. |
| `createdAt` | string, date-time | required | read-only | |
| `updatedAt` | string, date-time | required | read-only | |

Enum `StaffLockState`:

- `none`: not locked.
- `hard`: ten wrong PINs in a row were counted. No till accepts the profile until a manager sets a new PIN.

### StaffCreate (request body)

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `id` | string, uuid | required | client-made | Id of the new profile. |
| `name` | string | required | as `Staff.name` | |
| `roleId` | string, uuid | required | a role of the tenant | |
| `hasAllOutlets` | boolean | required | | |
| `outletIds` | array of string, uuid | required | unique values. 1 to 50 items when `hasAllOutlets` is `false`, empty when it is `true` | |

A new profile has no PIN and no account.

### StaffUpdate (request body)

Any of these fields. A field that is absent stays as it is.

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `name` | string | optional | as `Staff.name` | |
| `roleId` | string, uuid | optional | a role of the tenant | A different role cancels the pending invitation of the profile. |
| `hasAllOutlets` | boolean | optional | | |
| `outletIds` | array of string, uuid | optional | as in `StaffCreate`, checked against the result of the update | The whole new list. It replaces the old one inside the caller's scope. |

### StaffPinSet (request body)

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `pin` | string | required | exactly 6 ASCII digits, not an easy PIN | The new PIN. |

### DeviceStaffProfile

The body of the `staff_profile` pull entity (`sync.md`, `SyncPullChange.staffProfile`). A till pulls the profiles that work in its outlet and checks PINs offline from them.

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `id` | string, uuid | required | | Staff profile id. `staffId` in the ops of the till. |
| `name` | string | required | 1 to 100 characters | Display name for the profile list on the till. |
| `roleId` | string, uuid | required | | The role. The till finds it in its copy of the `role` entity and checks permissions offline (`roles.md`, `Role`). |
| `hasAllOutlets` | boolean | required | | True when the profile works in every outlet of the tenant (LUM-298). |
| `pinVerifier` | string | nullable | the format under "The PIN verifier" | The verifier. `null` means no PIN is set, so the profile cannot sign in on a till. |
| `lockState` | string, enum `StaffLockState` | required | | `hard` means the till refuses the profile. |

Rules for the pull entity:

- A profile is in the pull of an outlet when it is active and works in that outlet. A profile with `hasAllOutlets` is in the pull of every outlet of the tenant, also one created later.
- A profile that is deactivated, deleted, or taken out of an outlet arrives as a `delete` for that outlet (`sync.md`, `SyncChangeAction`). The till then removes it. Ops the till already queued under that profile are still pushed and accepted (`sync.md`).
- A change of the name, the role, the verifier or the lock arrives as an `upsert` at the next pull.
- The verifier reaches every till of the profile's outlets. It does not protect the PIN against a reader: all 10^6 PINs can be tried against it in seconds on one GPU (assessment, "The PIN verifier"). What protects it: (1) only an authenticated device that is not revoked, in an outlet the profile works in, receives it; (2) the till keeps pulled data only in a database encrypted with a key held in the platform key store (Android Keystore), and excludes that database from backups (`android:allowBackup=false` or a backup rule that excludes it); (3) the server never accepts a PIN alone, only together with a device credential of the sale's outlet (`createRefund`). The remaining risk: anyone who reads a till's decrypted database learns every PIN of that outlet, the Owner's included. Proposal (C126).

### The PIN

A PIN is exactly 6 ASCII digits, `0` to `9`. Anything else, such as 5 or 7 digits, a letter, a space or a sign, is `E-160002`. The check is the same on the API, the back office and both cashiers.

A PIN is easy, and `E-160003`, when it matches any of these (Proposal, C121):

- Constant step: each digit is the previous digit plus the same step, modulo 10, for one step from 0 to 9, which also covers every digit the same. This covers `000000`, `123456`, `654321` and `024680`, 100 values in all.
- Repeated pair: a pair of digits written three times, such as `121212`.
- Repeated triple: a group of three digits written twice, such as `123123`.
- A fixed list: `112233`, `123321`, `135790`, `147258`, `159357`, `258369`.

A PIN need not be unique among profiles, because the cashier picks their own profile first (decision of 11 December 2026), so a rejected PIN tells nothing about any other person. The PIN is never written to a log, an audit entry, a response or an error message, and an error never says which easy rule matched. The request log of `setStaffPin` holds no body.

### The PIN verifier

One string, written by the server and read by the tills.

```
pbkdf2-sha256$<iterations>$<salt>$<key>
```

- `iterations`: the PBKDF2 iteration count, a decimal integer from 1 to 2147483647 with no leading zero.
- `salt`: 16 random bytes in standard base64 with padding (RFC 4648 section 4), 24 characters. The server makes a new salt every time a PIN is set, so the same PIN gives a different verifier.
- `key`: 32 bytes in standard base64 with padding, 44 characters.
- The key is PBKDF2 (RFC 8018) with HMAC-SHA-256, the 6 digit characters of the PIN as ASCII (UTF-8) bytes, the decoded salt, the count `iterations`, and an output of 32 bytes.

The count is inside the string, so a till reads it from each verifier, accepts any count the format allows and never hard-codes one. A change of the count needs no client release, because it applies to the next PIN that is set. A till compares the computed key with the stored key in constant time.

The count is 100000, the count of the test vector below. The session settled it on 19 December 2026 on the owner's word, so the owner can overturn it. The reasons:

- A 6-digit PIN has 10^6 values. One RTX 4090 tries 8865.7 kH/s of PBKDF2-HMAC-SHA256 at 999 iterations ([hashcat 6.2.6, mode 10900](https://gist.github.com/Chick3nman/32e662a5bb63bc4f51b847bb422222fd), checked 19 December 2026). Assessment: the rate falls in proportion to the count, so it is about 89,000 a second at 100000 iterations, and every PIN falls in about 11 seconds. At the 600000 of the [OWASP Password Storage Cheat Sheet](https://cheatsheetseries.owasp.org/cheatsheets/Password_Storage_Cheat_Sheet.html) (checked 19 December 2026) it is about 15,000 a second, and every PIN falls in about 68 seconds.
- Neither count protects a copied verifier, so the count is not set against that attacker. It is set by what a weak till can compute while the cashier waits (assessment).
- No timing on a current low-end till was found. The client teams time the check on their weakest supported till and report to the API if it passes one second.

Test vector, for the clients and the API tests: the PIN `482916`, the 16 bytes `00 01 02 ... 0f` as salt and 100000 iterations give

```
pbkdf2-sha256$100000$AAECAwQFBgcICQoLDA0ODw==$NXPNhI1SFbpSCwK0pN4tp13JDC1L6Cwo+BTbNCuYgmY=
```

### Wrong PINs and locks

Counts and lengths follow team item 16. The timed lock length is C121.

On a till, per profile and per till (Proposal, item 16):

- Each wrong PIN adds 1 to the count of that profile on that till. A right PIN sets the count to 0.
- At 5 the profile is locked on that till for 15 minutes, measured on the monotonic clock of the till, so a wrong wall clock does not shorten it. The till stores the remaining time. After a reboot of the device the lock starts again for a full 15 minutes. The till queues a `staff_lock.report` with the event `timed_lock` and `failedAttempts` 5 (`sync.md`). While it is locked, even the right PIN fails and the count does not move. After the lock the count stays at 5.
- At 10 in a row the profile is hard locked on that till. The till queues a `staff_lock.report` with `hard_lock` and `failedAttempts` 10. On pushing it the server may set `lockState` `hard`, and then every till of the profile's outlets gets it at its next pull (`sync.md`).
- The server applies a `hard_lock` report only when all of these hold: the pushing device is not revoked; the profile is in the `staff_profile` pull of the outlet of the op's `createdEpoch`; and `occurredAt` is not earlier than the last `setStaffPin` of the profile. Otherwise the op is `applied`, the audit entry `staff.lock` is written with `after` `{"applied": false}`, and `lockState` does not change. A `timed_lock` report never changes `lockState`. A profile that is locked already, deactivated or without a PIN is not locked again, and a change that did not happen is not stamped for the pull. Proposal (C127). Settled by the session on 20 December 2026 (LUM-49): the conditions are one update, and every report writes the entry, with `after` `{"event": ..., "applied": ...}`. A till takes the new PIN only after its next pull, and ten wrong PINs in a row on a till that has not pulled lock the profile again.
- A pulled `pinVerifier` that differs from the one the till held clears the count, the timed lock and the till's own hard lock of the profile. Nothing else ends that hard lock. A `lockState` `hard` in the same profile still locks it. A new PIN always gives a new verifier, because the salt is new.

Each till counts for itself while it is offline, so a person who can reach several tills can try up to 9 PINs on each before any lock reaches the others. The lock reports and the pull close that gap as soon as the tills sync. Assessment.

On the server, for the PIN check of `createRefund` only (Proposal, C99, C121):

1. The check runs after the body shape, the device state and the read-only check, and before every other rule of the refund. A `staffPin` that is not 6 ASCII digits is `invalid_body` on `staffPin` and is not counted. A check that runs counts toward the lock whatever the result of the refund is.
2. A `staffId` that does not exist in the tenant, a profile with no PIN, or (Settled by the session on 21 December 2026 (LUM-74)) a profile that is deactivated or does not work in the outlet of the device, answers `E-160005` after a check against a dummy verifier, so it takes the same time and gives the same answer as a wrong PIN. An id of another tenant does not exist in this tenant.
3. A profile in a timed or a hard lock answers `E-160006`, even for the right PIN, and the count does not move.
4. A wrong PIN adds 1 to the server count and answers `E-160005`, stored even though the request fails. The timed lock at 5 and the hard lock at 10 are as on a till, except that the hard lock also stamps the profile for the next pull.
5. A right PIN sets the count to 0. Then the profile is read again for the refund, and a role without `sales.refund` answers 403 `E-110011`. `E-160007` (the profile is no longer active in the outlet) is left to a deactivation or a move that commits between the PIN check and the refund. Settled by the session on 21 December 2026 (LUM-74): the outlet is part of step 2, so a device never counts a PIN against, locks, or learns the PIN of, a profile that it cannot pull. A till cannot hard-lock such a profile either (`staff_lock.report`, C127).

The server count and the till counts are separate.

Settled by the session on 21 December 2026 (LUM-74), as the following points:

- The check is three short transactions with the hash between them, so no row and no connection of the small pool is held while PBKDF2 runs. First a read of the device, the tenant and the profile, in which a locked profile is refused with `E-160006` at once, with no hash and no count. Then the hash, outside any transaction, against the verifier that was read. Then one conditional update that counts the result and commits before the answer goes out, so the count of a wrong PIN and the reset of a right one stay whatever a later rule of the refund says. The refund runs in a transaction of its own, which reads the profile again (active, works in the outlet, role) and never locks it.
- The update matches only the verifier that was hashed, only a profile that is not locked and that still works in the outlet. A new PIN, a lock or a move out of the outlet that landed since the read leaves the row alone and counts nothing: the answer is `E-160006` if the profile is locked now and `E-160005` if not. The transaction of the update reads the state of the device and of the tenant again, so a revoked device or a tenant that went read-only since the read counts nothing either.
- The right PIN of a profile whose count is 0 and that has no timed lock writes nothing, so it does not move `updatedAt` of `StaffProfile`. A wrong PIN and the reset of a count do move it, because they change the row. Assessment: `staff.view` can therefore see that a PIN was typed wrongly, which the audit log does not show.
- A typed `staffPin` is checked for its shape only (6 ASCII digits). The easy-PIN rule is for setting a PIN, so an easy guess such as `123456` is a wrong PIN that counts, not `E-160003`, and a PIN that was set before the rules changed still verifies.
- The timed lock is set by the fifth wrong PIN in a row, for 15 minutes. After it the count stays at 5, so the tenth wrong PIN in a row is the hard lock. The timed lock is not pulled and not shown in `StaffProfile`, because no reader needs it. The hard lock writes `staff.lock` with the device as the actor and `after` `{"event": "hard_lock", "applied": true}` and stamps the profile, in the transaction of the tenth wrong PIN. A wrong PIN or a timed lock writes no audit entry. A report of a till that hard-locks the profile does not touch the server count.
- A request whose body alone cannot refund (a duplicate sale line, `other` without a note, a malformed field) is refused before any transaction and counts nothing. A tenant in `read_only` and a revoked device are refused before the PIN and count nothing. A check that is refused for want of a hash (`E-110009`) or of budget (`E-100007`) counts nothing.
- Every check that hashes counts against a budget of 30 in 10 minutes for the device (`conventions.md`, "Shared failures"), an unknown profile included. The check of a locked profile does not hash and is not counted in it.
- A profile with no PIN, an unknown id and a verifier that no longer matches cost the same hash as a wrong PIN, at the configured iteration count. A stored verifier that is not in the layout of "The PIN verifier" is a fault of the service and answers 500.
- `setStaffPin` sets the server count to 0 and clears the timed lock, besides releasing the hard lock.

## Operations

Rules for every operation below, unless the operation says otherwise:

- Paths, envelope and error body: `conventions.md`, "Path prefix" and "Envelope, errors and request id". Shared failures (`invalid_body`, `invalid_query`, `id_conflict`, `tenant_read_only`, `rate_limited`, 500, 503): "Shared failures". Lists: "Paging and sorting". Creates: "Creating a record". Read-only tenant: "Read-only tenant". The 401 and 403 for a missing sign-in or permission are in `auth.md`, "Operations".
- Caller: the web back office with `session`, and `csrf` on unsafe methods, and a till for its staff member where the table of `conventions.md`, "Credentials and permissions", says so. A credential the route does not take answers 401 `E-110006` (`auth.md`, "Credentials").
- Permissions: `staff.view` reads, `staff.manage` writes (`roles.md`).
- Tag: `staff`.
- Visibility: a profile that the caller cannot see answers 404 `E-160001` (`conventions.md`, "Outlet scope", C110). A caller who works in all outlets sees every profile. A caller who works in some outlets sees a profile only when it does not have `hasAllOutlets` and shares an outlet with the caller. An `outletId` in a query that the caller does not hold, an unknown or foreign id included, answers 403 `E-180002`, and so does an outlet in `outletIds` that the caller does not hold, and an archived outlet that the request adds to the profile answers 409 `E-180004`. An archived outlet the profile already holds may stay or be removed. A caller who works in some outlets cannot set `hasAllOutlets` to `true` (`E-180002`) and, on `updateStaff`, replaces only the part of `outletIds` inside its scope: outlets of the profile outside the caller's scope stay. A role change on `updateStaff` and `createInvitation` reach every outlet of the profile, so a caller who works in some outlets gets `E-180002` for them when the profile also works in another one. A PIN reset, a name change and a deactivation are not refused, although they reach the other outlet too. Settled by the session on 23 December 2026 (LUM-124).
- A person on a till counts as a caller who works in the outlet of the till only. So a profile that works in all outlets is neither listed nor found there, also for a person who works in all outlets. The till knows such a profile from its pull (`hasAllOutlets` of `DeviceStaffProfile`) and points to the back office. Settled by the session on 25 December 2026 (LUM-297).
- A caller who works in some outlets gets in `outletIds` only the outlets of the profile that they work in too, so the list they read can be sent back unchanged without `E-180002`. Settled by the session on 19 December 2026.
- Order of checks on a write: shape of the body, visibility (404), outlet scope (403), "never above your own rights" (`E-130005`), the last Owner (`E-130007`), then the other conflicts.
- Every write records its audit entry (`conventions.md`, "Credentials and permissions"). The actions are under "Audit actions". `before` and `after` never hold a PIN or a verifier.

### listStaff

- Method and path: `GET /staff`
- Permission: `staff.view`.
- Request: query `page`, `pageSize`, `sort` (`name`, `createdAt`, default `name`), `outletId`, `isActive`, `search` (1 to 120 characters).
- Response: 200, `result` is an array of `Staff`, offset paging.
- Errors: `invalid_query`, 403 `E-180002`.
- Rules: `outletId` keeps the profiles that work in that outlet, a profile with `hasAllOutlets` included. The list holds only what the caller may see ("Visibility"), and `meta.total` counts only those. `search` keeps the profiles whose name holds the text, ignoring letter case. Ties sort by `id`.
- Status: Proposal (PRD LUM-A-33 story 4).

### getStaff

- Method and path: `GET /staff/{staffId}`
- Permission: `staff.view`.
- Request: path `staffId` (uuid).
- Response: 200, `result` is `Staff`.
- Errors: 404 `E-160001`.
- Status: Proposal (PRD LUM-A-33 story 3).

### createStaff

- Method and path: `POST /staff`
- Permission: `staff.manage`.
- Request: body `StaffCreate`.
- Response: 201, `result` is `Staff`. 200 on a repeat of the same `id` and body.
- Errors: 403 `E-130005`. 403 `E-180002`. 403 `tenant_read_only`. 409 `E-180004`. 409 `id_conflict`. A `roleId` that does not exist is `invalid_body` on `roleId`. An outlet that does not exist is `invalid_body` on `outletIds.<n>`.
- Rules: the role must not hold a permission the caller lacks, so a manager cannot create an owner. The profile has no PIN, so it cannot sign in on a till until `setStaffPin`. It has no account until an invitation is accepted (`auth.md`). Two profiles may share a name (C47). From a till `outletIds` holds the outlet of the till and nothing else, and `hasAllOutlets` is `false`, else 403 `E-180002`, as for a user of that one outlet.
- Status: Proposal (PRD LUM-A-33 story 1, C47, C86).

### updateStaff

- Method and path: `PATCH /staff/{staffId}`
- Permission: `staff.manage`.
- Request: path `staffId`. Body `StaffUpdate`.
- Response: 200, `result` is `Staff`.
- Errors: 403 `E-130005`. 403 `E-180002`. 403 `tenant_read_only`. 404 `E-160001`. 409 `E-130007`. 409 `E-180004`. A `roleId` or an outlet that does not exist is `invalid_body` on its field.
- Rules: `E-130005` applies to the current role and to the new `roleId`. Moving the last active Owner profile to another role, or setting `hasAllOutlets` false on the last one that works in all outlets, is `E-130007`. A different `roleId` cancels the pending invitation of the profile in the same transaction, and records `invitation.cancel`. A change of the outlets does not. The role change reaches a signed-in user at their next request and a till at its next pull (`roles.md`). A till changes only `name` and `roleId`: `hasAllOutlets` or `outletIds` in its body is `E-100005` on that field, and `null` counts as left out. A profile with `hasBackOfficeAccess` gets a new role in the back office only, because the role holds there too: from a till it is 403 `E-130005`. Settled by the session on 25 December 2026 (LUM-297).
- Status: Proposal (PRD LUM-A-33 story 2).

### deactivateStaff

- Method and path: `POST /staff/{staffId}/deactivate`
- Permission: `staff.manage`.
- Request: path `staffId`. No body.
- Response: 200, `result` is `Staff` with `isActive` false.
- Errors: 403 `E-130005`. 404 `E-160001`. 409 `E-130007`.
- Rules: it ends every back-office session and app token of the linked account at once, so the next request with one answers 401 `E-110006` (`E-110012` for a refresh token), and a new sign-in answers `E-110005` (`auth.md`). It cancels the pending invitation of the profile and the pending invitations the profile made, each audited as `invitation.cancel`. It also ends the enrolment codes the profile made that are still live (`devices.md`), so a code made before the deactivation enrols no till. Settled by the session on 20 December 2026 (LUM-46). The PIN, the role and the outlets stay. On a profile that is deactivated already it changes nothing and returns the record. Only the first call is audited. It works when the tenant is `read_only` (`conventions.md`, "Read-only tenant", C1). A till gets 403 `E-130005` for a profile with `hasBackOfficeAccess`, because it cannot give the access back. Settled by the session on 25 December 2026 (LUM-297).
- Status: Proposal (PRD LUM-A-33 story 7, C46).

### reactivateStaff

- Method and path: `POST /staff/{staffId}/reactivate`
- Permission: `staff.manage`.
- Request: path `staffId`. No body.
- Response: 200, `result` is `Staff` with `isActive` true.
- Errors: 403 `E-130005`. 403 `tenant_read_only`. 404 `E-160001`.
- Rules: its PIN, role, outlets and account link are as they were, and no earlier session comes back. A manager who wants a fresh PIN calls `setStaffPin`. On a profile that is active already it changes nothing and returns the record.
- Status: Proposal (PRD LUM-A-33 story 8).

### deleteStaff

- Method and path: `DELETE /staff/{staffId}`
- Permission: `staff.manage`.
- Request: path `staffId`.
- Response: 200, `result` is `null` (`EmptySuccessBody`).
- Errors: 403 `E-130005`. 403 `tenant_read_only`. 404 `E-160001`. 409 `E-130007`. 409 `E-160004`.
- Rules: only a profile that no record names can be deleted. A record is a sale, refund, shift, cash movement or audit entry made by the profile, a discount that names the profile as beneficiary (settled by the session on 23 December 2026, LUM-122), a linked account, and a PIN that was ever set, because a PIN means the profile could have acted on a till. Anything else is deactivated, never deleted (C46). The row goes together with its invitations, whatever their state, so a cancelled or expired one does not make a never-used profile undeletable.
- Status: Proposal (PRD LUM-A-33, C46).

### setStaffPin

- Method and path: `PUT /staff/{staffId}/pin`
- Permission: `staff.manage`.
- Request: path `staffId`. Body `StaffPinSet`.
- Response: 200, `result` is `null`.
- Errors: 400 `E-160002` `pin`. 400 `E-160003` `pin`. 403 `E-130005`. 403 `tenant_read_only`. 404 `E-160001`. 429 `E-100007`. 429 `E-110009`. A `pin` that is not a JSON string is `invalid_body`.
- Rules: it checks the rules of "The PIN", makes a new salt and stores the verifier ("The PIN verifier"). It sets `lockState` to `none` and the server count to 0, which releases a hard lock and a timed lock of the server, so it is also the release operation (item 16). It works on a deactivated profile, so a PIN can be set before a reactivation. A PIN equal to the old one is accepted and gets a new salt. The profile arrives on its tills with the new verifier, which clears their counts and locks ("Wrong PINs and locks"). It is not on the read-only allow-list, so a lapsed tenant gets `tenant_read_only` (assessment: C1 names locking, not releasing). A client address gets at most 60 PIN sets in 10 minutes, counted after the origin check and before the body is read, and over it the answer is 429 `E-100007`. Only PUT requests to this path are counted. Settled by the session on 19 December 2026. The PIN hash shares the two hashing permits of the password checks and never waits for one: with both taken the answer is 429 `E-110009` and nothing is written. A PIN that is set on a till without internet waits in the encrypted database of the till until the server has taken or refused it, and is deleted then. A new staff member signs in on that till at once, and on the others at their first pull after `createStaff` and `setStaffPin`. Settled by the session on 25 December 2026 (LUM-297).
- Status: Decided for 6 digits, the blocklist and the lock after repeated wrong PINs (11 December 2026). Working default for the verifier and the lock counts (items 16 and 17). Proposal for the rest (C92, C121).

### Audit actions

The actions this area writes. The entry shape is `AuditEvent` in `roles.md`. A hard lock reported by a till or counted by the server records `staff.lock`, with the device as the actor.

| Action | Entity type | Written by |
|---|---|---|
| `staff.create` | `staff` | `createStaff` |
| `staff.update` | `staff` | `updateStaff` |
| `staff.deactivate` | `staff` | `deactivateStaff` |
| `staff.reactivate` | `staff` | `reactivateStaff` |
| `staff.delete` | `staff` | `deleteStaff` |
| `staff.pin_set` | `staff` | `setStaffPin`, with `isPinSet` and `lockState` only |
| `staff.lock` | `staff` | `pushOperations` on every `staff_lock.report`, applied or not (Settled by the session on 20 December 2026, LUM-49), and `createRefund` at the tenth wrong PIN |

The entry `staff.lock` has `entityId` the locked profile, `actorDeviceId` the till, `actorStaffId` and `before` null, and `after` `{"event": "timed_lock" or "hard_lock", "applied": true or false}`. `applied` is true only when the entry locked the profile for good, so it is false for every `timed_lock` and for a report that changed nothing. `at` is when the server received the report or locked the profile.

A cancelled invitation records `invitation.cancel` (`auth.md`). Proposal (C88, C114).

### Error codes for block 16

- `E-160001`: status 404. Staff profile not found. A profile of another tenant, or outside the caller's outlets, is not found either.
- `E-160002`: status 400, field `pin`. The PIN is not exactly 6 digits.
- `E-160003`: status 400, field `pin`. The PIN is too easy.
- `E-160004`: status 409. The profile cannot be deleted, because a record names it.
- `E-160005`: status 403. The staff PIN of a device call is wrong. An unknown profile, a profile with no PIN and a profile that is deactivated or does not work in the outlet are not told apart from a wrong PIN.
- `E-160006`: status 403. The profile is locked, timed or hard. The right PIN does not help.
- `E-160007`: status 403. The PIN was right, but the profile stopped being active in the outlet of the call before the refund was written. A profile that was not active there when the PIN was checked answers `E-160005`. Also the answer to a till that acts for a person who is unknown, deactivated, without a PIN or not in its outlet.

`E-160005` to `E-160007` serve `createRefund` (`sales-refunds.md`, C99). All seven are proposals (C99, C121). Built (LUM-74). `E-160006` and `E-160007` also answer a till that acts for its staff member (`devices.md`, "The signed person"). Settled by the session on 24 December 2026 (LUM-294).

## Open questions

The questions and their proposed answers are in `questions.md`. This table maps the ids used above to its rows.

| Id here | Row in `questions.md` |
|---|---|
| Wrong-PIN lock counts | 3, 16, 26 |
| Timed lock length, easy PIN rules | C121 |
| PIN verifier parameters | 17 |
| Deactivate or delete | C46 |
| Same display name | C47 |
| Random PIN made in the browser | C92 |
| PIN of the refunding staff member | C99 |
| Role per person | C42 |
| Outlet scope | C110 |
| Staff visible to a caller with some outlets | C125 |
| What protects PIN verifiers on a till | C126 |
| When a server accepts a hard-lock report | C127 |
| Where the refund PIN check runs | C130 |
| Permission names | C50 |
| Audit | C88, C114 |
| Client-made id | C86 |
| Read-only tenant | C1 |
