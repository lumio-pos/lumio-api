# Roles, permissions and audit contract draft

Release 1, built. Paths follow `conventions.md`, "Path prefix". It follows the PRD LUM-A-32 as corrected by `questions.md`, "PRD corrections", and gives the permission names that the other drafts leave to it. Error codes use block `13`.

## Scope

- Each person holds one role, with a list of outlets, in the tenant. There is no role per outlet. Basis: proposal (C42). The assignment itself is made through the staff operations of `staff.md`.
- Release 1 ships the templates Owner, Manager and Cashier, which a tenant clones and edits. Basis: owner decision of 11 December 2026. The grants of each template are a proposal (O1.ROL, C3, C43).
- A role is a name and a list of permissions. A permission is a fixed name that Lumio defines, `<area>.<action>`. Basis: proposal (C50). The list below is collected from the permission names of the other drafts, so no operation checks a permission that is missing here.
- A permission the role lacks is refused. There is no supervisor approval, no discount ceiling and no override. Basis: owner decision of 17 December 2026. A manual discount is the permission `sales.manual-discount`, which the Cashier template lacks. Typing a price is the permission `sales.manual-price`, which the Cashier template lacks. Decided by the owner on 23 December 2026 (LUM-129). When it was added, every role that held `sales.manual-discount` got it. Settled by the session on 23 December 2026 (LUM-133).
- Every cashier refunds on a till without a PIN and without approval, and records stock. The Cashier template has `sales.refund`, `stock.view` and `stock.manage`, and an owner can take them from a role. Decided by the owner on 24 December 2026 (LUM-289). When it was decided, every role that held `sales.sell` got the ones it lacked. What is lost: a cashier can pay back a real sale in cash and keep the money. The trace stays: the person, the till, the time and the reason.
- The Owner role holds every permission, cannot be edited or deleted, and one active person always holds it. Only the Owner role holds `roles.manage`, so a manager cannot edit roles. Basis: proposal (C43).
- Never above your own rights. A caller cannot add a permission to a role that the caller lacks. A caller cannot edit, change the role of, deactivate, delete, set the PIN of, invite or cancel the invitation of a staff profile whose current role or new role holds a permission the caller lacks. The refusal is `E-130005`. Basis: PRD LUM-A-32 section 7.
- Roles are edited online in the web back office. A cashier device gets a role with its version through sync and checks permissions offline (`sync.md`, `SyncEntityType` `role`). Basis: `CLAUDE.md` "Fixed", offline selling.
- One filtered list route reads the audit log. Basis: proposal (C88).
- Not in this draft: assigning a role to a person (`staff.md`), the invitation (`auth.md`), a role per outlet (C42), and the supervisor flows listed in `questions.md`, "PRD corrections".

## Resources

Types, formats and naming follow `conventions.md`, "Money, quantities, dates and names".

### Permission list

The enum `Permission`. The three right columns show which templates hold it (Proposal, O1.ROL, C3, C43).

