# Devices and enrolment contract draft

Release 1, built. Paths follow `conventions.md`, "Path prefix". It follows the PRD LUM-A-33 as corrected by `questions.md`, "PRD corrections", and states the device credential and the device proof that `auth.md` and `conventions.md` leave to this area. Error codes use block `17`.

## Scope

- A cashier device (a till) is enrolled to one outlet with a short enrolment code that a manager makes in the back office. A staff PIN works only on a device enrolled to the outlet. Basis: `CLAUDE.md` "Fixed" (11 December 2026), PRD LUM-A-33 story 10.
- The code is valid 10 minutes, works once, and a wrong secret is counted. Basis: C80. The format of the code is a proposal (C122).
- The till makes an EC P-256 key pair in its key store, sends the public key with the code, and gets a device credential: an access token of 15 minutes and a rotating refresh token of 30 days. Basis: C81. The key type is a proposal (assessment, `docs/research/staff-pin-and-device-auth.md`).
- The till keeps its tokens fresh by a refresh signed with the device key. A stolen refresh token alone is useless. The proof format is stated exactly under "The device proof". Basis: LUM-A-33 story 15, `docs/research/staff-pin-and-device-auth.md`. The format is a proposal (C123).
- A device is listed, renamed and revoked in the back office. Basis: PRD LUM-A-33 stories 9 and 11, C90.
- A revoked device loses access to every route except `pushOperations` and `refreshDeviceToken` at once, and may push until its outbox is empty or 7 days pass. Basis: C69, C109. Only `revoked` is stored (C60). A device that is enrolled again loses its old credentials at once, and keeps its unsent operations (C115).
- Not in this draft: Android key attestation (the device key alone binds the credential, assessment), a sign-out of the till apart from revoke (PRD LUM-A-33 story 11, assessment: smallest slice), a list or cancel of enrolment codes, a platform field, the printer records of a device (`selling-settings.md`) and the device-silent alert (`reports-owner-app.md`).

## Resources

Types, formats and naming follow `conventions.md`, "Money, quantities, dates and names". The states and which routes each may call are in `conventions.md`, "Credentials and permissions".

### Credentials

One security scheme is added to the document (`auth.md`, "Credentials", names the other three). A route names the schemes it accepts.

| Scheme | Carrier | Used by |
|---|---|---|
| `device` | Header `Authorization: Bearer <accessToken>`, with the `accessToken` of `DeviceTokens`. | The cashier device. |

A device token is an opaque string of 64 lowercase hex characters, stored only as a hash, and looked up on every request. Nothing about the device state is cached, so a revoke or a new enrolment applies to the next request. A device token sent to a route that does not take `device`, and a `session` or `bearer` credential sent to a route that takes only `device`, answer 401 `E-110006`. Some routes take `device` only together with the staff member it acts for ("The signed person"). An expired, unknown or replaced access token answers 401 `E-110006` too, and the device then refreshes.

### Enum DeviceState

Worked out on every read, from the stored `revokedAt` and the last contact. Basis: C109.

- `active`: the device may sync and sell.
- `locked`: the last contact was more than 7 days ago. The device still syncs and pushes, and the next contact makes it `active`. No HTTP code belongs to this state (`sync.md`, `offlineLockAt`). A device that was silent for more than 30 days is also behind the tombstones the server keeps, so its next `pullChanges` answers `reset: true` and downloads everything again (`sync.md`, "pullChanges"). Settled by the session on 20 December 2026 (LUM-48).
- `revoked`: a manager revoked it. A revoked device is accepted by `pushOperations` and `refreshDeviceToken` only, and gets 403 `E-170005` on every other route.

