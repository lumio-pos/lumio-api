# Identity and authentication for owners and back-office users

What the research says about owner and manager accounts: registration and one-time codes,
passwords, Google sign-in, sessions and refresh tokens, account linking, roles, and the risk of
building identity in Rust. The owner decided on 10 December 2026 (Q18a) that identity is built
in-house. Cashier PINs and device keys are in `staff-pin-and-device-auth.md`.

Decided by the owner on 11 December 2026: an email is required only for people who sign in to the
back office (owner, manager). A cashier signs in on the till with a profile name and a PIN, and
may have no email. The back office is a web app in release 1, in the repository `lumio-web`.

How to read this file. Each bullet under "Findings" is a sourced fact: the link and the check
date at the end of the bullet cover every sentence in it. "Search snippet" means only a
search-engine summary of the page was seen. A bullet that starts with "Assessment" is a
judgement, not a sourced fact.

## Registration and one-time codes

### Findings

- NIST SP 800-63B-4: out-of-band secrets that the verifier creates are at least six decimal digits, must be used within 10 minutes, and are accepted only once. Below 64 bits of entropy, rate limiting is required, a new secret does not reset the failure count, and consecutive failures are capped at 100 per authenticator. ([NIST SP 800-63B-4](https://pages.nist.gov/800-63-4/sp800-63b.html), checked 2026-12-09)
- NIST says "Email SHALL NOT be used for out-of-band authentication". That rule does not cover email confirmation codes for address validation or recovery. ([NIST SP 800-63B-4](https://pages.nist.gov/800-63-4/sp800-63b.html), checked 2026-12-09)
- The OWASP Forgot Password cheat sheet asks for the same message whether or not the account exists, consistent response time, per-account rate limits, and tokens from a CSPRNG that are single use, expire and are linked to a user. It gives codes of 6 to 12 digits and no concrete expiry. ([OWASP Forgot Password](https://cheatsheetseries.owasp.org/cheatsheets/Forgot_Password_Cheat_Sheet.html), checked 2026-12-09)
- After a reset, OWASP says to invalidate sessions (or offer to), and after a suspected compromise to invalidate sessions and outstanding reset links. ([OWASP Forgot Password](https://cheatsheetseries.owasp.org/cheatsheets/Forgot_Password_Cheat_Sheet.html), checked 2026-12-09)
- The OWASP Authentication cheat sheet asks for the same generic error for a wrong password, an unknown account and a locked account across login, reset and registration, warns that timing and HTTP status codes can leak, and asks to count failed logins per account rather than per IP. ([OWASP Authentication](https://cheatsheetseries.owasp.org/cheatsheets/Authentication_Cheat_Sheet.html), checked 2026-12-09)
- For an email change, OWASP asks for time-limited nonces sent to both the current and the new address, and re-authentication for sensitive changes. ([OWASP Authentication](https://cheatsheetseries.owasp.org/cheatsheets/Authentication_Cheat_Sheet.html), checked 2026-12-09)
- Password-reset poisoning: if a site builds the reset link from a user-controlled Host header, the victim gets a genuine email whose link points to the attacker's domain. ([PortSwigger: password reset poisoning](https://portswigger.net/web-security/host-header/exploiting/password-reset-poisoning), checked 2026-12-10)
- The USENIX Security 2022 paper "Pre-hijacked accounts: An Empirical Study of Security Failures in User Account Creation on the Web" studied 75 popular services and found at least 35 vulnerable. The root cause is using an account before the user has proved ownership of the identifier, and its advice includes invalidating sessions and tokens on password reset and removing unverified accounts. ([USENIX Security 2022](https://www.usenix.org/conference/usenixsecurity22/presentation/sudhodanan), checked 2026-12-10)

### Assessment

- Assessment: register with email and password, then confirm the address with a 6-digit code before the tenant is created. Store only a hash of the code, expire it after 10 minutes, allow a handful of attempts, and keep the failure count across resends.
- Assessment: build reset and confirmation links from configuration, never from the request's Host header.
- Assessment: delete unconfirmed sign-ups after a short window, so nobody can reserve an email address before its owner registers.

## Passwords and Argon2id

### Findings

- NIST: single-factor passwords are at least 15 characters (8 when used only inside MFA), verifiers accept at least 64 characters, impose no other composition rules and no periodic changes, and check a blocklist. ([NIST SP 800-63B-4](https://pages.nist.gov/800-63-4/sp800-63b.html), checked 2026-12-09)
- OWASP's minimum Argon2id settings are 46 MiB with 1 iteration, 19 MiB with 2, 12 MiB with 3, 9 MiB with 4 and 7 MiB with 5, all with parallelism 1. OWASP says "These configuration settings provide an equal level of defense", that the only difference is CPU against RAM, and that the work factor should be benchmarked on the target system. ([OWASP Password Storage](https://cheatsheetseries.owasp.org/cheatsheets/Password_Storage_Cheat_Sheet.html), checked 2026-12-10)
- OWASP warns that a work factor that is too high lets an attacker carry out a denial of service, and that hashing should generally take less than one second. ([OWASP Password Storage](https://cheatsheetseries.owasp.org/cheatsheets/Password_Storage_Cheat_Sheet.html), checked 2026-12-10)
- RFC 9106 recommends t=3, p=4 and 64 MiB as the "uniformly safe" option when much less than 2 GiB is available, and says to lower memory only if even t=1 exceeds the time budget. ([RFC 9106 section 4](https://www.rfc-editor.org/rfc/rfc9106.html#name-parameter-choice), checked 2026-12-10)
- Keycloak's sizing guide allocates 1 vCPU for each 15 password logins per second and says most of its CPU time is spent hashing passwords. ([Keycloak sizing](https://www.keycloak.org/high-availability/single-cluster/concepts-memory-and-cpu-sizing), checked 2026-12-10)
- Ory Kratos documents out-of-memory crashes and an HTTP 429 "The server is verifying too many passwords at the moment" when Argon2 is mis-sized. ([Kratos: Argon2 out of memory](https://www.ory.com/docs/kratos/debug/performance-out-of-memory-password-hashing-argon2), checked 2026-12-10)
- The Azure Bv1 series, which contains the 1 vCPU, 1 GiB Standard_B1s, lists a 10% base CPU with 6 credits banked per hour and 144 at most, and is in the End of Life stage with an announced retirement (page updated 2026-09-27). ([Azure Bv1 series](https://learn.microsoft.com/en-us/azure/virtual-machines/sizes/general-purpose/bv1-series), checked 2026-12-10)

### Assessment

- Assessment: pick the Argon2id row only after a benchmark on the real VM under sustained load (team choice 9 in `../open-questions.md`). A burstable VM, as the `Standard_B2als_v2` is, can run out of CPU credits during a burst of logins, so cap concurrent hashes with a semaphore and return 429 beyond it.
- Assessment: the VM is the `Standard_B2als_v2` of the Basv2 series since 22 December 2026, not the Standard_B1s above, so that retirement does not concern it.

## Google sign-in

### Findings

- Google's backend guide: verify the ID token signature against Google's keys, check that `iss` is `accounts.google.com` or `https://accounts.google.com`, that `aud` is one of the app's client IDs and that `exp` has not passed, and use `sub` as the user ID, not the email. Google is authoritative for the email only for `@gmail.com` addresses or when the `hd` claim is present. ([Google: authenticate with a backend server](https://developers.google.com/identity/sign-in/web/backend-auth), checked 2026-12-09)
- On Android, Credential Manager requests the Google ID token with the web client ID as server client ID and a nonce that the server must check. ([Android: Sign in with Google implementation](https://developer.android.com/identity/sign-in/credential-manager-siwg-implementation), checked 2026-12-09)
- For desktop apps, Google recommends a loopback redirect, requires PKCE, says custom URI schemes are no longer supported, and requires the system browser. ([Google: OAuth for native apps](https://developers.google.com/identity/protocols/oauth2/native-app), checked 2026-12-09)
- RFC 8252 says native apps must use an external user agent, not an embedded one, and allows a loopback redirect on any port. RFC 9700 requires PKCE for public clients and exact redirect URI matching, with the port allowed to vary for native loopback. ([RFC 8252](https://www.rfc-editor.org/rfc/rfc8252), [RFC 9700](https://www.rfc-editor.org/rfc/rfc9700), checked 2026-12-09)
- The `openidconnect` crate 4.1.0 was released on 2026-10-31. The `oauth2` crate's latest release is 5.0.0 of 2025-01-21, with nothing since. ([crates.io openidconnect](https://crates.io/api/v1/crates/openidconnect), [crates.io oauth2](https://crates.io/api/v1/crates/oauth2), checked 2026-12-10)

### Assessment

- Assessment: the API exposes one endpoint that takes a Google ID token and a nonce, verifies it and returns the API's own tokens. Both the Android client and a desktop client can use it, and only the way they obtain the ID token differs.

## Account linking

### Findings

- OWASP: "Do not automatically link accounts solely because their `email`, `preferred_username`, or other profile attributes match." Identify a federated identity by `iss` and `sub` together, and authenticate the identity being added before saving the link. ([OWASP Authentication](https://cheatsheetseries.owasp.org/cheatsheets/Authentication_Cheat_Sheet.html), checked 2026-12-10)

### Assessment

- Assessment: link a Google identity to an existing password account only from a signed-in session, after the user proves both. Store the link as `(iss, sub)`.

## Sessions and refresh tokens

### Findings

- RFC 9700 requires refresh tokens of public clients to be sender-constrained or rotated. With rotation, every refresh issues a new token and invalidates the old one, and if an invalidated token is presented the server revokes the active one. ([RFC 9700](https://www.rfc-editor.org/rfc/rfc9700), checked 2026-12-09)
- Auth0 revokes the whole token family when an invalidated refresh token is reused, logs the event, and its page mentions no leeway period. ([Auth0: refresh token rotation](https://auth0.com/docs/secure/tokens/refresh-tokens/refresh-token-rotation), checked 2026-12-09)
- RFC 8628 (device authorisation grant) gives a device a short user code to approve on a second device, and warns that user codes have low entropy and need rate limits and short lifetimes. ([RFC 8628](https://www.rfc-editor.org/rfc/rfc8628), checked 2026-12-09)
- jsonwebtoken advisory GHSA-h395-gr6q-cpjc (CVE-2026-25537): a time claim such as `nbf` sent as a string was treated as absent and its check skipped. All versions before 10.3.0 were affected, and 10.3.0 fixed it. ([OSV](https://osv.dev/vulnerability/GHSA-h395-gr6q-cpjc), checked 2026-12-10)

### Assessment

- Assessment: short-lived access JWTs and opaque refresh tokens stored as hashes, rotated on use, with family revocation on reuse. A short grace window for the previous token covers a device that lost the response, which matters for a till on a weak connection. `../stack.md`, layer 4, picks opaque tokens instead (decided 19 December 2026).
- Assessment: the back-office web app uses an opaque session cookie (layer 4 of `../stack.md`).
- Assessment: always list `exp` and `nbf` in the jsonwebtoken required claims, and keep the crate at 12.0.0 or later (`../stack.md`, layer 4).

## Roles and authorisation

Decided by the owner on 11 December 2026 (Q19, in part): release 1 ships generic role templates
(Owner, Manager, Cashier) that a tenant clones and edits, and the defaults for a cafe are tuned
after the head bar interview. Decided on 17 December 2026 (Q19): no action needs a supervisor
approval, and an action the staff member's role lacks is refused.

### Findings

- Lightspeed X-Series has one role per user, with built-in Account owner, Admin, Manager and Cashier plus custom roles based on Cashier or Manager. ([Lightspeed X-Series](https://x-series-support.lightspeedhq.com/hc/articles/224864827), checked 2026-12-09)
- Loyverse has preset Owner, Administrator, Manager and Cashier roles plus custom roles. ([Loyverse: access rights](https://help.loyverse.com/help/how-manage-access-rights-employees), checked 2026-12-09)
- Square has custom permission sets, and a user without permission keys in a manager passcode for a custom amount. ([Square: employee permissions](https://square.com/help/ie/en/article/5822-employee-permissions), checked 2026-12-09)
- In Shopify POS, roles accumulate, and actions such as custom discounts and refunds can need a manager's PIN (search snippet). ([Shopify: POS roles](https://help.shopify.com/en/manual/sell-in-person/shopify-pos/staff-management/pos-roles), checked 2026-12-09)
- Policy engines with Rust support: `casbin` 2.20.0 (Apache-2.0, RBAC with domains) and `cedar-policy` 4.15.0 (Apache-2.0). OpenFGA lists no Rust SDK. ([crates.io casbin](https://crates.io/api/v1/crates/casbin), [crates.io cedar-policy](https://crates.io/api/v1/crates/cedar-policy), [OpenFGA docs](https://openfga.dev/docs/fga), checked 2026-12-09)

### Assessment

- Assessment: roles and permissions in plain tables (role, permission, membership with an optional outlet list) checked in Rust are enough at this size. A policy engine adds a second language for little gain.

## Building identity in Rust

### Findings

- OWASP ASVS 5.0.0 was released on 30 May 2025 and is the latest stable version. Chapter V6 Authentication has 47 requirements, V7 Session Management 19, V9 Self-contained Tokens 7 and V10 OAuth and OIDC 36, of which V10.4 Authorization Server has 16. ([ASVS releases](https://github.com/OWASP/ASVS/releases), [ASVS 5.0.0 CSV](https://raw.githubusercontent.com/OWASP/ASVS/master/5.0/docs_en/OWASP_Application_Security_Verification_Standard_5.0.0_en.csv), checked 2026-12-10)

### Assessment

- Assessment: an in-house build should use ASVS V6, V7 and V9 as its checklist. The API issues its own tokens to its own clients and is not a general OAuth server, so most of V10.4 does not apply.
- Assessment: the owner's answer included an external security test before launch in the option text. `../contract/questions.md` proposes it as row Q18a.

## How Indonesian owners sign up

### Findings

- Kasir Pintar's App Store listing (version 2.7.0) mentions login and registration with Apple ID and Google, and a fix for phone-number verification. ([Kasir Pintar on the App Store](https://apps.apple.com/app/id1594336570), checked 2026-12-10)

### Assessment

- Assessment: other Indonesian POS sign-up flows (Mekari, majoo, Qasir, Pawoon) were seen only in search summaries, which point to phone numbers and WhatsApp codes being common. Email and Google cover the owner decision. WhatsApp or SMS codes are a later addition with a per-message cost.
