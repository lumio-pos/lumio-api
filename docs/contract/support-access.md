# Support access contract draft

Not built yet (LUM-360). The side of the shop: a person of the tenant sees who of Lumio support asks to read its sales, allows or refuses it, ends an access, and reads what support did with it. The side of Lumio staff, with the states and the rules of an access, is in `platform.md`, "Support access". Paths follow `conventions.md`, "Path prefix". Error codes use block `19`.

## Scope

- Nobody of Lumio reads the sales of a tenant before the tenant allowed it, the Owner role of the console included. Basis: owner decision of 23 December 2026 (LUM-153).
- An access belongs to the one person of Lumio who asked. It reaches all outlets, and nothing can be changed with it. How long it lasts and what ends it: `platform.md`, "Support access".
- Every read of support is in a history that the tenant can open and nobody can change.
- The web back office only. The owner app is read-only (`CLAUDE.md`, "Fixed"), and a till has no route here.
- The operations and the names in this file are a proposal: the proposal of the console developer leaves this side open, and the web back office has no design for it yet.
- Not in this draft: an access that the tenant offers without a request, an access to one outlet only, a reason for a refusal, and an email or a push for a new request ("Open questions").

## Resources

Types, formats and naming follow `conventions.md`, "Money, quantities, dates and names".

### Permission

`support-access.manage` in `Permission` (`roles.md`, "Permission list") covers every operation of this file.

The person must also work in all outlets, else 403 `E-180002`, because an access reaches the sales of all of them. That counts for the reads too, because the history names receipts of every outlet.

### SupportAccessRequest

One request of one person of Lumio, with its answer.

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `id` | string, uuid | required | read-only | The request. |
| `staffName` | string | required | read-only | The person of Lumio who asked, with the name they had then. It never holds their email. |
| `reason` | string | required | read-only, 1 to 200 characters | Why they ask, in their own words. |
| `state` | string, enum `SupportAccessState` | required | read-only | `waiting`, `refused`, `running` or `ended` (`platform.md`, "SupportAccessState"). |
| `requestedAt` | string, date-time | required | read-only | |
| `answerBy` | string, date-time | required | read-only | 7 days after `requestedAt`. A request without an answer ends then. |
| `answeredAt` | string, date-time | nullable | read-only | When the tenant allowed or refused it. `null` without an answer. |
| `answeredByName` | string | nullable | read-only | Who answered, with the name they had then. `null` without an answer. |
| `expiresAt` | string, date-time | nullable | read-only | The latest end, 24 hours after the tenant allowed it. `null` unless it was allowed. |
| `endedAt` | string, date-time | nullable | read-only | When it ended, whatever ended it. `null` while it waits or runs, and for a refused one. |
| `endedByName` | string | nullable | read-only | The person of the tenant who ended the access, with the name they had then. `null` when nobody of the tenant did. |

### SupportAccessEvent

One entry of the history. The server sets every field.

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `id` | string, uuid | required | read-only | |
| `at` | string, date-time | required | read-only | Server time. |
| `requestId` | string, uuid | required | read-only | The `SupportAccessRequest` it belongs to. |
| `actorKind` | string, enum | required | read-only, `lumio_staff` or `shop` | `lumio_staff`: the person of Lumio. `shop`: a person of the tenant. |
| `actorName` | string | required | read-only | The name of the person at that time. |
| `action` | string | required | read-only | One of the actions `support_access.*` of `platform.md`, "Audit actions". A client shows one that it does not know as it is. |
| `details` | object | nullable | read-only | The keys of the log of the console (`platform.md`, "Audit actions"), and for `support_access.open_sale` also `receiptNumber`, which only this history has. |

## Operations

Rules for every operation below:

- Paths, envelope and error body: `conventions.md`, "Path prefix" and "Envelope, errors and request id". Shared failures (`invalid_query`, `invalid_cursor`, 500, 503): "Shared failures". Lists: "Paging and sorting". The 401 and 403 for a missing sign-in or permission: `auth.md`, "Operations".
- Caller: the web back office with `session`, and `csrf` on unsafe methods. Any other credential answers 401 `E-110006`.
- Permission: `support-access.manage`, and all outlets ("Permission").
- Tag: `support-access`.
- Subscription: every operation works in every state, `read_only` and a suspension included (`conventions.md`, "Read-only tenant"). A tenant that cannot sell may need support the most, and it must always be able to end an access.
- A request of another tenant answers 404 `E-190001`, the same as an unknown id.
- Each of the three writes locks the request, so of two answers at the same moment the first one counts. After the lock it checks the session, the permission and all outlets again, so a deactivation or a role change that commits first counts (`auth.md`, "Operations").
- `lumio_app` can only read the requests and the history, and a row lock in PostgreSQL needs the right to update. So two functions of `lumio_owner` do the work, in one transaction of the API. The first locks the request and returns it. Then the API makes its checks as `lumio_app`. The second stores the answer and writes the entry of the history and that of the console. It locks the request again and refuses an answer that does not fit its state, so a call without the first is safe too. Both take the tenant from the transaction (`app.tenant_id`), never as an argument, and neither changes nor clears it.
- The three writes record their entry in the audit log of the tenant, in the history and in the log of the console, all in the transaction of the write.