### Device

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `id` | string, uuid | required | read-only | Device id. |
| `name` | string | required | 1 to 100 characters, no blank at either end, no control character | Label in the back office. Starts as `Till <deviceLetter>`, such as `Till A`. Not unique. |
| `outletId` | string, uuid | required | read-only | The outlet the device is enrolled to. |
| `deviceLetter` | string | required | one letter `A` to `Z`, read-only | Starts the order numbers of the device (`sync.md`, `SaleCreatePayload.orderNumber`). |
| `state` | string, enum `DeviceState` | required | read-only | Where the device is. |
| `enrolledAt` | string, date-time | required | read-only | When the current enrolment began. |
| `lastContactAt` | string, date-time | required | read-only | The last sync call that counted as contact (`sync.md`, "pushOperations", Contact), written at most once a minute (C60). Starts at `enrolledAt`. The device locks 7 days after it. |
| `lastSyncAt` | string, date-time | nullable | read-only | The last push that left nothing unsent (`sync.md`, `pendingOperationCount`). `null` before the first. |
| `pendingOperationCount` | integer, int32 | required | min 0, read-only | Operations and stock records the device still held after its last push, as that push said, and the operations the push skipped (`sync.md`). 0 before the first push, so 0 says nothing while `lastSyncAt` is null. |
| `revokedAt` | string, date-time | nullable | read-only | When it was revoked. `null` unless `state` is `revoked`. |
| `createdAt` | string, date-time | required | read-only | When the device first enrolled. |
| `updatedAt` | string, date-time | required | read-only | |

The public key, the epoch and the tokens are never in a back-office response.

### DeviceUpdate (request body)

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `name` | string | required | as `Device.name` | New label. |

### EnrolmentCodeCreate (request body)

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `deviceId` | string, uuid | optional | a device of the tenant that is not revoked | Absent means a new device. When set, the code enrols that device again: new key, new epoch, in the outlet of the path. |

### EnrolmentCode

Returned once, by `createEnrolmentCode`. No other operation shows it.

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `id` | string, uuid | required | read-only | Id of the code record, for the audit log. Not the code. |
| `code` | string | required | 10 characters of Crockford base32, upper case | The code to type on the till, which it also accepts with a hyphen after the fourth character. The server keeps no copy of it. |
| `outletId` | string, uuid | required | read-only | The outlet it enrols to. |
| `deviceId` | string, uuid | nullable | read-only | The device it enrols again. `null` for a new device. |
| `expiresAt` | string, date-time | required | read-only | 10 minutes after creation. |

### DeviceEnrol (request body)

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `code` | string | required | 1 to 32 characters | The enrolment code, as typed. A wrong shape is `E-170002`, not `invalid_body`. |
| `publicKey` | string | required | standard base64 of 91 bytes | The EC P-256 public key of the till, as an X.509 SubjectPublicKeyInfo in DER, which is what Android `PublicKey.getEncoded()` returns. The 91 bytes are the fixed 26-byte prefix `3059301306072a8648ce3d020106082a8648ce3d030107034200` and the 65-byte uncompressed point `04 \|\| X \|\| Y`. The point must lie on the curve. It is written on one line, with no line break or space, as Android `Base64.NO_WRAP` does. Settled by the session on 20 December 2026 (LUM-48). |
| `deviceId` | string, uuid | optional | | The id the till held before. A till that holds unsent operations always sends it. Required when the code was made for a device. |
| `proof` | string | required | compact JWS, at most 1024 characters | Signed with the new key, header as in "The device proof", payload {"code": <the code as typed>, "iat": <seconds>}. |

### DeviceEnrolment

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `device` | `Device` | required | | The enrolled device, with its `outletId` and `deviceLetter`. |
| `outletName` | string | required | | Name of the outlet, for the till screen. The rest of the outlet comes with the first pull (`outlets.md`, `DeviceOutletConfig`). |
| `deviceEpoch` | string | required | 1 to 64 characters, a UUID in text | The epoch of this enrolment. The till sends it in every sync request and in `createdEpoch` of every op it queues (`sync.md`). It treats the value as opaque. |
| `tokens` | `DeviceTokens` | required | | The credential. |

