# Tenant, outlets and legal entities contract draft

Release 1, built. Paths follow `conventions.md`, "Path prefix". It follows the PRD LUM-A-34 as corrected by `questions.md`, "PRD corrections", and adds the outlet fields that `sync.md` leaves to this area. Error codes use block `18`.

## Scope

- A tenant has outlets, and an outlet may belong to a legal entity. There is no brand level. Basis: `CLAUDE.md` "Fixed" (tenant model of 10 December 2026).
- The tenant is read and renamed. Basis: PRD LUM-A-34 gap 6, proposal. The tenant is created by `confirmRegistration` (`auth.md`). It has no outlet at first: the owner creates the first one here.
- An outlet has a name, an address, a phone number, a time zone, a business-day cut-off, an optional legal entity and an active flag. Only the name and the time zone are required. Basis: PRD LUM-A-34, C48.
- The time zone is one of three IANA zones, `Asia/Jakarta`, `Asia/Makassar` or `Asia/Jayapura`, and no route lists them. Basis: PRD LUM-A-34, C89. The cut-off is `00:00` unless set. A new cut-off or time zone applies from the next business date of the outlet that the new values also start (the rule is under `updateOutlet`). Basis: PRD LUM-A-34 for the cut-off. The same rule for the time zone is a proposal (C124).
- An outlet is archived, never deleted, and there is no unarchive in release 1. Basis: C90. The rest is a proposal (assessment: smallest slice).
- A legal entity is a named record that outlets point at. It has no tax number in release 1. Basis: PRD LUM-A-34 story 6, proposal.
- Adding an outlet changes the next invoice (`billing.md`, "InvoiceLine"). Basis: the owner decision of 18 December 2026. The web back office warns before the add. No route announces the charge (PRD LUM-A-34 gap 10, assessment).
- Not in this draft: the tender list, bill settings and receipt settings of an outlet (`selling-settings.md`), the devices of an outlet (`devices.md`), the staff of an outlet (`staff.md`), the dashboard totals per outlet (`reports-owner-app.md`), a tax number of the tenant (`billing.md` keeps `buyerTaxId` null until a later release sets it, C76), and a time zone list (C89).

## Resources

Types, formats and naming follow `conventions.md`, "Money, quantities, dates and names". The outlet scope rule is `conventions.md`, "Outlet scope", and which outlets a caller holds comes from the session (`auth.md`, `Session.outletIds`).

### Tenant

The business that holds the subscription. One per account in release 1 (`auth.md`).

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `id` | string, uuid | required | read-only | Tenant id. |
| `name` | string | required | 1 to 100 characters, no blank at either end, no control character | Business name. Set at sign-up from `businessName`. |
| `createdAt` | string, date-time | required | read-only | |
| `updatedAt` | string, date-time | required | read-only | |

### TenantUpdate (request body)

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `name` | string | required | as `Tenant.name` | New business name. |