| Permission | Meaning | Owner | Manager | Cashier |
|---|---|---|---|---|
| `sales.sell` | Take a sale on a cashier device. Checked on the device. | yes | yes | yes |
| `sales.manual-discount` | Type a discount amount or percent. Preset discounts need no permission beyond `sales.sell`. | yes | yes | no |
| `sales.manual-price` | Type the price of an item whose sale kind is `open_price`. Checked on the device. | yes | yes | no |
| `sales.view` | List and read synced sales. | yes | yes | no |
| `sales.refund` | Refund a sale, in the back office or on a cashier device. | yes | yes | yes |
| `shifts.open` | Open a shift. Checked on the device. | yes | yes | yes |
| `shifts.close` | Close a shift. Checked on the device. | yes | yes | yes |
| `shifts.cash-movement` | Record a cash in or cash out inside a shift. Checked on the device. | yes | yes | yes |
| `shifts.view` | List and read shifts and the shift report. | yes | yes | no |
| `shifts.force-close` | Close a shift from the back office. | yes | yes | no |
| `day-close-reports.view` | Read day-close reports and the non-cash payment lists. | yes | yes | no |
| `catalogue.view` | Read categories, items and modifier groups. | yes | yes | no |
| `catalogue.manage` | Create and edit categories, items, photos and modifier groups. | yes | yes | no |
| `recipes.manage` | Create recipe versions. | yes | yes | no |
| `stock.view` | Read stock levels, the ledger and counts. | yes | yes | yes |
| `stock.manage` | Record goods in, adjustments, waste and stock counts. | yes | yes | yes |
| `costs.view` | See cost and margin fields, and type the cost of an item. Without it every `Cost` field is null and `getProfitReport` is refused (`conventions.md`, "Cost fields"). | yes | yes | no |
| `selling-settings.view` | Read tenders, bill settings, discounts, receipt settings and printers. | yes | yes | no |
| `tenders.manage` | Create and edit tenders and the tenders of an outlet. | yes | yes | no |
| `bill-settings.manage` | Edit the PBJT rate, the price mode and the outlet rate. | yes | yes | no |
| `discounts.manage` | Create and edit preset discounts. | yes | yes | no |
| `receipt-settings.manage` | Edit receipt and order ticket settings. | yes | yes | no |
| `printers.manage` | Create, edit and delete printer records of a device. | yes | yes | no |
| `reports.view` | Read the reports of the back office and the owner dashboard. The net profit needs `costs.view` and `expenses.manage` too. | yes | yes | no |
| `reports.export` | Export a report. | yes | yes | no |
| `expenses.manage` | Enter, list and delete the costs of the shop that were not paid from the drawer. | yes | yes | no |
| `staff.view` | Read staff profiles. | yes | yes | no |
| `staff.manage` | Create, edit, deactivate and delete staff profiles, set PINs, assign roles and outlets, invite to the back office. | yes | yes | no |
| `devices.view` | Read devices. | yes | yes | no |
| `devices.manage` | Create enrolment codes, rename and revoke devices. | yes | yes | no |
| `outlets.view` | Read outlets and legal entities. | yes | yes | no |
| `outlets.manage` | Create, edit and archive outlets and legal entities, rename the tenant. | yes | no | no |
| `roles.view` | Read permissions and roles. | yes | yes | no |
| `roles.manage` | Create, edit and delete roles. Held by the Owner role only. | yes | no | no |
| `billing.view` | Read the subscription, the price and invoices. Web only. | yes | no | no |
| `billing.manage` | Change the billing interval. Web only. | yes | no | no |
| `audit.view` | Read the audit log of the tenant, all outlets. | yes | yes | no |
| `support-access.manage` | See who of Lumio support asks to read the sales, allow, refuse and end it, and read the history (`support-access.md`). Not built yet (LUM-360). | yes | no | no |

The Manager keeps `roles.view` to pick a role when assigning one. Names in a role are exactly these strings. The area is the part before the dot. A new permission is added by a release of the API, never by a tenant. A client skips a permission name it does not know, because a release of the API can add one. `getSubscriptionStatus` and `getTenant` need only a sign-in, and no permission is named for them.

Staff PIN, enrolment code and device credential operations are called with the device credential or through `staff.manage` and `devices.manage`. They add no permission here.

### Permission (response row)

`PermissionInfo`, one row of `listPermissions`.

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `code` | string, enum `Permission` | required | read-only | The permission name. |
| `area` | string | required | read-only | The part of `code` before the dot, such as `sales`. |
| `description` | string | required | read-only | One English sentence on what the permission allows. |

### Role

A role of the tenant. The sync pull sends this object as the body of the `role` entity (`sync.md`), so a device can check permissions offline.

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `id` | string, uuid | required | read-only | Role id. |
| `name` | string | required | 1 to 60 characters, unique per tenant ignoring letter case | Label, such as "Cashier". |
| `isOwner` | boolean | required | read-only | True for the Owner role. It cannot be edited or deleted. |
| `permissions` | array of string, enum `Permission` | required | unique values | The permissions of the role. The Owner role always lists all of them. |
| `version` | integer, int32 | required | read-only, from 1 | Goes up by one each time the name or the permissions change. A device compares it to its copy. |
| `createdAt` | string, date-time | required | read-only | |
| `updatedAt` | string, date-time | required | read-only | |

A new tenant gets three roles, Owner, Manager and Cashier, with the grants of the table above (`auth.md`, `confirmRegistration`). Manager and Cashier are ordinary roles.

A cashier records stock on a till, which has the products from its pull. The stock pages of the back office need `catalogue.view` too, which the template does not have, so an owner adds it for a cashier who records stock there. Whoever holds `stock.manage` types the cost of goods in, also without `costs.view`, and a wrong cost moves the average cost of the item. Settled by the session on 25 December 2026 (LUM-289).