### DeviceTokens

The device credential. All tokens are opaque strings.

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `accessToken` | string | required | read-only | Sent as the bearer token. |
| `accessExpiresAt` | string, date-time | required | read-only | 15 minutes after issue (C81). |
| `refreshToken` | string | required | read-only | Sent to `refreshDeviceToken`. It works until a newer pair is used. |
| `refreshTokenId` | string, uuid | required | read-only | The id of this refresh token. It goes into the device proof. It is not a secret. |
| `refreshExpiresAt` | string, date-time | required | read-only | 30 days after issue (C81). |

### DeviceRefresh (request body)

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `refreshToken` | string | required | | The current refresh token. |
| `proof` | string | required | compact JWS, at most 1024 characters | The device proof for that token. |

### The enrolment code

Format (Proposal, C122, assessment):

- 10 characters of Crockford base32, alphabet `0123456789ABCDEFGHJKMNPQRSTVWXYZ`, taken from a cryptographic random source. Characters 1 to 4 are the handle (20 bits) and characters 5 to 10 are the secret (30 bits).
- The till and the server read a code case-insensitively, drop hyphens and spaces, and read `I` and `L` as `1` and `O` as `0` (Crockford base32 decoding). The server works with the upper-case form.
- The handle is unique among the live codes, which are the ones not used and not expired. The server stores the handle, the expiry, the outlet, the optional device and the SHA-256 of the handle and the secret together. It stores no plain secret, and the code is in no log, no audit entry and no error.
- A code is found by its handle. Each wrong secret for a live handle adds 1 to its count, and the count is stored even though the request fails. The fifth wrong secret ends the code: from then on even the right secret fails. Two enrolments with the same code at the same moment cannot both succeed.
- A code also ends when the device it was made for is revoked and when the profile that made it is deactivated. Settled by the session on 20 December 2026 (LUM-46).
- An unknown handle, a wrong secret, an expired code, a used code and an ended code all answer the same `E-170002` with the same text. For an unknown handle the server hashes a dummy secret, so the hashing costs the same. A wrong secret also writes the count, so its time can differ a little. That tells a caller at most that a handle is live, and the secret behind it still has 5 tries in about a thousand million (settled by the session on 20 December 2026).
- A caller who does not know a live handle must guess one of at most a few live handles among 2^20, and then guess a secret of 2^30 within 5 tries. With the per-address limit (`rate_limited`) this is not feasible. A caller who knows a handle can use up its 5 tries, and the manager then makes a new code.

### The device proof

The proof is a compact JWS (RFC 7515) signed with the device key. It is sent in `DeviceRefresh.proof`.

- Header: `{"alg":"ES256","typ":"JWT"}`. The server accepts only `ES256`. Any other `alg`, including `none`, and any header `jwk`, `jku`, `x5u`, `x5c`, `kid` or `crit`, makes the proof invalid.
- Payload: a JSON object with exactly these members. `deviceId` is the device id as a lowercase UUID string. `refreshTokenId` is the `refreshTokenId` of the refresh token that the call presents. `iat` is the device time in whole seconds since 1970, an integer.
- Signature: ECDSA on P-256 with SHA-256 over the ASCII text `base64url(header) + "." + base64url(payload)`, written as the 64 bytes `r || s`, 32 bytes each, big-endian (RFC 7518 section 3.4), in base64url without padding. Android `Signature` returns an ASN.1 DER signature, which the till converts to this form.
- The server finds the refresh token by its hash, takes the device and its current public key, checks that `deviceId` is that device and `refreshTokenId` is the id of that token, and verifies the signature. Any failure, and an unknown or expired token, answer the same `E-170004`. The proof is checked before any other rule.

What binds the proof. The signature binds it to the device key, which only that till holds. `deviceId` binds it to the device. `refreshTokenId` binds it to one refresh token, which the server issued and which changes at every refresh, so it is the fresh challenge: a proof made for an earlier token proves nothing for the current one, and the same proof cannot be used with another token. A refresh token without the key is useless. The server does not check `iat` and stores nothing for the proof, because the till clock can be wrong after days offline (assessment). `iat` is there so a log can tell two proofs apart.