### Outlet

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `id` | string, uuid | required | read-only | Outlet id. |
| `name` | string | required | 1 to 100 characters, no blank at either end, no control character | Name shown in every client. Not unique. |
| `address` | string | nullable | 1 to 300 characters, as `name` | Street address, shown in the back office. A receipt prints `headerText` of the receipt settings, not this. `null` means none. |
| `phone` | string | nullable | 1 to 32 characters, as `name` | Phone number as typed. `null` means none. |
| `receiptPrefix` | string | nullable | 1 to 12 characters, pattern `^[A-Z0-9]+([-/.][A-Z0-9]+)*$` | The front part of the receipt numbers of the outlet, as in `FUTURA-A-000001`. Not unique: two outlets with the same one can have the same receipt number. `null`, as every outlet starts, means the till makes it. Owner decision of 26 December 2026 (LUM-394). |
| `legalEntityId` | string, uuid | nullable | an existing legal entity of the tenant | The legal entity the outlet belongs to. `null` means none. |
| `timeZone` | string, enum `OutletTimeZone` | required | | Zone that business dates are worked out in. |
| `businessDayCutoff` | string | required | pattern `^([01][0-9]\|2[0-3]):[0-5][0-9]$`, default `00:00` | Local time at which a business date starts, in `timeZone`. A sale before it belongs to the previous date. |
| `businessDayEffectiveFrom` | string, date-time | nullable | read-only | The instant T2 from which `timeZone` and `businessDayCutoff` apply, when they were changed (`updateOutlet`). Instants before it keep the earlier values. `null` when they never changed. A value in the future means a change is waiting. |
| `currentBusinessDate` | string, date | required | read-only | The business date of the outlet at the time of the request, by the time zone and the cut-off in force then, so a change that waits for `businessDayEffectiveFrom` does not count yet. Added for LUM-165. |
| `isActive` | boolean | required | read-only | `false` means archived: no new device, staff assignment or enrolment code, kept for history and reports. |
| `createdAt` | string, date-time | required | read-only | |
| `updatedAt` | string, date-time | required | read-only | |

Enum `OutletTimeZone`:

- `Asia/Jakarta`: WIB, UTC+7.
- `Asia/Makassar`: WITA, UTC+8.
- `Asia/Jayapura`: WIT, UTC+9.

### OutletCreate (request body)

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `id` | string, uuid | required | client-made | Id of the new outlet. |
| `name` | string | required | as `Outlet.name` | |
| `timeZone` | string, enum `OutletTimeZone` | required | | |
| `address` | string | optional, nullable | as `Outlet.address` | Absent or `null` means none. |
| `phone` | string | optional, nullable | as `Outlet.phone` | Absent or `null` means none. |
| `legalEntityId` | string, uuid | optional, nullable | as `Outlet.legalEntityId` | Absent or `null` means none. |
| `businessDayCutoff` | string | optional | as `Outlet.businessDayCutoff` | Absent means `00:00`. |

### OutletUpdate (request body)

Any of these fields. A field that is absent stays as it is. `address`, `phone`, `receiptPrefix` and `legalEntityId` accept `null` to clear them.

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `name` | string | optional | as `Outlet.name` | |
| `timeZone` | string, enum `OutletTimeZone` | optional | | See `updateOutlet`. |
| `businessDayCutoff` | string | optional | as `Outlet.businessDayCutoff` | See `updateOutlet`. |
| `address` | string | optional, nullable | as `Outlet.address` | |
| `phone` | string | optional, nullable | as `Outlet.phone` | |
| `receiptPrefix` | string | optional, nullable | as `Outlet.receiptPrefix`, small letters allowed | Small letters are stored as capitals. See `updateOutlet`. |
| `legalEntityId` | string, uuid | optional, nullable | as `Outlet.legalEntityId` | |

### LegalEntity

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `id` | string, uuid | required | read-only | Legal entity id. |
| `name` | string | required | 1 to 200 characters, no blank at either end, no control character | Registered name, such as "PT Kopi Nusantara". Not unique. |
| `createdAt` | string, date-time | required | read-only | |
| `updatedAt` | string, date-time | required | read-only | |

`LegalEntityCreate` has `id` (uuid, client-made) and `name`. `LegalEntityUpdate` has `name`, required.

### DeviceOutletConfig, fields of this area

