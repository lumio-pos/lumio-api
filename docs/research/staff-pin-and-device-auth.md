# Staff PINs, device enrolment and device keys

What the research says about cashiers who sign in with a PIN on a shared till, how a till is
enrolled and revoked, and how a device proves who it is to the API. Owner and manager accounts
are in `identity-and-auth.md`.

Decided by the owner on 11 December 2026 (Q18b): every staff PIN has 6 digits. On the cashier
device a staff member picks their own profile name and enters the PIN, without typing an email.
An email is required only for people who sign in to the back office (owner, manager), so a cashier
may have no email. Easily guessed PINs such as 123456 and 000000 are rejected. A PIN works only on
a device that is enrolled to the outlet. Repeated wrong PINs lock the profile. The number of wrong
PINs before the lock, and how a locked profile is released, are team choice 16 in
`../open-questions.md`.

How to read this file. Each bullet under "Findings" is a sourced fact: the link and the check
date at the end of the bullet cover every sentence in it. "Search summary only" means the page
itself was not opened. A bullet that starts with "Assessment" is a judgement, not a sourced fact.
All pages were read on 10 December 2026.

## How POS vendors handle staff PINs

### Findings

- Shopify POS: a "POS app-only user" needs no email address, but such users can be added only for locations on POS Pro, and a PIN is created automatically when the user is added. ([Shopify: adding POS staff](https://help.shopify.com/en/manual/sell-in-person/shopify-pos/staff-management/add-staff), checked 2026-12-10)
- Shopify POS PINs are 4 to 6 digits and unique per staff member. After 5 incorrect entries, the next attempt is blocked for 30 seconds, and the page describes no longer lockout. ([Shopify: managing your POS PIN](https://help.shopify.com/en/manual/sell-in-person/shopify-pos/manage-your-shopify-pos-pin), checked 2026-12-10)
- Shopify's security guide says "don't share PINs between staff", lets restricted actions require approval by a permitted staff member, and lets a lost device be logged out or removed remotely. ([Shopify: securing your POS setup](https://help.shopify.com/en/manual/sell-in-person/getting-started/securing-your-pos-setup), checked 2026-12-10)
- Square needs an email address or phone number to add a team member. ([Square: team management](https://squareup.com/help/us/en/article/5591), checked 2026-12-10)
- Square's personal passcode is a unique 4-digit code. A shared team passcode "does not support the ability to track time, sales, or activity by team member". ([Square: passcodes at point of sale](https://squareup.com/help/us/en/article/8357), checked 2026-12-10)
- Toast's POS access code is 3 to 8 digits and unique per location. ([Toast: POS access code](https://support.toasttab.com/en/article/Find-or-Edit-an-Employee-s-POS-Access-Code), checked 2026-12-10)
- Toast's offline mode lets employees clock in and out, says that "Without an internet connection, no one can log back into the app", and still allows Switch User. The page does not mention employee PINs or passcodes. ([Toast: offline mode](https://support.toasttab.com/en/article/Offline-Mode-Using-Toast-During-a-Local-Network-Outage), checked 2026-12-10)
- Lightspeed R-Series requires a PIN of at least six digits for employees with sensitive permissions such as managers, and rejects easy PINs such as 1234. ([Lightspeed Retail: login credentials](https://retail-support.lightspeedhq.com/hc/en-us/articles/229129648-Setting-login-credentials), checked 2026-12-10)
- Lightspeed K-Series: the user taps their name and then enters the PIN. ([Lightspeed K-Series: clocking in and out](https://k-series-support.lightspeedhq.com/hc/articles/360050309174), checked 2026-12-10)
- Loyverse requires every POS user, owner or employee, to have a unique 4-digit PIN that identifies them on the POS. ([Loyverse: PIN code access](https://help.loyverse.com/help/pin-code-access), checked 2026-12-10)
- Odoo 19: employees select their name or scan a badge, then enter their PIN if one is set. ([Odoo 19: employee login](https://www.odoo.com/documentation/19.0/applications/sales/point_of_sale/extra/employee_login.html), checked 2026-12-10)
- majoo clock-in: the cashier picks their name from a list, then enters a PIN on a keypad. ([majoo: absensi karyawan](https://majoo.id/panduan-pengguna/detail/239), checked 2026-12-10)

### Assessment

- Assessment: PIN-only staff are normal in the market. Two models exist. In "the PIN identifies the person" (Square, Toast, Shopify, Loyverse), PINs must be unique, so a rejected choice tells the owner that someone else uses it. In "pick your name, then PIN" (majoo, Odoo, Lightspeed K-Series), PINs need not be unique, a guess targets one person, and lockout can be per staff member. The owner chose the second model on 11 December 2026.
- Assessment: offline unlocking of an already signed-in app is the common pattern, and a full sign-in needs the network.

## What the standards say

### Findings

- NIST SP 800-63B-4 section 3.2.10: activation secrets must be at least 4 characters, should be at least 6, and may be entirely numeric. A blocklist should be used. Consecutive failed attempts are limited to no more than 10, after which the authenticator is disabled, and the activation secret stays within the authenticator and its user endpoint. ([NIST SP 800-63B-4](https://pages.nist.gov/800-63-4/sp800-63b.html), checked 2026-12-10)
- NIST section 3.1.1.2: passwords used only inside multi-factor authentication are at least 8 characters. ([NIST SP 800-63B-4](https://pages.nist.gov/800-63-4/sp800-63b.html), checked 2026-12-10)
- OWASP ASVS 5.0.0 requirement 6.2.1 (level 1) asks for user-set passwords of at least 8 characters, with 15 strongly recommended. The V6.2 section intro classes PINs as passwords. The V6 chapter has no requirement on offline or on-device authentication. ([ASVS 5.0.0 V6](https://raw.githubusercontent.com/OWASP/ASVS/v5.0.0/5.0/en/0x15-V6-Authentication.md), checked 2026-12-10)

### Assessment

- Assessment: if the PIN only unlocks a key or token held on the device, the NIST activation-secret rules apply, and 4 digits with a device-enforced limit of 10 conform. If the server checks a PIN as a stand-alone credential, password rules apply and no short PIN conforms. So the server should never accept a bare staff PIN as a login.

## Four or six digits

### Findings

- The IEEE S&P 2020 paper "This PIN Can Be Easily Guessed" (1,220 participants) found no evidence that 6-digit PINs give a security advantage over 4-digit PINs against a throttled guessing attacker. Without a blocklist, 5, 8 and 17 % of 4-digit PINs fell in 10, 30 and 100 guesses, against 6, 9 and 14 % of 6-digit PINs. The significance tests (p = 0.16, 0.44 and 0.19) were run on the first-choice PIN pools, not on these control groups. ([arXiv 2003.04868](https://arxiv.org/abs/2003.04868), [ar5iv full text](https://ar5iv.labs.arxiv.org/html/2003.04868), checked 2026-12-10)
- The same paper found small blocklists such as iOS's of little benefit, a 4-digit blocklist of 2,740 PINs cut guessing to 0, 0 and 1 %, and says "a blocklist at about 10 % of the PIN space may provide the best balance". ([ar5iv full text](https://ar5iv.labs.arxiv.org/html/2003.04868), checked 2026-12-10)
- The ACSAC 2017 paper "Towards Baselines for Shoulder Surfing on Mobile Authentication" found 6-digit PINs shoulder-surfed in 10.8 % of single observations and 26.5 % of multiple observations. ([arXiv 1709.04959](https://arxiv.org/abs/1709.04959), checked 2026-12-10)
- Windows Hello rejects PINs with a constant digit-to-digit step such as 1111 or 1234, which "always results in a list of 100 disallowed PINs". The TPM has anti-hammering, and the server and client keep no copy of the PIN. ([Windows Hello for Business FAQ](https://learn.microsoft.com/en-us/windows/security/identity-protection/hello-for-business/faq), checked 2026-12-10)

### Assessment

- Assessment: at a counter the main threat is a colleague who watches or is told the PIN, and length barely helps against that. What helps: random PINs offered by default, a blocklist, name-first sign-in, and re-entering the supervisor PIN for each approval.
- Assessment: for the lock, a defensible default is a per-staff counter of 5 failures then a timed lock, and a hard disable after 10 that needs a manager reset online. The numbers are team choice 16 in `../open-questions.md`.

## Enrolling and revoking a device

### Findings

- Square device codes are created in the dashboard for a location. An unused code expires after 48 hours, and "Resetting a device code will sign the paired device out." ([Square: device codes](https://squareup.com/help/us/en/article/8339), checked 2026-12-10)
- For the Square Terminal API, the seller must use the device code to sign in to the terminal within 5 minutes. ([Square: integrate Square Terminal](https://developer.squareup.com/docs/terminal-api/integrate-square-terminal), checked 2026-12-10)
- Android key attestation lets a server check that a key is hardware-backed. Validation must happen on a trusted server, each certificate must be checked against the revocation list, and a new ECDSA root began signing attestation chains on 1 February 2026. Devices that are not Google Play devices may use a maker's root or software attestation. ([Android: key attestation](https://developer.android.com/privacy-and-security/security-key-attestation), checked 2026-12-10)
- The Windows Platform Crypto Provider is a CNG key storage provider backed by the TPM, so private keys "cannot be extracted, even by malicious software". ([Microsoft: CNG key storage providers](https://learn.microsoft.com/en-us/windows/win32/seccertenroll/cng-key-storage-providers), checked 2026-12-10)
- On Linux, `systemd-creds` encrypts credentials with a key from the TPM2, from a key file, or both. ([systemd: credentials](https://systemd.io/CREDENTIALS/), checked 2026-12-10)
- Rust crates: `tss-esapi` 7.7.0 (latest stable, a wrapper around the TSS 2.0 Enhanced System API) and `keyring-core` 1.1.0. ([crates.io tss-esapi](https://crates.io/api/v1/crates/tss-esapi), [crates.io keyring-core](https://crates.io/api/v1/crates/keyring-core), checked 2026-12-10)

### Assessment

- Assessment: a manager creates a short-lived enrolment code in the back office, bound to one outlet. Minutes are safer than Square's 48 hours, because the code is a bearer secret. The till generates a key pair in its key store (EC P-256 on Android, the desktop key type to be agreed) and sends the public key, the code, and on Android the attestation chain and security level. The server stores the key and returns the device credential.
- Assessment: keep "sign out the device" and "revoke the device and wipe local data at next contact" as separate actions. A revoked device must still be able to push its unsynced sales once.
- Assessment: the 7-day offline lock is a product choice. No vendor documents a device-trust timeout for cash-only offline selling.

## Proving the device on each refresh

### Findings

- RFC 9449 (DPoP) binds tokens to a client key through a signed proof per request, and for public clients requires the refresh token to be bound to that key. ([RFC 9449](https://www.rfc-editor.org/rfc/rfc9449), checked 2026-12-10)
- The `dpop-verifier` crate 4.4.0 supports ES256 only. ([crates.io dpop-verifier](https://crates.io/api/v1/crates/dpop-verifier), checked 2026-12-10)

### Assessment

- Assessment: a simpler pattern than full DPoP is enough. On refresh, the device signs `{device_id, refresh token id, server nonce, timestamp}` with its device key, and the server checks the signature, the nonce and rotation. Access tokens stay short-lived bearer tokens. This is not a standard, so it needs its own tests.
- Assessment: ES256 (P-256) works with Android Keystore. Whether TPM 2.0 chips accept ECDSA P-256 through the Windows Platform Crypto Provider is not established, so the key type for the desktop cashier is to be agreed with it. One algorithm for every client is the aim, not a confirmed fact.

## What the API stores for staff

### Findings

- UU 27/2022 Article 4 classes biometric data as specific personal data. ([pasal.id: UU 27/2022 Art. 4](https://pasal.id/peraturan/uu/uu-no-27-tahun-2022/pasal-4), checked 2026-12-10)
- PP 33/2026 Article 14 requires a written processor agreement covering scope, method, data types, data-subject categories, duration, audit and sub-processors (secondary source). ([SIP Law: PP 33/2026](https://siplawfirm.id/id/publikasi/pp-33-2026-pelindungan-data-pribadi-kewajiban-korporasi), checked 2026-12-10)
- The ACFE 2026 Occupational Fraud report (2,402 cases) says the presence of anti-fraud controls is associated with lower fraud losses and quicker detection. ([ACFE Report to the Nations 2026](https://www.acfe.com/rttn), checked 2026-12-10)

### Assessment

- Assessment: a staff profile holds a name, role memberships per outlet, and a PIN verifier (Argon2id or PBKDF2 over a random salt, team choice 17 in `../open-questions.md`), never the PIN. The verifier syncs to the outlet's devices, which check PINs offline and keep a per-staff failure counter.
- Assessment: PIN resets and hard-disable releases are online-only actions by a manager.
- Assessment: every approval is stored with both the requester and the approver, bound to the specific void, refund or discount. A shared team PIN is not offered.
- Assessment: fingerprint login would make the merchant process specific personal data (explicit consent, DPIA). It is left out.
- Assessment: on a Linux till without a TPM, someone who copies the local database and key can brute-force a 6-digit PIN offline. Linux tills come with the desktop cashier after release 1 (decided by the owner on 11 December 2026), so accept that risk explicitly before they ship, and offset it with server-side anomaly checks on sync.