Replay. A call whose proof is not valid for the presented token answers `E-170004` and changes nothing: it does not spend the token and does not revoke the family. Reuse detection runs only for a valid proof, so only a holder of the device key can trigger it (`refreshDeviceToken`). Capturing a valid proof needs the refresh token in the same request, so it needs the TLS session. Whoever has such a request can send it again as long as its refresh token works, which is until a newer pair is used, because the server does not check that a repeat carries a new proof. Accepted (LUM-308): the same reader sees the access tokens too, and the till notices, because its next refresh is refused.

### The signed person

The device credential names only the till. When a till calls a route for the staff member who is signed in on it, it names that person in the header `x-lumio-staff` and signs the header with the key of the device. No PIN goes over the wire, and the person need not be there when a call that waited is sent. Settled by the session on 24 December 2026 (LUM-294), as the following points:

- The value is a compact JWS of at most 1024 characters, with the header and the signature of "The device proof".
- Payload: a JSON object with exactly these members, each once. `deviceId` is the device id and `staffId` the id of the staff profile, both as lowercase UUID strings. `tokenHash` is the SHA-256 of the access token of the call, taken over its 64 characters as they are sent and not over the 32 bytes they stand for, in base64url without padding. `iat` is the device time in whole seconds since 1970, an integer, and is not compared.
- Test vector for the clients: the access token `5c8e2b0d4f6a1937e2b4d6f8a0c3e5b71d9f2a4c6e8b0d3f5a7c9e1b3d5f7a92` gives the `tokenHash` `rBTYI4ZbFpPCGZCbwQlebwbambRw7W1JVyl0ZEPfrUs`.
- When: the till signs after the PIN was right on the till, once for each staff member and access token, and sends the same value on every call until one of the two changes. A refresh ends the access token, so the till then signs again.
- The server finds the device by the access token, and checks the signature with the current key of the device, then `deviceId` and `tokenHash`. A header that is missing or fails one of these answers 401 `E-110006`, and the causes are not told apart. The till refreshes its token and signs again. A revoked device answers 403 `E-170005` whatever the header says.
- The profile is read on every call. The person must be active, have a PIN and work in the outlet of the device, else 403 `E-160007`, which is also the answer for an unknown id. A person who is locked, for a while or until a new PIN, answers 403 `E-160006`. So a deactivation, a lock, a new role or a move to another outlet counts from the next call.
- A call that waited is read the same way, so a stock record can be refused for something that changed after it was made. `stock.md`, "Records that waited", says what the till does then. Settled by the session on 25 December 2026 (LUM-295).
- A write reads the device and the profile again in the transaction that writes, so a change that commits while the body of the call arrives refuses that call too, with the same answers. A change that commits after this read counts from the next call.
- The role of the person decides what the call may do, cost fields included, and a missing permission answers 403 `E-110011`. Two limits hold for everyone on a till, the Owner included: the person works in the outlet of the device only, whatever the profile says, and nobody holds `roles.manage`.
- What applies in every outlet, such as an item, a payment method or a discount, follows the profile and not the outlet of the till (`conventions.md`, "Outlet scope"). Settled by the session on 25 December 2026 (LUM-296, LUM-297).
- The audit entry names the person and the device.
- A till opens the routes this way that stand with `x-lumio-staff` in the table of `conventions.md`, "Credentials and permissions". A route has to name the header in the document to be open to a till. Every other route that needs a signed-in user refuses a till with the header and without it: 401 `E-110006`, and 403 `E-120001` for billing. `createRefund` does not read the header and keeps its PIN. For a user of the back office or the owner app the header changes nothing.