`sync.md` defines `DeviceOutletConfig` as the body of the `outlet` pull entity and leaves these eight fields to this area. They are added to it. Proposal (O1.OUT, C124).

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `name` | string | required | as `Outlet.name` | Outlet name for the till header. |
| `address` | string | nullable | as `Outlet.address` | Street address (LUM-298). |
| `phone` | string | nullable | as `Outlet.phone` | Phone number (LUM-298). |
| `receiptPrefix` | string | nullable | as `Outlet.receiptPrefix` | The front part of the receipt numbers (`sync.md`, `SaleCreatePayload.receiptNumber`). `null`, or an API that does not send it yet, means the till makes it. |
| `timeZone` | string, enum `OutletTimeZone` | required | | The latest saved value, for display. The server works out every business date at ingest, so the till never does. |
| `businessDayCutoff` | string | required | as `Outlet.businessDayCutoff` | The latest saved value. The till uses it only to restart its daily order sequence. |
| `businessDayEffectiveFrom` | string, date-time | nullable | | As `Outlet.businessDayEffectiveFrom`. Before this instant the till keeps the values it held. |
| `deviceLetter` | string | required | one letter `A` to `Z` | The letter of the pulling device, which starts its order numbers (`sync.md`, `SaleCreatePayload.orderNumber`). The server fills it from the device row when it builds the body for that device. It is not part of the shared outlet record and does not change inside one `deviceEpoch` (`devices.md`). |

The first build of `pullChanges` (LUM-48) sent these fields without `address`, `phone` and `receiptPrefix`, and no other: `pbjtRate`, `isTaxInclusive`, the receipt texts, `paperWidth`, `orderTicketEnabled`, `tenders` and `printers` of `sync.md`, `DeviceOutletConfig` join the body in the issue of the area that owns each, with the bump of the cursor prefix that `sync.md` describes, so a device that holds an older body downloads it again. Settled by the session on 20 December 2026 (LUM-48). `pbjtRate`, `isTaxInclusive` and `tenders` are built (LUM-50, `sync.md`, "Cursor text"), and so are the receipt texts, `paperWidth`, `orderTicketEnabled` and `printers` (LUM-52), so the body now holds all of them. A schedule change that is still waiting is sent as its new values with `businessDayEffectiveFrom`, because the till uses the cut-off only to restart its order sequence.

## Operations

Rules for every operation below, unless the operation says otherwise:

- Paths, envelope and error body: `conventions.md`, "Path prefix" and "Envelope, errors and request id". Shared failures (`invalid_body`, `invalid_query`, `id_conflict`, `tenant_read_only`, 500, 503): "Shared failures". Lists: "Paging and sorting". Creates: "Creating a record". Outlet scope: "Outlet scope". Read-only tenant: "Read-only tenant". The 401 and 403 for a missing sign-in or permission are in `auth.md`, "Operations".
- Reads accept `session` or `bearer`, so the owner app can show outlets. Writes accept `session` with `csrf`. `getOutlet` and `updateOutlet` also serve a till for its staff member, for the outlet of the till only (`conventions.md`, "Credentials and permissions"). Settled by the session on 25 December 2026 (LUM-297). A credential the route does not take answers 401 `E-110006` (`auth.md`, "Credentials").
- Tags: `tenant` for the tenant operations, `outlets` for the outlet and legal entity operations.
- Every write records its audit entry (`conventions.md`, "Credentials and permissions"). The actions are under "Audit actions".

### getTenant

- Method and path: `GET /tenant`
- Security: `session`, or `bearer`.
- Permission: none, a sign-in only (`roles.md`).
- Request: no parameters.
- Response: 200, `result` is `Tenant`.
- Errors: none besides the shared 401.
- Status: Proposal (PRD LUM-A-34 gap 6).

### updateTenant

- Method and path: `PATCH /tenant`
- Security: `session` with `csrf`.
- Permission: `outlets.manage`.
- Request: body `TenantUpdate`.
- Response: 200, `result` is `Tenant`.
- Errors: 403 `E-180002`. 403 `tenant_read_only`.
- Rules: a user who does not work in all outlets gets `E-180002`, because the name applies in every outlet (settled by the session on 24 December 2026, LUM-252). A name equal to the current one changes nothing. Issued invoices keep their `buyerName` (`billing.md`).
- Status: Proposal (PRD LUM-A-34 gap 6).

### listOutlets