### RoleCreate (request body)

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `id` | string, uuid | required | client-made | Id of the new role. |
| `name` | string | required | as `Role.name` | Name of the new role. |
| `sourceRoleId` | string, uuid | required | an existing role of the tenant | The role to copy the permissions from. |

### RoleUpdate (request body)

Any of these fields. A field that is absent stays as it is.

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `name` | string | optional | as `Role.name` | New name. |
| `permissions` | array of string, enum `Permission` | optional | unique values, never `roles.manage` | The whole new list. It replaces the old one. |

### AuditEvent

One entry of the audit log. The log is written, never edited or deleted. Every write of the API records its entry (`conventions.md`, "Credentials and permissions"). The server sets every field.

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `id` | string, uuid | required | read-only | Entry id. |
| `at` | string, date-time | required | read-only | When the write happened, UTC. |
| `actorStaffId` | string, uuid | nullable | read-only | The staff member who acted. For a device call it is the `staffId` of the call, or the person of its `x-lumio-staff` header (`devices.md`, "The signed person"). |
| `actorDeviceId` | string, uuid | nullable | read-only | The device the call came from. At least one of the two actor fields is set. |
| `action` | string | required | read-only | What happened, as `<entityType>.<verb>`, such as `role.update`, except that `item_photo.upload` and `item_photo.delete` have the entity type `item`, and `stock_adjustment.create` and `waste_entry.create` have `stock_movement`. Each area names its actions with its operations. The entry `staff.lock` is described in `staff.md`, "Audit actions". |
| `entityType` | string | required | read-only | Kind of record, snake_case, such as `role` or `staff`. |
| `entityId` | string, uuid | required | read-only | The record. |
| `before` | object | nullable | read-only | The changed fields before the write. Null when the entry holds no earlier values, as for a create. |
| `after` | object | nullable | read-only | The changed fields after the write. Null when the entry holds no new values, as for a delete. |

An entry never holds a password, a PIN, a verifier, a token or a hash. A price change holds the old and the new price (`catalogue.md`).

## Operations

Rules for every operation below, unless the operation says otherwise:

- Paths, envelope and error body: `conventions.md`, "Path prefix" and "Envelope, errors and request id". Shared failures (`invalid_body`, `invalid_query`, `invalid_cursor`, `id_conflict`, `tenant_read_only`, 500, 503) and the 401 and 403: "Shared failures", and `auth.md`, "Operations". Lists: "Paging and sorting". Creates: "Creating a record".
- Caller: web back office with a session and, on unsafe methods, the CSRF header (`auth.md`, "Credentials"). A bearer token gets 401 `E-110006`.
- Tags: `roles` for the role operations, `audit` for the audit list.
- A role write is refused with `tenant_read_only` in a `read_only` tenant. Reads and the audit list work (`conventions.md`, "Read-only tenant").
- A role write records the audit entry `role.create`, `role.update` or `role.delete`.
- A role change applies to a signed-in user at their next request, and to a device at its next sync.

### listPermissions

- Method and path: `GET /permissions`
- Permission: `roles.view`.
- Request: query `page`, `pageSize`.
- Response: 200, `result` is an array of `PermissionInfo`, offset paging.
- Rules: returns every permission in the order of the table above.
- Status: Proposal (O1.ROL, C50).

### listRoles

- Method and path: `GET /roles`
- Permission: `roles.view`.
- Request: query `page`, `pageSize`, `sort` (`name`, `createdAt`, default `name`).
- Response: 200, `result` is an array of `Role`, offset paging.
- Status: Proposal (O1.ROL).

### getRole

- Method and path: `GET /roles/{roleId}`
- Permission: `roles.view`.
- Request: path `roleId` (uuid).
- Response: 200, `result` is `Role`.
- Errors: 404 `E-130003`.
- Status: Proposal (O1.ROL).

### createRole

- Method and path: `POST /roles`
- Permission: `roles.manage`.
- Request: body `RoleCreate`.
- Response: 201, `result` is `Role`. 200 on a repeat of the same `id` and body.
- Errors: 403 `E-130005` the source role holds a permission the caller lacks. 404 `E-130003` the source role. 409 `E-130002` `name`. 409 `id_conflict`.
- Rules: the new role starts as a copy of the permissions of `sourceRoleId` with version 1, except `roles.manage`, which is never copied, so a clone of the Owner role lacks it. The Owner role can be a source. A copy adds every permission it holds to the new role, so it follows "Never above your own rights" (`E-130005`). Settled by the session on 19 December 2026.
- Status: Decided that tenants clone templates (11 December 2026). Proposal for the shape (O1.ROL, C86).