The server does not see the PIN. It trusts the till for who is signed in, as it does for a sale that a till pushes. What somebody can do with a part of a till that was copied (assessment):

| Copied | What it opens |
|---|---|
| The access token | None of the routes above. Until the token ends, at most 15 minutes, it reads the subscription state and the sales and stock levels of the outlet, costs of the levels included, and it changes the printers of the till. With the epoch it also pulls, the typed costs of the items included, and pushes, refunds included. |
| The access token and a signed header | Also the routes above, for that one person, until the token ends or the till refreshes it. |
| The key of the device without a token | Nothing. |
| The key and the tokens | The whole till: it signs for every person who works in the outlet and has a PIN, the Owner included. It reaches that outlet, with its settings, its reports and the staff who work there, but no profile that works in all outlets. Through a person who works in all outlets it also reaches the catalogue, the payment methods and the discounts of the whole business. It reaches no roles. `revokeDevice` closes the routes above at the next call. What was changed before stays, a new profile and a new PIN included, and the audit log names the till. |
| The decrypted database of the till | Every PIN of the outlet (`staff.md`, C126), so whoever stands at the till can sign in as anybody. From another place it opens no route above, because the key is not in the database. A till that cannot keep the key in a key store that never hands it out has to count it as copied too. |

## Operations

Rules for every operation below, unless the operation says otherwise:

- Paths, envelope and error body: `conventions.md`, "Path prefix" and "Envelope, errors and request id". Shared failures (`invalid_body`, `invalid_query`, `id_conflict`, `tenant_read_only`, `rate_limited`, 500, 503): "Shared failures". Lists: "Paging and sorting". Read-only tenant: "Read-only tenant". Outlet scope: "Outlet scope". The 401 and 403 for a missing sign-in or permission are in `auth.md`, "Operations".
- Caller: `createEnrolmentCode`, `listDevices`, `getDevice`, `updateDevice` and `revokeDevice` take the web back office with `session` (and `csrf` on unsafe methods). `listDevices` and `getDevice` also take the owner app with `bearer`. Settled by the session on 25 December 2026 (LUM-117). `enrolDevice` and `refreshDeviceToken` take no credential.
- Permissions: `devices.view` reads, `devices.manage` writes (`roles.md`).
- Tag: `devices`.
- Visibility: a device in an outlet that the caller does not hold, or in another tenant, answers 404 `E-170001` (`conventions.md`, "Outlet scope", C110). An `outletId` in a query that the caller does not hold, an unknown or foreign id included, answers 403 `E-180002`.
- Every write records its audit entry (`conventions.md`, "Credentials and permissions"). The actions are under "Audit actions". An entry never holds a code, a token, a hash or a key.
- Read-only tenant (`conventions.md`, "Read-only tenant"): `createEnrolmentCode` with `deviceId` set (re-enrolment) works; without it, it answers `tenant_read_only`. `updateDevice` answers `tenant_read_only`. `revokeDevice` works. `enrolDevice` and `refreshDeviceToken` work, so a till of a lapsed tenant can still enrol again and push what it sold. Proposal (C1, O7, C129).

### createEnrolmentCode

- Method and path: `POST /outlets/{outletId}/enrolment-codes`
- Security: `session` with `csrf`.
- Permission: `devices.manage`.
- Request: path `outletId` (uuid). Body `EnrolmentCodeCreate`.
- Response: 201, `result` is `EnrolmentCode`.
- Errors: 403 `E-170005` the device is revoked. 403 `E-180002`. 403 `tenant_read_only` (new device only). 404 `E-170001` the `deviceId`. 404 `E-180001`. 409 `E-170006`. 409 `E-180004`.
- Rules: there is no client-made `id` and no replay, because the server keeps only a hash of the secret and shows the code once, so each call makes a new code. This create does not follow "Creating a record". An older live code of the same outlet stays valid, except that a new code for a device ends every earlier live code for the same device. The call is refused with `E-170006` when the code would need a new letter, which is a new device or a device that moves to another outlet, and all 26 letters of the outlet are taken by devices that are not revoked. A till whose data was cleared has no `deviceId`, so make a code for a new device, enrol it, and only then revoke the old device, so the new one gets another letter. Settled by the session on 23 December 2026 (LUM-120).
- Status: Proposal (C80, C122, PRD LUM-A-33 story 10).