- Method and path: `GET /outlets`
- Security: `session`, or `bearer`.
- Permission: `outlets.view`.
- Request: query `page`, `pageSize`, `sort` (`name`, `createdAt`, default `name`), `isActive`, `legalEntityId`.
- Response: 200, `result` is an array of `Outlet`, offset paging.
- Rules: shows only the outlets the caller holds, and `meta.total` counts only those. Ties sort by `id`. Without `isActive` the list holds active and archived outlets.
- Status: Proposal (PRD LUM-A-34 stories 4 and 5).

### getOutlet

- Method and path: `GET /outlets/{outletId}`
- Security: `session`, `bearer`, or `device` with `x-lumio-staff`.
- Permission: `outlets.view`.
- Request: path `outletId` (uuid).
- Response: 200, `result` is `Outlet`.
- Errors: 403 `E-180002`. 404 `E-180001`.
- Status: Proposal (PRD LUM-A-34 story 5, C110).

### createOutlet

- Method and path: `POST /outlets`
- Security: `session` with `csrf`.
- Permission: `outlets.manage`.
- Request: body `OutletCreate`.
- Response: 201, `result` is `Outlet`. 200 on a repeat of the same `id` and body.
- Errors: 403 `E-180002`. 403 `tenant_read_only`. 409 `id_conflict`. A `legalEntityId` that does not exist is `invalid_body` on that field.
- Rules: a caller that does not work in all outlets is refused with `E-180002`, because the new outlet would be outside its scope. The new outlet starts with the cash tender only, no bill settings override and the default receipt settings (`selling-settings.md`). It has no devices and no staff until they are assigned. A tenant in `read_only` gets `tenant_read_only`, unless it has no outlet that is not archived (`conventions.md`, "Read-only tenant").
- Status: Decided that outlets exist with a time zone (owner decision of 10 December 2026). Proposal for the rest (C48, C86).

### updateOutlet

- Method and path: `PATCH /outlets/{outletId}`
- Security: `session` with `csrf`, or `device` with `x-lumio-staff`.
- Permission: `outlets.manage`.
- Request: path `outletId`. Body `OutletUpdate`.
- Response: 200, `result` is `Outlet`.
- Errors: 403 `E-180002`. 403 `tenant_read_only`. 404 `E-180001`. 409 `E-180004`. A `legalEntityId` that does not exist is `invalid_body` on that field.
- Rules: a change to `timeZone` or `businessDayCutoff` takes effect at T2. T1 is the next start of a business date under the values in force. T2 is the first instant at or after T1 at which the new values also start a business date. Between T1 and T2 the old values stay, so a business date around the change can be shorter or longer than 24 hours. Until then `businessDayEffectiveFrom` holds T2. A second change before it replaces the first. A sale, refund or shift whose instant is before it keeps the earlier values for its business date, even when it syncs later. The business date of a stored record never changes (team item 21). A change whose first new business date would be earlier than the date running just before T2 is refused as `invalid_body` on `businessDayCutoff`. That happens only when a move to a zone further west comes with a cut-off late in the evening, and it can be made in two steps: the zone, then the cut-off after its T2. Settled by the session on 19 December 2026 (C124). A till changes only `name`, `address` and `phone`: `legalEntityId`, `timeZone` or `businessDayCutoff` in its body, also as `null`, is `E-100005` on that field.
- A new `receiptPrefix` reaches the tills of the outlet at their next pull, and until then they write the old one. Stored sales keep their receipt number, and the counter of a till goes on. Nobody can change the letter or the counter, because tills number without a connection (LUM-394).
- Status: Decided for the cut-off rule (PRD LUM-A-34). Proposal for the time zone (C124).

### archiveOutlet