### updateRole

- Method and path: `PATCH /roles/{roleId}`
- Permission: `roles.manage`.
- Request: path `roleId`. Body `RoleUpdate`.
- Response: 200, `result` is `Role`.
- Errors: 403 `E-130001` the Owner role. 403 `E-130005`. 404 `E-130003`. 409 `E-130002` `name`. 400 `E-130008` `permissions.<n>`.
- Rules: `version` goes up by one in the same statement, and only when something changed. A body that changes nothing writes nothing and records no audit entry. A permission outside the enum is `invalid_body` on its array position. The list may not hold `roles.manage` (`E-130008`). No permission may be added that the caller lacks (`E-130005`, "Scope"). Today only the Owner role can call, so the check protects the same rule in `staff.md` and `auth.md`, which let a manager assign roles.
- Status: Proposal (O1.ROL, C43).

### deleteRole

- Method and path: `DELETE /roles/{roleId}`
- Permission: `roles.manage`.
- Request: path `roleId`.
- Response: 200, `result` is `null` (`EmptySuccessBody`).
- Errors: 403 `E-130001` the Owner role. 404 `E-130003`. 409 `E-130004` a staff profile holds the role.
- Rules: a role in use cannot be deleted, so a concurrent assignment cannot slip past the check. The caller changes the role of those staff first. A deleted role reaches devices as a tombstone in the pull (`sync.md`).
- Status: Proposal (O1.ROL).

### listAuditEvents

- Method and path: `GET /audit-events`
- Permission: `audit.view`.
- Request: query `cursor`, `limit`, `from` (inclusive, date-time), `to` (exclusive, date-time), `entityType`, `entityId` (uuid), `actorStaffId` (uuid), `actorDeviceId` (uuid), `action`, `excludeAction`. `entityType` takes one kind or up to 10 separated by commas, and `excludeAction` leaves one action out.
- Response: 200, `result` is an array of `AuditEvent`, cursor paging.
- Rules: the audit log is tenant-wide: `audit.view` reads the entries of all outlets, whatever the outlet scope of the caller. Newest first, by `at` and then `id`, so entries with the same time never skip or repeat across pages. There is no `sort`. Each filter is an exact match and the filters combine with and, `action` and `excludeAction` too. An empty part of `entityType`, or more than 10, is `invalid_query`. A malformed cursor is `invalid_cursor`.
- Status: Proposal (C88). Cursor paging because the log is long (`conventions.md`, "Paging and sorting").

### Error codes for block 13

- `E-130001`: status 403. The Owner role cannot be edited or deleted.
- `E-130002`: status 409, field `name`. A role with this name exists.
- `E-130003`: status 404. Role not found.
- `E-130004`: status 409. A staff profile holds the role.
- `E-130005`: status 403. The caller breaks the rule "never above your own rights" ("Scope"). The staff, PIN and invitation operations raise it too, and so does a new role or a deactivation from a till for a profile with a back-office account (`staff.md`).
- `E-130007`: status 409. The change would leave the tenant without an active person holding the Owner role. The staff operations raise it when they deactivate, delete or move the last one, or take the last one that works in all outlets out of all outlets. Only an active profile with a back-office account keeps the tenant owned, so an Owner profile without an account does not count. Settled by the session on 19 December 2026. An Owner that works in all outlets is replaced only by one that does too, because the catalogue, the settings and the outlets need all outlets. Settled by the session on 22 December 2026 (LUM-109).
- `E-130008`: status 400, field `permissions.<n>`. `roles.manage` is held by the Owner role only.

All seven are proposals (O1.ROL, C43).

## Open questions

The questions and their proposed answers are in `questions.md`. This table maps the ids used above to its rows.

| Id here | Row in `questions.md` |
|---|---|
| Permission list and template grants | O1.ROL |
| Cost permission | C3 |
| Role per person | C42 |
| Roles edited by the Owner role only | C43 |
| Permission names | C50 |
| Audit log read | C88 |
| Audit in the same transaction | C114 |
| Client-made id | C86 |
| Read-only tenant | C1 |
| Offline permission check, refused ops | C10 |