### enrolDevice

- Method and path: `POST /devices/enrol`
- Security: none. The enrolment code in the body is the credential.
- Request: body `DeviceEnrol`.
- Response: 201, `result` is `DeviceEnrolment`.
- Errors: 400 `E-170002` `code`. 400 `E-170003` `publicKey`. 409 `E-170006`. 409 `E-180004`. 429 `rate_limited`.
- Rules: the checks run in this order and the first failure answers: the shape of the body (`invalid_body`), the code (`E-170002`), the key (`E-170003`), then the letter and the outlet. When the code names a device, the body's `deviceId` must equal it, else `E-170002`, and that failure does not count toward the 5 tries. A code for a new device with a `deviceId` that is a device of the tenant and not revoked answers `E-170002` too: a till that holds unsent operations needs a code made for its device, because a new device could not book them. It is checked after the outlet, is not counted and leaves the code usable. A revoked device, an id of another tenant and no `deviceId` enrol as new (what the till then does with its operations: `sync.md`, "pushOperations" and "Restore"). Settled by the session on 23 December 2026 (LUM-120). A code whose device was revoked after the code was made answers `E-170002`. The proof is verified with `publicKey`, after the key check, and a failure is `E-170003`, which leaves the code usable. The code is spent only when the enrolment succeeds, so `E-170003`, `E-170006` and `E-180004` leave it usable, and only a wrong secret is counted. It makes in one transaction:
  - For a new device: the device row in the outlet of the code, `deviceLetter` as the next point says, the name `Till <letter>`, a new `deviceEpoch`, `lastContactAt` equal to `enrolledAt`, and the credential.
  - The letter is the first one, `A` to `Z`, that no device ever had in that outlet, a revoked one and one that moved away included. Receipt numbers start with it, and a new till counts from 1. When all 26 were used, a letter that no device in use holds comes back, so that a shop can always enrol a till: first one whose devices never made a sale, then the one that was given out the longest ago. Only then can a receipt number repeat in an outlet. Settled by the session on 26 December 2026 (LUM-375). In v0.2.0 and before, a revoked device and one that moved away freed the letter at once, so numbers from that time can repeat.
  - For the device named by the code: a new key, a new `deviceEpoch`, the outlet of the code, `enrolledAt` and `lastContactAt` set to now, the credential, and the old credential deleted. The old access token and refresh token stop working at once. Its name stays. It keeps its letter when the outlet is the same, and otherwise takes one of the new outlet as a new device does. When it comes back to an outlet, it gets the letter that it had there, unless another device had that letter too. Its receipt counter goes on (`sync.md`, `receiptNumber`), so no number repeats, and a till that moves often does not use the letters up. The history of the old epoch, with its outlet, is kept, so the operations the till queued under it are still booked to that outlet (`sync.md`, C115).
  - The audit entry.
- The route is limited per source address, ahead of the code check (`auth.md`, "Rate limit"). After a lost response the manager makes a new code. For a new till the manager also revokes the unused device. A till that was enrolled again is not revoked: the new code names the same `deviceId`, so it keeps its unsent operations. While `enrolDevice` runs, a till sends no other call, and it keeps its old key and tokens until it has stored the 201.
- Status: Decided that enrolment is by code for one outlet and that a PIN works only on an enrolled device (11 December 2026). Proposal for the rest (C80, C81, C115, C122).

### refreshDeviceToken