### listSupportAccessRequests

- Method and path: `GET /support-access-requests`
- Request: query `page`, `pageSize`, `state` (`SupportAccessState`).
- Response: 200, `result` is an array of `SupportAccessRequest`, offset paging.
- Errors: 403 `E-180002`.
- Rules: newest first, by `requestedAt` and then `id`. There is no `sort`. `state=waiting` gives the requests that need an answer, and `state=running` the people who can read now.
- Status: Proposal (LUM-360).

### allowSupportAccess

- Method and path: `POST /support-access-requests/{requestId}/allow`
- Request: no body.
- Response: 200, `result` is the `SupportAccessRequest`, now `running`.
- Errors: 403 `E-180002`. 404 `E-190001`. 409 `E-190002`.
- Rules: the access starts at once and ends 24 hours later. A repeat while the access runs answers 200 and changes nothing, so it adds no time and no entry. The back office shows who asks, the reason and what the person can read ("What an access opens") before it sends.
- Status: Decided that the shop allows it first (owner, 23 December 2026) and that it lasts 24 hours (PRD "Platform console"). Proposal for the shape (LUM-360).

### refuseSupportAccess

- Method and path: `POST /support-access-requests/{requestId}/refuse`
- Request: no body.
- Response: 200, `result` is the `SupportAccessRequest`, now `refused`.
- Errors: 403 `E-180002`. 404 `E-190001`. 409 `E-190002`.
- Rules: a repeat answers 200 and changes nothing. Support sees that it was refused and not why, and can ask again at once with a new request.
- Status: Settled by the session on 25 December 2026 for the rules. Proposal for the shape (LUM-360).

### endSupportAccess

- Method and path: `POST /support-access-requests/{requestId}/end`
- Request: no body.
- Response: 200, `result` is the `SupportAccessRequest`, now `ended`.
- Errors: 403 `E-180002`. 404 `E-190001`. 409 `E-190003`.
- Rules: it ends the access of this one person only. An access that has ended already, by anybody or by its 24 hours, answers 200 and changes nothing. A read at the same moment: `platform.md`, "Support access".
- Status: Settled by the session on 25 December 2026 for the rules. Proposal for the shape (LUM-360).

### listSupportAccessEvents

- Method and path: `GET /support-access-events`
- Request: query `cursor`, `limit`, `requestId` (uuid).
- Response: 200, `result` is an array of `SupportAccessEvent`, cursor paging.
- Errors: 403 `E-180002`.
- Rules: newest first, by `at` and then `id`. There is no `sort`. An unknown `requestId` gives an empty list. It holds the requests, the answers, the ends and every read of support. What makes an entry, and what does not, is in `platform.md`, "What a read writes".
- Status: Proposal (LUM-360).

### What an access opens

The person of Lumio who was allowed reads the following, for all outlets. Nothing limits how old it is:

- Every sale, as `listSales` and `getSale` show it: items, prices, discounts, taxes, notes, payments with their reference numbers, refunds, and the names of the staff and the tills. Never what an item costs, and no recipe.
- Every failed operation of a till, with the part of its content that is listed in `platform.md`, "PlatformFailedOperationDetail".

Nothing else opens. What no read returns: `platform.md`, "How a read reaches the rows of a shop".

### Audit actions

The entries of the audit log of the tenant (`roles.md`, "AuditEvent"). `entityType` is `support_access` and `entityId` is the request. The actor is the signed-in person.

| Action | `before` | `after` |
|---|---|---|
| `support_access.allow` | none | `staffName`, `reason`, `expiresAt` |
| `support_access.refuse` | none | `staffName`, `reason` |
| `support_access.end` | none | `staffName` |

A request and a read of support are not in this log. An entry there names a staff member or a till of the tenant (constraint `audit_event_actor_check`), and a person of Lumio is neither. They are in the history only.

### How long it is kept

The requests and the history stay until the data of the tenant is deleted (`billing.md`, "Data retention"), as the audit log of the tenant does. The log of the console keeps its own copy for 3 years.

### Error codes for block 19

- `E-190001`: status 404. Support access request not found.
- `E-190002`: status 409. The request does not wait for this answer: it was answered the other way, it is past its 7 days, its access is over, or the person who asked lost their account or got a new set-up link.
- `E-190003`: status 409. The request was never allowed, so there is no access to end.

After a 409 the back office reads the request again and shows its state.

## Open questions

For the web developer. Each one has the proposal that this file takes.

- How does a tenant hear of a request? Proposal: no email and no push at first. The back office shows a notice on every page while `state=waiting` has a row, to people with the permission. Support talks to the shop anyway when it asks.
- Who may allow it? Proposal: the Owner role only, until an Owner gives `support-access.manage` to another role. The Manager template does not get it.
- Is one permission enough? Proposal: yes. A second one that only reads the history can come later without breaking a client.
- Where does it live? Proposal: one page under the settings, with the requests, the running accesses and the history. No design exists yet.
- Should a tenant limit an access to one outlet? Proposal: no. The request names no outlet, and the history shows which outlet was read.
