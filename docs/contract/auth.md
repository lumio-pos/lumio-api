# Auth contract draft

Release 1, built. Paths follow `conventions.md`, "Path prefix". It replaces section 8.5 of the PRD LUM-A-29 and settles what the PRD left open. Error codes use block `11`.

## Scope

- A business owner registers on the web with email, password and business name, and confirms a 6-digit code. That creates the tenant, its three roles and the owner. Basis: PRD LUM-A-29 story 1. One account holds one tenant in release 1 (assessment).
- A back-office user signs in on the web with email and password and gets a cookie session. Basis: `CLAUDE.md` "Fixed" (identity is built in-house, an email is required only to sign in to the back office). The session timeouts, the cookie and the CSRF header are a working default (team item 23, row 23 of `questions.md`).
- The owner app signs in with the same credentials and gets an opaque access token and a rotating refresh token. There is no signing key and no JWT (`docs/stack.md`). The lifetimes are a proposal (C81). Any back-office account may sign in to the owner app, and each screen needs its own permission (C9).
- Password reset by email link, and change of the password while signed in. Basis: PRD LUM-A-29 story 3. Change of password is a proposal (C44).
- A manager invites a staff profile to the back office by email, and the invited person sets a password. Basis: PRD LUM-A-29 story 4. List and cancel are a proposal (C93).
- Not in this draft: sign in with Google (not in release 1, row 28), the list and revoke of sessions, change of email and account deletion (row C44), staff PINs and device credentials (`staff.md` block 16, `devices.md` block 17), and every supervisor approval (decided 17 December 2026, `questions.md`, "PRD corrections").
- The current user's role, permissions and outlets come in the session result. No other route returns them (C91).

## Resources

Types, formats and naming follow `conventions.md`, "Money, quantities, dates and names". `SubscriptionStatus` is defined in `billing.md`. `Permission` and the role templates are defined in `roles.md`.

### Credentials

Three security schemes are declared in the document (row 23, C81). A route names the schemes it accepts.

| Scheme | Carrier | Used by |
|---|---|---|
| `session` | Cookie `__Host-lumio_session`, set by `createSession` with `Path=/; Max-Age=43200; Secure; HttpOnly; SameSite=Strict`. It holds an opaque token of 64 lowercase hex characters. | The web back office. |
| `csrf` | Header `x-csrf-token`, holding `csrfToken` of the `Session`. Required with `session` on every unsafe method (POST, PUT, PATCH, DELETE). | The web back office. |
| `bearer` | Header `Authorization: Bearer <accessToken>`. | The owner app. The device credential is a separate scheme (`devices.md`). |

A cookie sent to a route that takes only `bearer`, and a bearer token sent to a route that takes only `session`, answer 401 `E-110006`. Each is stored only as a hash. A credential is accepted only as its own kind: an access token as a cookie or as a refresh token, a refresh token as a bearer token, and a web session token as a bearer token or a refresh token are unknown and answer 401 `E-110006` (`E-110012` on `refreshAppSession`). A request that carries both a cookie and a bearer token is refused with 401 `E-110006` on every route, because it has two claims to who it is. Settled by the session on 19 December 2026.

### Session