- Method and path: `POST /devices/refresh`
- Security: none. The refresh token and the proof in the body are the credential.
- Request: body `DeviceRefresh`.
- Response: 200, `result` is `DeviceTokens`.
- Errors: 401 `E-170004`. 403 `E-170005`. 429 `rate_limited`.
- Rules: a valid call returns a new pair, with a new `refreshTokenId`, and ends the old access token. An unknown token, an expired one, a bad proof and a proof made for another device all answer `E-170004`. A refresh is not a contact for the 7-day limit (C60).
- A lost answer. Settled by the session on 25 December 2026 (LUM-308), in place of the rule of 20 December (LUM-47):
  - A refresh token gives a new pair, however late and however often, until a newer pair is used. A pair is used when its access token opens a call, whatever the call then answers, or when its refresh token is exchanged. So a till that lost the answers of a whole day stays signed in.
  - From the first use of a newer pair on, a refresh token is over. For 60 seconds from then it is only refused with `E-170004` and nothing changes, because the call can be a late copy of a request that the till gave up on. After that a call with it and a valid proof is a reuse: it revokes every token of the family, the access tokens included, keeps the revocation, and answers `E-170004`.
  - A token that is over counts as a reuse until its own expiry. After that its row is removed and the token answers as unknown, `E-170004`, and the family stays.
  - The first call with a new access token waits for a push of the till that is still running, for at most 5 seconds. Then it answers 503 `E-100004`, and the till sends it again. Later calls with the token do not wait.
- What a till does. Settled by the session on 25 December 2026 (LUM-308):
  - It stores the new pair on the disk, flushed, before the first call with it. A till that comes back from a power cut with the old token, after it used the new pair, looks like a copy of itself.
  - It sends one refresh at a time. Every call that got a 401 waits for it and uses its pair.
  - It repeats a refresh without an answer, or with a 5xx, as often as it needs, with the same refresh token and a new proof.
  - After `E-170004` it waits one minute and tries once more. Only then does it enrol again with a new code, and it keeps its outbox (C115). A refusal within a minute can also come from a copy of the till that was faster, and the second try ends that copy.
- A revoked device may refresh while it may still push, which is until it confirms an empty outbox (`sync.md`, "pushOperations"), or until 7 days after `revokedAt` (C69), and the credential stops working after it. The tokens it gets work for `pushOperations` only. For a revoked device in that time any refresh token gives a new pair until it expires, and a refresh ends no earlier token. Settled by the session on 23 December 2026 (LUM-127). The proof is checked first. When it is valid and the device is revoked and past that window, the answer is `E-170005`, so only a holder of the key learns the state. A device whose credential an enrolment replaced has no token any more and gets `E-170004`.
- Status: Proposal (C81, C69, C123, PRD LUM-A-33 story 15).

### listDevices

- Method and path: `GET /devices`
- Security: `session`, or `bearer`.
- Permission: `devices.view`.
- Request: query `page`, `pageSize`, `sort` (`name`, `enrolledAt`, `lastContactAt`, default `name`), `outletId`, `state` (`DeviceState`).
- Response: 200, `result` is an array of `Device`, offset paging.
- Errors: 403 `E-180002`.
- Rules: shows only the devices of the outlets the caller holds, and `meta.total` counts only those. Ties sort by `id`. `state` is worked out for each row at the time of the call. The back office reads `lastSyncAt` to find a silent till.
- Status: Proposal (PRD LUM-A-33 story 9, C90).

### getDevice

- Method and path: `GET /devices/{deviceId}`
- Security: `session`, or `bearer`.
- Permission: `devices.view`.
- Request: path `deviceId` (uuid).
- Response: 200, `result` is `Device`.
- Errors: 404 `E-170001`.
- Status: Proposal (PRD LUM-A-33 story 9).

### updateDevice