- Method and path: `POST /outlets/{outletId}/archive`
- Security: `session` with `csrf`.
- Permission: `outlets.manage`.
- Request: path `outletId`. No body.
- Response: 200, `result` is `Outlet` with `isActive` false.
- Errors: 403 `E-180002`. 403 `tenant_read_only`. 404 `E-180001`. 409 `E-180003`.
- Rules: refused while any device of the outlet is not revoked, whether it is `active` or `locked`. A device that is revoked but has not pushed its outbox yet does not block it. On an outlet that is archived already it changes nothing and returns the record, so a repeat is safe. Only the first archive is audited. The outlet stays in reports. It counts for billing until the end of its period (`billing.md`, C105). The staff assigned to it keep the assignment.
- Status: Proposal (C90). The check against devices that are not revoked is C90.

### listLegalEntities

- Method and path: `GET /legal-entities`
- Security: `session`, or `bearer`.
- Permission: `outlets.view`.
- Request: query `page`, `pageSize`, `sort` (`name`, `createdAt`, default `name`).
- Response: 200, `result` is an array of `LegalEntity`, offset paging.
- Rules: a legal entity belongs to the tenant, not to an outlet, so the list ignores the outlet scope.
- Status: Proposal (PRD LUM-A-34 story 6).

### createLegalEntity

- Method and path: `POST /legal-entities`
- Security: `session` with `csrf`.
- Permission: `outlets.manage`.
- Request: body `LegalEntityCreate`.
- Response: 201, `result` is `LegalEntity`. 200 on a repeat of the same `id` and body.
- Errors: 403 `E-180002`. 403 `tenant_read_only`. 409 `id_conflict`.
- Rules: a user who does not work in all outlets gets `E-180002`, because a legal entity belongs to the tenant and not to an outlet (settled by the session on 24 December 2026, LUM-252).
- Status: Proposal (PRD LUM-A-34 story 6, C86).

### updateLegalEntity

- Method and path: `PATCH /legal-entities/{legalEntityId}`
- Security: `session` with `csrf`.
- Permission: `outlets.manage`.
- Request: path `legalEntityId` (uuid). Body `LegalEntityUpdate`.
- Response: 200, `result` is `LegalEntity`.
- Errors: 403 `E-180002`. 403 `tenant_read_only`. 404 `E-180005`.
- Rules: a user who does not work in all outlets gets `E-180002`, as in `createLegalEntity`.
- Status: Proposal (PRD LUM-A-34 story 6).

### Audit actions

The actions this area writes. The entry shape is `AuditEvent` in `roles.md`.

| Action | Entity type | Written by |
|---|---|---|
| `tenant.update` | `tenant` | `updateTenant` |
| `outlet.create` | `outlet` | `createOutlet` |
| `outlet.update` | `outlet` | `updateOutlet` |
| `outlet.archive` | `outlet` | `archiveOutlet` |
| `legal_entity.create` | `legal_entity` | `createLegalEntity` |
| `legal_entity.update` | `legal_entity` | `updateLegalEntity` |

Proposal (C88, C114).

### Error codes for block 18

- `E-180001`: status 404. Outlet not found. An outlet of another tenant is not found either.
- `E-180002`: status 403. The outlet is outside the caller's scope, or the caller works in some outlets only and the operation needs all of them. The staff and device operations raise it too.
- `E-180003`: status 409. The outlet has a device that is not revoked, so it cannot be archived.
- `E-180004`: status 409. The outlet is archived. The staff and device operations raise it too.
- `E-180005`: status 404. Legal entity not found.

All five are proposals (C90, C110). `E-180001` and `E-180002` follow the rule of `conventions.md`, "Outlet scope".

## Open questions

The questions and their proposed answers are in `questions.md`. This table maps the ids used above to its rows.

| Id here | Row in `questions.md` |
|---|---|
| Outlet defaults | C48 |
| Time zone list | C89 |
| Archive check | C90 |
| Business day rule after a change | C124 |
| Outlet scope | C110 |
| Billing of added and archived outlets | C23, C105 |
| Audit | C88, C114 |
| Client-made id | C86 |
| Read-only tenant | C1 |
| Per-outlet tenders and availability | O1.OUT |
| Business dates | 21 |
| Tax number of the tenant | C76 |