The signed-in user. `createSession` and `getSession` return it as `result`. `getSession` with a bearer token returns the same fields.

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `accountId` | string, uuid | required | read-only | The back-office account. |
| `tenantId` | string, uuid | required | read-only | The tenant of the account. |
| `staffId` | string, uuid | required | read-only | The staff profile linked to the account. Every audit entry of the user names it. |
| `staffName` | string | required | read-only | The name of the staff profile now. Added for LUM-165. |
| `email` | string | required | read-only | Email of the account, lowercase. |
| `csrfToken` | string | nullable | read-only | The value to send in `x-csrf-token`. Null for a bearer token, which needs none. |
| `idleExpiresAt` | string, date-time | required | read-only | When the session ends if no request comes. Moves to 30 minutes after the latest request, written at most once a minute, never past `expiresAt`. For a bearer token it equals `expiresAt`. |
| `expiresAt` | string, date-time | required | read-only | When the session ends whatever happens: 12 hours after sign-in. For a bearer token it is the end of the access token. |
| `role` | `SessionRole` | required | read-only | The role of the staff profile. |
| `permissions` | array of string, enum `Permission` | required | read-only | Every permission of the role. The Owner role lists all of them. |
| `outletIds` | array of string, uuid | required | read-only | The outlets the user may act in. A profile that works in all outlets lists every outlet of the tenant. Archived outlets are included, and `isActive` of `listOutlets` tells them apart. A change to an archived outlet, its settings or its stock answers `E-180004`, but its sales can still be refunded and its shifts force-closed. |
| `hasAllOutlets` | boolean | required | read-only | True when the profile works in every outlet, the ones opened later included. Settled by the session on 25 December 2026 (LUM-117). |
| `subscriptionStatus` | `SubscriptionStatus` | required | read-only | The tenant's subscription state (`billing.md`), so a client needs no second call. |

`SessionRole` has `id` (uuid) and `name` (string). The role, permissions and outlets are read again on every request, so a change applies at the next request (`roles.md`), and a deactivated staff profile ends its sessions at once (`staff.md`).

Basis: C91 for the role, permissions, outlets and subscription status. The `staffId` field and the bearer values of the two expiry fields are proposals.

### AppTokens

The owner app's credentials. Both tokens are opaque strings of 64 lowercase hex characters, like the session cookie, made from 256 random bits and stored only as a hash (settled by the session on 19 December 2026).

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `accessToken` | string | required | read-only | Sent as the bearer token. |
| `accessExpiresAt` | string, date-time | required | read-only | 15 minutes after issue. |
| `refreshToken` | string | required | read-only | Sent to `refreshAppSession`. Single use. |
| `refreshExpiresAt` | string, date-time | required | read-only | 30 days after issue, and never more than 90 days after the sign-in of its family. |

### Request bodies

Every body is JSON. A body that is not a JSON object with every required field, or not `application/json`, is `invalid_body`. Email: 3 to 254 characters, trimmed and lowercased by the server. Only a plain ASCII address `local@domain` is accepted, because the address reaches a mail service: the local part is dot-separated atoms of letters, digits and ``!#$%&'*+/=?^_`{|}~-`` (1 to 64 characters, no leading, trailing or double dot), and the domain is two or more labels of letters, digits and hyphens (1 to 63 characters each, none starting or ending with a hyphen). A quoted local part, a comment, an IP literal, an address with no dot in the domain and an internationalised address are refused with `E-110001` (settled by the session on 19 December 2026). Password: 8 to 128 characters.

| Body | Fields |
|---|---|
| `RegistrationStart` | `email`. |
| `RegistrationConfirm` | `email`, `code` (6 digits), `password`, `businessName` (1 to 100 characters, no blank at either end, no control character). |
| `SessionCreate`, `AppSessionCreate` | `email`, `password`. |
| `AppSessionRefresh` | `refreshToken`. |
| `PasswordResetRequest` | `email`. |
| `PasswordResetConfirm` | `token` (64 lowercase hex), `password`. |
| `PasswordChange` | `currentPassword`, `newPassword`. |
| `InvitationCreate` | `id` (uuid, client-made), `staffId` (uuid), `email`. |
| `InvitationAccept` | `token` (64 lowercase hex), `password`. |

### Invitation

An invitation of a staff profile to the back office. The token is never in a response. It exists only in the email link.

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `id` | string, uuid | required | read-only | Invitation id. |
| `staffId` | string, uuid | required | read-only | The staff profile the account will be linked to. |
| `email` | string | required | read-only | Where the link was sent. |
| `status` | string, enum `InvitationStatus` | required | read-only | Where the invitation is. |
| `expiresAt` | string, date-time | required | read-only | 7 days after creation. |
| `createdAt` | string, date-time | required | read-only | |
| `createdByStaffId` | string, uuid | required | read-only | The staff member who invited. |

Enum `InvitationStatus`:

- `pending`: the link can still be used.
- `accepted`: the person set a password and the account exists.
- `cancelled`: a manager cancelled it, a role change or deactivation of its profile did, or the deactivation of the profile that made it.
- `expired`: 7 days passed. This value is worked out when read, not stored.

Changing the role of a profile or deactivating it cancels its pending invitation, and deactivating a profile cancels the pending invitations it made (`staff.md`). An invitation links the account to an existing staff profile. That is how a back-office account and a PIN profile become one person (`CLAUDE.md` "Fixed", 11 December 2026). The role and the outlets of the person come from the profile (`staff.md`, `roles.md`), not from the invitation. Proposal (C93).

## Operations

Rules for every operation below, unless the operation says otherwise:

- Paths, envelope and error body: `conventions.md`, "Path prefix" and "Envelope, errors and request id". Shared failures (`invalid_body`, `invalid_query`, `id_conflict`, `tenant_read_only`, `rate_limited`, 500, 503): "Shared failures". Lists: "Paging and sorting". Creates: "Creating a record". Read-only tenant: "Read-only tenant", which lists the operations of this area that still work. The 401 and 403 below are the ones that "Shared failures" leaves to this area.
- Origin check: on every unsafe method, before any other check, a request whose `Origin` differs from the configured web origin, or whose `Sec-Fetch-Site` is not `same-origin` or `none`, answers 403 `E-110007`. A request with neither header passes, which is how the apps call. Basis: team item 23 (row 23), LUM-A-29 section 8.5.
- CSRF: an unsafe request with `session` must carry `x-csrf-token` equal to the `csrfToken` of the session, or it answers 403 `E-110007`. A bearer call needs no token. Basis: row 23.
- An operation that needs a session answers 401 `E-110006` when none is live: no cookie or token, unknown, signed out, expired, or the staff profile is deactivated. It answers 403 `E-110011` when the permission it names is missing. A write of staff, PINs, roles, invitations or enrolment codes, and `revokeDevice`, checks both again inside its transaction, so a deactivation or a role change that commits first counts (settled by the session on 24 December 2026, LUM-250). Not built yet (LUM-360): the three writes of `support-access.md` do the same. Both can come from any operation of this API that needs authentication, and the other drafts do not list them.
- Rate limit: the public operations (`startRegistration`, `confirmRegistration`, `createSession`, `requestPasswordReset`, `confirmPasswordReset`, `createAppSession`, `refreshAppSession`, `acceptInvitation`, `enrolDevice`, `refreshDeviceToken`) and `changePassword` answer 429 `rate_limited` when a budget is used up. The budgets are an implementation matter of the build issue LUM-39. Settled by the session on 19 December 2026, all in memory and fixed-window: per client address, `startRegistration` and `confirmRegistration` share 20 requests an hour, `createSession` and `createAppSession` share 60 in 10 minutes, `refreshAppSession` has 300 in 10 minutes (it hashes no password, and many owner phones share a carrier address), `enrolDevice` has 20 requests an hour and `refreshDeviceToken` has 300 in 10 minutes, each counted apart per client address (settled by the session on 20 December 2026, LUM-45), and `requestPasswordReset`, `confirmPasswordReset`, `changePassword` and `acceptInvitation` share 20 an hour. The client address is the peer, or behind the reverse proxy the rightmost `X-Forwarded-For` value, and an IPv6 client counts as its /48. The 429 is sent after the origin check and before the body is read and a password is hashed. Only POST requests are counted here, `contract/staff.md`, `setStaffPin`, has its own budget per client address of 60 PUT requests in 10 minutes, and `getOpenApiDocument` (`GET /openapi.json`) has its own of 30 requests in 10 minutes (settled by the session on 24 December 2026, LUM-252). Per address, `startRegistration` has 3 codes or notices an hour, so a start that makes neither, or fails, is not counted (settled by the session on 23 December 2026, LUM-125), and `requestPasswordReset` has 3 requests in 15 minutes. Over those the answer is the same 200 as an accepted request, with no database call and no email, so no answer says whether an address has an account, and an address that is not valid is not counted. The API sends at most 8 emails at once, at most 150 sign-up codes an hour, at most 150 other emails an hour (password resets and account notices), at most 60 invitations an hour, a pool of its own so that invitations cannot stop reset links (settled by the session on 20 December 2026), and at most 30 set-up links for Lumio staff an hour, which are in no pool: the log of Lumio staff counts them and their operations refuse one over the limit (`platform.md`, "Set-up link", settled by the session on 24 December 2026). A message over its hourly pool is not sent, is logged without its address, and its request answers as usual. `createInvitation` has a budget per tenant besides: 20 invitations an hour, counted by the `invitation.create` audit entries (settled by the session on 20 December 2026). Only the per-IP budgets, that per-tenant budget and the limit on set-up links answer 429 `E-100007`. Clients say after every start and reset request: check the inbox and the spam folder, the newest email is the one that works, and a new code or link can be asked for at most 3 times in the window. On 429 `E-100007` they show the wait from `meta.retryAfterSeconds`. Many users behind one carrier address share its budget; this is accepted for release 1 and checked against real traffic.
- Password hashing runs under a small concurrency cap. An operation that hashes a password answers 429 `E-110009` when the cap is full. It never changes what the answer says about an email.
- Emails go out after the answer. A stop of the service waits up to 4 s for the sends under way and logs how many it gave up. A send still running when the service crashes or is killed is lost without a log line.
- Tags: `auth` for the first group, `invitations` for the invitation operations.
- Audit: every write records its entry (`conventions.md`, "Credentials and permissions"). The actions are under "Audit actions". Sign-in and sign-out are not audited.