- Method and path: `PATCH /devices/{deviceId}`
- Security: `session` with `csrf`.
- Permission: `devices.manage`.
- Request: path `deviceId`. Body `DeviceUpdate`.
- Response: 200, `result` is `Device`.
- Errors: 403 `tenant_read_only`. 404 `E-170001`.
- Rules: only the name changes. The outlet changes by enrolment only. A name equal to the current one changes nothing and writes no audit entry. Settled by the session on 20 December 2026 (LUM-46).
- Status: Proposal (PRD LUM-A-33 story 9).

### revokeDevice

- Method and path: `POST /devices/{deviceId}/revoke`
- Security: `session` with `csrf`.
- Permission: `devices.manage`.
- Request: path `deviceId`. No body.
- Response: 200, `result` is `Device` with `state` `revoked`.
- Errors: 404 `E-170001`.
- Rules: it sets `revokedAt` in one transaction with its audit entry. From the next request, every route except `pushOperations` and `refreshDeviceToken` answers 403 `E-170005` for this device, and a code made for it cannot enrol it, because the live codes of the device end in the same transaction (settled by the session on 20 December 2026, LUM-46). The credential is kept, so the device can push its unsent operations and then wipe itself (`sync.md`, C69). Do not revoke a till that is only signed out (`E-170004`): it cannot push any more, and after the revoke no code can enrol it again, so its unsent sales could never be booked. Make an enrolment code for that device instead. A repeat returns the same record with the first `revokedAt` and writes no second entry. A later enrolment in the outlet gets the letter of the device only when all 26 were used (`enrolDevice`), and the outlet can be archived (`outlets.md`).
- Status: Decided that a lost till can be revoked and that a revoked till may still push (`CLAUDE.md` "Fixed", offline selling, C69). Proposal for the rest (C90, C109).

### Audit actions

The actions this area writes. The entry shape is `AuditEvent` in `roles.md`. A device call has `actorDeviceId` set and no staff member.

| Action | Entity type | Written by |
|---|---|---|
| `enrolment_code.create` | `enrolment_code` | `createEnrolmentCode`, with the outlet, the device and the expiry only |
| `device.enrol` | `device` | `enrolDevice` for a new device, with the outlet and the letter |
| `device.reenrol` | `device` | `enrolDevice` for a device that enrols again, with the old and the new outlet and letter. `enrolDevice` reads the letters that were given out from these two entries |
| `device.update` | `device` | `updateDevice` |
| `device.revoke` | `device` | `revokeDevice`, the first call only |

Proposal (C88, C114).

### Error codes for block 17

- `E-170001`: status 404. Device not found. A device of another tenant, or in an outlet outside the caller's scope, is not found either.
- `E-170002`: status 400, field `code`. The enrolment code is unknown, expired, used or ended, or it does not fit the `deviceId` the till sent (`enrolDevice`). The causes are not told apart.
- `E-170003`: status 400, field `publicKey`. Not a P-256 public key in the format above, or the proof does not verify with it.
- `E-170004`: status 401. The device proof is invalid, or the refresh token is unknown, expired or reused. The causes are not told apart.
- `E-170005`: status 403. The device is revoked.
- `E-170006`: status 409. All 26 device letters of the outlet are in use.

All six are proposals (C80, C81, C109, C122, C123). `E-170005` also answers a revoked device on every route that refuses it (`conventions.md`, "Credentials and permissions"). A missing, expired or replaced access token is `E-110006` (`auth.md`).

## Open questions

The questions and their proposed answers are in `questions.md`. This table maps the ids used above to its rows.

| Id here | Row in `questions.md` |
|---|---|
| Code validity and attempts | C80 |
| Code format | C122 |
| Token lifetimes and refresh | C81 |
| Device proof and the revoked device window | C123, C69 |
| Device states | C109 |
| Contact and the 7-day lock | C60 |
| Archive check | C90 |
| Outbox after a new enrolment | C115 |
| Enrolment code bound to a till, enrolment proof | C128 |
| Re-enrolment in a read-only tenant | C129 |
| Outlet scope | C110 |
| Audit, and the person a till acts for | C88, C114 |
| Read-only tenant | C1, O7 |