### startRegistration

- Method and path: `POST /auth/sign-up/email`
- Security: none.
- Request: body `RegistrationStart`: `email`, and `turnstileToken` (optional string, at most 2048 characters), the token of the Cloudflare Turnstile widget.
- Response: 200, `result` is `null` (`EmptySuccessBody`).
- Errors: 400 `E-110001` `email`. 400 `E-110017` `turnstileToken`. 403 `E-110007`.
- Challenge (LUM-285): it is on when the server has `LUMIO_TURNSTILE_SECRET_KEY`. Off, `turnstileToken` is ignored. On, a token that is missing, `null`, empty, over 2048 characters, not printable ASCII without spaces, not valid, expired or used answers `E-110017`. The client gets a new token from the widget and sends again. A token lives 5 minutes and works once. The token is checked after the per-client limit and the shape of `email`, and before the per-address budget and the database, so a caller without a token spends the budget of no address and the answer says nothing about accounts. When the check cannot be made (Cloudflare does not answer within 5 seconds, answers an error, or refuses the server's secret key), the sign-up goes on and the server logs an `ERROR`, because the per-client limit and the mail budget still hold (settled by the session on 24 December 2026).
- Rules: the answer is the same whether or not the email has an account, so the route does not tell which emails exist. When an account exists, that address is emailed a notice to sign in or reset the password, and no code is sent. Otherwise the server stores the email and a hash of a 6-digit code and emails the code. Both emails go out after the answer. A send that fails is logged with its cause, never the address or the code, and is not retried. After a failed or lost send the user starts again, which replaces the code. The code lives 10 minutes. A repeat less than 2 minutes after the last code keeps that code, issues no new one and sends no mail, and a later repeat before the confirm replaces the code. The 2 minutes are counted from the time the stored code was issued, on the database clock. The same holds for the row stored for an address that already has an account, so the notice mail goes out at most once in 2 minutes. The answer is the same 200 and the call does the same writes in every case, so neither the answer nor its time shows which case it was. This per-address throttle exists so nobody can flood an address with mail (settled by the session on 19 December 2026). The count of wrong codes and the 100-in-24-hours rule are not changed by it. After 100 failed codes for one email in 24 hours, further starts for it are silently dropped with the same answer. It hashes nothing and stores no password. No tenant exists yet.
- Status: Decided for the fields and the email (owner decision of 10 December 2026, PRD LUM-A-29 story 1). Working default for the code lifetime (item 23).

### confirmRegistration

- Method and path: `POST /auth/verify-email`
- Security: none.
- Request: body `RegistrationConfirm`.
- Response: 200, `result` is `null`.
- Errors: 400 `E-110001` `email`. 400 `E-110002` `password`. 400 `E-110003` `businessName`. 400 `E-110004` `code`. 403 `E-110007`. 429 `E-110009`.
- Rules: the server hashes the password here and stores nothing before the right code. On the right code it creates, in one transaction, the tenant named after `businessName`, its three roles from the templates of `roles.md`, a staff profile for the owner named after the business and holding the Owner role, the account linked to that profile, the trial subscription (`billing.md`). It does not sign the user in. The client then calls `createSession`. The count of wrong codes is kept per email and survives a restarted sign-up: a new code does not reset it. After the fifth wrong code, or after the code expires, the pending sign-up is deleted and the user starts again. An unknown email gives the same `E-110004`. A code that is not 6 digits gives `E-110004` and is not counted (settled by the session on 19 December 2026).
- Status: Decided for the flow (PRD LUM-A-29 story 1). Proposal for the owner profile name.

### createSession

- Method and path: `POST /auth/sign-in/email`
- Security: none.
- Request: body `SessionCreate`.
- Response: 200, `result` is `Session`, with the `session` cookie in `Set-Cookie`.
- Errors: 401 `E-110005`. 403 `E-110007`. 429 `E-110009`.
- Rules: a wrong email, a wrong password, a locked account and a deactivated staff profile all give the same `E-110005`, so a client cannot tell them apart. Five wrong passwords lock the account for 15 minutes. While it is locked, even the right password fails and the lock is not extended. A reset (`confirmPasswordReset`) lifts it. Every sign-in makes a new token. A tenant in `read_only` can sign in (`conventions.md`, "Read-only tenant").
- Status: Decided for the credentials. Working default for 30 minutes idle, 12 hours absolute, the lock and the cookie (item 23).

### getSession

- Method and path: `GET /auth/get-session`
- Security: `session`, or `bearer`.
- Request: no parameters.
- Response: 200, `result` is `Session`.
- Errors: none besides the shared 401.
- Rules: it moves `idleExpiresAt` like any request (`Session`). For a bearer token `csrfToken` is null.
- Status: Proposal (row 23, C91).

### deleteSession

- Method and path: `POST /auth/sign-out`
- Security: `session` with `csrf`, or `bearer`.
- Request: no body.
- Response: 200, `result` is `null`, with the cookie cleared (`Max-Age=0`) for a cookie.
- Errors: none besides the shared 401 and 403.
- Rules: ends this session. With a bearer token it revokes the whole token family: the access token, the refresh token and every token issued from them. Other sessions of the account stay. An expired access token answers 401 `E-110006` and ends nothing, so the app refreshes first and then signs out.
- Status: Decided in LUM-A-29 8.5. The bearer rule is a proposal (C81).

### requestPasswordReset

- Method and path: `POST /auth/request-password-reset`
- Security: none.
- Request: body `PasswordResetRequest`.
- Response: 200, `result` is `null`.
- Errors: 400 `E-110001` `email`. 403 `E-110007`.
- Rules: the answer is the same for an unknown email. For a known one the server stores a single-use token, deleting any earlier unused token of that account, and sends a link built from the configured web origin and never from the `Host` header. The link is `<web origin>/reset-password#token=<64 hex>` (path and parameter settled by the session on 19 December 2026, so the web back office serves a page at `/reset-password` that reads `token` from the URL fragment and calls `confirmPasswordReset`). The token is in the fragment, which a browser never sends in a request or in a `Referer`, so it never reaches a server log or a link scanner. The link lives 30 minutes. A locked account and an account that cannot sign in are known ones and get a link too. The server also stores an unusable token for an unknown email, so a known and an unknown email both store one row and commit alike. An account with an unused link made less than 2 minutes ago keeps that link, gets no new one and no mail, and the answer is the same 200, so nobody can flood an address with mail or keep killing a link by asking again (settled by the session on 19 December 2026). A send that fails is logged with its cause, never the address or the link, and is not retried. A new request after 2 minutes sends a new link.
- Status: Decided in LUM-A-29 8.5 (story 3).

### confirmPasswordReset

- Method and path: `POST /auth/reset-password`
- Security: none.
- Request: body `PasswordResetConfirm`.
- Response: 200, `result` is `null`.
- Errors: 400 `E-110002` `password`. 400 `E-110008` `token`. 403 `E-110007`. 429 `E-110009`.
- Rules: sets the password, lifts a lock, marks the token used and ends every session and every app token of the account. A malformed token is `E-110008`. A malformed token is checked first, then the length of the password, then whether the token still works, and the first to fail is reported. A password that is not 8 to 128 characters (`E-110002`) leaves the token unused. The password is hashed only when the token could still work (settled by the session on 19 December 2026).
- Status: Decided in LUM-A-29 8.5 (story 3).

### changePassword

- Method and path: `POST /auth/change-password`
- Security: `session` with `csrf`. A bearer token is refused with 401 `E-110006`.
- Request: body `PasswordChange`.
- Response: 200, `result` is `null`.
- Errors: 400 `E-110002` `newPassword`. 400 `E-110010` `currentPassword`. 403 `E-110007`. 429 `E-110009`.
- Rules: a wrong current password is 400, not 401, because a 401 would send the client back to sign in. It counts toward the same lock of five tries as sign-in, and a locked account gets `E-110010` too. On success every other session and app token of the account ends, and the calling session stays. It also drops the unused reset links of the account, so a link asked for before the change cannot undo it (settled by the session on 19 December 2026).
- Status: Proposal (C44). The code is an assessment.

### createAppSession

- Method and path: `POST /auth/app/sign-in`
- Security: none.
- Request: body `AppSessionCreate`.
- Response: 200, `result` is `AppTokens`.
- Errors: 401 `E-110005`. 403 `E-110007`. 429 `E-110009`.
- Rules: the same checks, lock and answers as `createSession`, and the failed tries count toward the same lock. It needs no permission beyond an active staff profile. One sign-in starts one token family.
- Status: Proposal (C9, C81). Path and id are an assessment: LUM-A-29 names no route for it.

### refreshAppSession

- Method and path: `POST /auth/refresh-token`
- Security: none. The refresh token in the body is the credential.
- Request: body `AppSessionRefresh`.
- Response: 200, `result` is `AppTokens`.
- Errors: 401 `E-110012`. 403 `E-110007`.
- Rules: a refresh token works once. Using it returns a new pair of the same family and ends the old access token. A second use of the same refresh token within 60 seconds returns one more pair, once only, so a lost response does not end the session. A use after that is a reuse: it revokes every token of the family, the access tokens included, and answers `E-110012`. The revocation is kept. An unknown or expired refresh token is `E-110012` too. Settled by the session on 19 December 2026: the 60 seconds are counted from the first use, the pair issued in the grace starts no grace of its own on the old token, so a third use of it is a reuse even inside the 60 seconds, and two refreshes with one token at once are the first two uses. The pair of the first use is spent when the grace pair is issued, and every swap spends the refresh tokens issued before it, so a family has one live refresh token: using a spent one is a reuse. The app sends one refresh at a time and keeps the pair of the latest answer. Every refresh ends every access token the family had, so a family has one live access token. Each refresh token lives 30 days from its issue, and no token outlives 90 days after the sign-in that started its family, so the app signs in again at least every 90 days (settled by the session on 19 December 2026). An expired refresh token that was never used is only refused and the family stays; a used one is a reuse. A refresh token of an account whose staff profile is gone answers `E-110012` too and revokes nothing. A used refresh token counts as a reuse until its own expiry. After that its row is removed and the token answers as unknown, which is refused with `E-110012` and keeps the family. Settled by the session on 20 December 2026 (LUM-47).
- Status: Proposal (C81).

### createInvitation

- Method and path: `POST /invitations`
- Security: `session` with `csrf`.
- Permission: `staff.manage`.
- Request: body `InvitationCreate`.
- Response: 201, `result` is `Invitation`. 200 on a repeat of the same `id` and body, and then no second email is sent.
- Errors: 400 `E-110001` `email`. 403 `E-130005`. 403 `E-180002`. 404 `E-160001`. 409 `E-110016`. 409 `id_conflict`. 403 `tenant_read_only`. 429 `E-100007` after 20 invitations in an hour per tenant (settled by the session on 20 December 2026), with the time to retry in `meta.retryAfterSeconds`.
- Rules: the staff profile must be in the caller's outlet scope, else it answers 404 (`conventions.md`, "Outlet scope"). It must be active, have no account and have no pending invitation, else `E-110016`. The rule "never above your own rights" applies (`roles.md`, "Scope"): a manager cannot invite an owner (`E-130005`). The login reaches every outlet of the profile, so a caller who works in some outlets must work in all of them, else `E-180002` (settled by the session on 23 December 2026, LUM-124). The token is 64 lowercase hex characters, stored as a hash, valid 7 days, single use. The link is built from the web origin, never from `Host`. The link is `<web origin>/accept-invitation#token=<64 hex>` (path and parameter settled by the session on 20 December 2026, so the web back office serves a page at `/accept-invitation` that reads `token` from the URL fragment, asks for a password and calls `acceptInvitation`). The token is in the fragment for the reason given under `requestPasswordReset`. A tenant can make at most 20 invitations an hour, counted by the `invitation.create` entries, so a cancel does not free the budget, and the 429 tells to retry when the oldest of the last 20 is an hour old (settled by the session on 22 December 2026, LUM-109), and a repeat of an earlier create is not counted because it sends nothing. The email is sent after the commit. When the send fails the answer is still 201, and the manager cancels and invites again. An email that already has an account in another tenant is not refused here, so a manager cannot learn which emails have accounts. It is refused at accept. An invitation that was not accepted is removed 30 days after it expires. An accepted one stays. Settled by the session on 20 December 2026 (LUM-47).
- Status: Proposal (C93, C86). Decided that an email is needed only for back-office access (11 December 2026).

### listInvitations

- Method and path: `GET /invitations`
- Security: `session`.
- Permission: `staff.manage`.
- Request: query `page`, `pageSize`, `sort` (`createdAt`, default `-createdAt`), `status` (`InvitationStatus` filter), `staffId`.
- Response: 200, `result` is an array of `Invitation`, offset paging.
- Rules: shows only profiles in the caller's outlet scope.
- Status: Proposal (C93).

### cancelInvitation

- Method and path: `POST /invitations/{invitationId}/cancel`
- Security: `session` with `csrf`.
- Permission: `staff.manage`.
- Request: path `invitationId` (uuid). No body.
- Response: 200, `result` is `Invitation`.
- Errors: 404 `E-110015`. 403 `E-130005`.
- Rules: a pending invitation becomes `cancelled` and its link stops working at once. The rule "never above your own rights" applies (`roles.md`, "Scope"): the profile's current role must not hold a permission the caller lacks, so a manager cannot cancel the invitation of an owner. It works when the tenant is `read_only`, because it only removes access (`conventions.md`, "Read-only tenant"; settled by the session on 20 December 2026). On an invitation that is not pending it changes nothing and returns the record, so a repeat is safe. An invitation of a profile outside the caller's scope answers 404. Only the first cancel is audited. A resend is a cancel and a new `createInvitation`.
- Status: Proposal (C93).

### acceptInvitation

- Method and path: `POST /invitations/accept`
- Security: none. The token in the body is the credential.
- Request: body `InvitationAccept`.
- Response: 200, `result` is `null`.
- Errors: 400 `E-110002` `password`. 400 `E-110013` `token`. 403 `E-110007`. 409 `E-110014`. 429 `E-110009`. 429 `E-100007`.
- Rules: in one transaction it checks that the invitation is pending and not expired, that the staff profile is still active, that the email has no account, creates the account with the password, links it to the staff profile, and marks the invitation accepted. A token that is unknown, used, expired or cancelled, or whose profile is inactive, gives the same `E-110013`. A token that is not 64 lowercase hex characters gives it too, so the shape of a token is not a way to tell the cases apart. It signs nobody in: the person calls `createSession`.
- Status: Decided in LUM-A-29 8.5 (story 4) for the flow. Proposal for the rest (C93).

### Audit actions

The actions this area writes. The entry shape is `AuditEvent` in `roles.md`.

| Action | Entity type | Written by |
|---|---|---|
| `tenant.create` | `tenant` | `confirmRegistration` |
| `account.password_reset` | `account` | `confirmPasswordReset` |
| `account.password_change` | `account` | `changePassword` |
| `invitation.create` | `invitation` | `createInvitation` |
| `invitation.cancel` | `invitation` | `cancelInvitation` |
| `invitation.accept` | `invitation` | `acceptInvitation` |

`invitation.create` records the `staffId` and never the email. `invitation.cancel` and `invitation.accept` record `status` before and after. `invitation.accept` has the invited profile as its actor.

Proposal (C88, C114).

### Error codes for block 11

- `E-110001`: status 400, field `email`. Not a plain ASCII address `local@domain` of 3 to 254 characters: the local part is dot-separated atoms of letters, digits and the RFC 5322 symbols, 1 to 64 characters, and the domain has two or more labels of letters, digits and hyphens, none starting or ending with a hyphen.
- `E-110002`: status 400, field `password`, or `newPassword` on `changePassword`. Not 8 to 128 characters.
- `E-110003`: status 400, field `businessName`. Empty, over 100 characters, blank at either end, or holding a control character.
- `E-110004`: status 400, field `code`. The code is wrong, expired or tried too often.
- `E-110005`: status 401. Wrong email or password, locked account or deactivated profile. The causes are not told apart.
- `E-110006`: status 401. No live session or token. Also a till that calls for its staff member with an `x-lumio-staff` header that is missing or does not fit (`devices.md`, "The signed person").
- `E-110007`: status 403. A request from another site, or a CSRF token that does not match.
- `E-110008`: status 400, field `token`. The reset link is unknown, used or expired.
- `E-110009`: status 429. Too many password checks or PIN hashes at once. Retry after a few seconds.
- `E-110010`: status 400, field `currentPassword`. The current password is wrong, or the account is locked.
- `E-110011`: status 403. The signed-in user lacks the permission the operation needs.
- `E-110012`: status 401. The refresh token is unknown, expired or reused.
- `E-110013`: status 400, field `token`. The invitation is malformed, unknown, used, expired or cancelled, or its staff profile is inactive.
- `E-110014`: status 409. The email of the invitation already has an account.
- `E-110015`: status 404. Invitation not found.
- `E-110016`: status 409. The staff profile cannot be invited: it is inactive, has an account, or has a pending invitation.
- `E-110017`: status 400, field `turnstileToken`. The Turnstile token is missing, too long, not valid, expired or used already.

`E-110001` to `E-110009` come from LUM-A-29 8.5, which writes `E-100005` where this folder writes `invalid_body`. `E-110010` to `E-110016` are proposals. `E-110017` is from LUM-285.

## Open questions

The questions and their proposed answers are in `questions.md`. This table maps the ids used above to its rows.

| Id here | Row in `questions.md` |
|---|---|
| Session timeouts, cookie, CSRF, lock (item 23) | 23 |
| Google sign-in | 28 |
| Mail service and sign-in limits | C79 |
| Token lifetimes and refresh | C81 |
| Owner app sign-in | C9 |
| Extra account actions | C44 |
| Session context | C91 |
| Invitations | C93 |
| Permission names | C50 |
| Audit | C88, C114 |
| Client-made id | C86 |
| Shared failure names | C108 |
| Outlet scope | C110 |
| Read-only tenant | C1 |
