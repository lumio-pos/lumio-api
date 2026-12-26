use std::{
    collections::HashMap,
    hash::Hash,
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

use axum::{
    extract::{ConnectInfo, MatchedPath, Request, State},
    http::Method,
    middleware::Next,
    response::{IntoResponse, Response},
};
use sea_orm::prelude::Uuid;
use sha2::{Digest, Sha256};

use super::{
    client_key::client_key,
    error::{ApiError, rate_limited},
};
use crate::{
    identity::Email,
    window::{Budget, FixedWindow},
};

const HOUR: Duration = Duration::from_secs(60 * 60);

// Each number is an assessment: `docs/open-questions.md`, item 30, says the per-IP limits are
// settled here and gives no figures. They leave room for the several back-office users of one
// shop, who share the shop router's address (`docs/stack.md`, layer 3, risk).

// A sign-up is a start and a confirm, and a typo or a lost mail costs a few more. 20 an hour lets
// a handful of people sign up from one office and stops anyone from mining the 6-digit codes.
const REGISTRATION: Budget = Budget::new(20, HOUR);

// Staff sign in at shift start from one shop address. 60 in 10 minutes is far above any shop and
// is about one password check a second, which the VM can hash.
const SIGN_IN: Budget = Budget::new(60, Duration::from_secs(10 * 60));

// The owner app refreshes its pair every 15 minutes and hashes no password, so a refresh is far
// cheaper than a sign-in. Many owner phones share one carrier address, and a phone that comes back
// online refreshes at once, so the budget is 300 in 10 minutes. It is still
// half a try a second for anyone guessing a 256-bit token.
const REFRESH: Budget = Budget::new(300, Duration::from_secs(10 * 60));

// Reset requests, reset confirms, password changes and invitation accepts are rare for a person. 20
// an hour covers a shop that resets several staff passwords, or accepts several invitations, in one
// sitting.
const PASSWORD: Budget = Budget::new(20, HOUR);

// A manager sets the PINs of a shop in one sitting, with a few retries. Every set is a PBKDF2 hash
// on the VM's sustained 0.6 vCPU, and a trial tenant costs nothing to make, so no tenant may spend
// the CPU of the others. 60 in 10 minutes is far above a shop and is about one set every 10
// seconds.
const STAFF_PIN: Budget = Budget::new(60, Duration::from_secs(10 * 60));

// A till enrols once, when a manager sets it up, and a shop sets up its tills in one sitting with a
// few retries after a typo. The 30-bit secret and the 5 tries of each code are the guard against
// guessing, and this budget is the guard against guessing handles. 20 an hour is far above any
// shop, whose tills share one address.
const ENROLMENT: Budget = Budget::new(20, HOUR);

// A till refreshes its pair every 15 minutes, and a shop's tills share one address. A refresh
// checks one signature, which is cheaper than a password check, so the budget is the one of the
// owner app: it is still half a try a second for anyone guessing a 256-bit token.
const DEVICE_REFRESH: Budget = Budget::new(300, Duration::from_secs(10 * 60));

// The few staff of Lumio sign in to the console a few times a day, and one sign-in with an email code
// takes 3 requests. 60 in 10 minutes leaves room for typing errors and for colleagues who share an
// address, and one address still gets less than 9,000 tries a day (assessment).
const PLATFORM_ACCESS: Budget = Budget::new(60, Duration::from_secs(10 * 60));

// One mailbox gets at most 3 sign-up emails an hour. 72 codes a day then give at most 5 + 71 = 76
// wrong codes (5 on the first code, then 1 per code), so a third party cannot reach the 100 wrong
// codes in 24 hours that drops sign-ups for someone else's address.
const START_PER_EMAIL: Budget = Budget::new(3, HOUR);

// One mailbox gets at most 3 reset links in 15 minutes. The per-account throttle of 2 minutes
// stays in front of the database.
const RESET_PER_EMAIL: Budget = Budget::new(3, Duration::from_secs(15 * 60));

// Every staff PIN check of a refund on a till is one PBKDF2 run on the VM's sustained 0.6 vCPU, and
// a stolen device token could send them for any staff id. A till refunds a few times an hour, so 30
// in 10 minutes is far above a shop and is one run every 20 seconds per till (assessment). The
// middleware cannot see the device, and would count the refunds of the back office that hash
// nothing, so this budget is counted by the handler, per device.
const REFUND_PIN: Budget = Budget::new(30, Duration::from_secs(10 * 60));

// A browser error report is anonymous and each one becomes a log line of up to about 60 KB on the
// one VM's disk. A page that fails in a loop sends a few reports a second, so 30 a minute per
// address lets a real tab report its errors for a while and caps a flood from one address
// (assessment).
const BROWSER_ERRORS: Budget = Budget::new(30, Duration::from_secs(60));

// The per-address budgets multiply with the addresses an attacker has, so the reports that pass
// validation also share one budget for the whole service. 60 a minute is far above the traffic of
// release 1 and caps the log at about 3.6 MB a minute. Reports are best effort, so losing some in
// a flood is acceptable (assessment).
const BROWSER_ERRORS_TOTAL: Budget = Budget::new(60, Duration::from_secs(60));

// `GET /openapi.json` answers anyone with the largest body the API has, and each answer is sent from
// the one VM. A client reads it once, at build time, and the deploy asks once, so 30 in 10 minutes
// is far above both (assessment).
const OPENAPI_DOCUMENT: Budget = Budget::new(30, Duration::from_secs(10 * 60));

// Every scanned address or invented email adds a key, so each map has a hard cap and never grows
// past it. A key costs about 100 bytes, so a table is about 1 MB.
const MAX_KEYS: usize = 10_000;

// Once the client map is full, a new client shares one bucket per group instead of getting a key.
// Counters that exist are never evicted, so an attacker rotating addresses cannot reset an honest
// client's budget, and expired keys are swept when the map is full. The bucket is the budget of 10
// clients: small enough that the VM still hashes no more than ten clients' worth of passwords from
// strangers, large enough that a few honest newcomers are not refused while an attacker holds the
// map. When it is spent, only clients without a key wait, for at most one window.
const OVERFLOW_CLIENTS: u32 = 10;

// A full table of live keys must not be scanned on every request.
const SWEEP_MIN_GAP: Duration = Duration::from_secs(60);

/// The routes that share one per-IP budget. A group is one variant here and one row of
/// `CLIENT_GROUPS`, in the same order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Group {
    Registration,
    SignIn,
    Password,
    Refresh,
    StaffPin,
    Enrolment,
    DeviceRefresh,
    BrowserErrors,
    PlatformAccess,
    OpenApiDocument,
}

// The method of a row is the one that reaches a handler on its paths. Any other method gets 405
// without work, and counting it would let any web page spend an address's budget with an image
// tag. The one GET row can be spent that way, which costs its visitor only the document. A request
// is counted only when both its method and its route match a row.
const CLIENT_GROUPS: [(Group, Budget, Method, &[&str]); 10] = [
    (
        Group::Registration,
        REGISTRATION,
        Method::POST,
        &["/auth/sign-up/email", "/auth/verify-email"],
    ),
    (
        Group::SignIn,
        SIGN_IN,
        Method::POST,
        &["/auth/sign-in/email", "/auth/app/sign-in"],
    ),
    (
        Group::Password,
        PASSWORD,
        Method::POST,
        &[
            "/auth/request-password-reset",
            "/auth/reset-password",
            "/auth/change-password",
            "/invitations/accept",
        ],
    ),
    (
        Group::Refresh,
        REFRESH,
        Method::POST,
        &["/auth/refresh-token"],
    ),
    (
        Group::StaffPin,
        STAFF_PIN,
        Method::PUT,
        &["/staff/{staffId}/pin"],
    ),
    (
        Group::Enrolment,
        ENROLMENT,
        Method::POST,
        &["/devices/enrol"],
    ),
    (
        Group::DeviceRefresh,
        DEVICE_REFRESH,
        Method::POST,
        &["/devices/refresh"],
    ),
    (
        Group::BrowserErrors,
        BROWSER_ERRORS,
        Method::POST,
        &["/browser-errors"],
    ),
    (
        Group::PlatformAccess,
        PLATFORM_ACCESS,
        Method::POST,
        &[
            "/platform/auth/sign-in",
            "/platform/auth/sign-in/email/start",
            "/platform/auth/sign-in/email",
            "/platform/auth/sign-in/second-step",
            "/platform/auth/setup/start",
            "/platform/auth/setup",
        ],
    ),
    (
        Group::OpenApiDocument,
        OPENAPI_DOCUMENT,
        Method::GET,
        &["/openapi.json"],
    ),
];

impl Group {
    fn of(method: &Method, path: &str) -> Option<Self> {
        CLIENT_GROUPS
            .iter()
            .find(|(_, _, row_method, paths)| row_method == method && paths.contains(&path))
            .map(|(group, ..)| *group)
    }

    fn budget(self) -> Budget {
        CLIENT_GROUPS[self as usize].1
    }
}

/// The budgets that count requests per email address.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum EmailGroup {
    Start,
    Reset,
}

impl EmailGroup {
    fn budget(self) -> Budget {
        match self {
            Self::Start => START_PER_EMAIL,
            Self::Reset => RESET_PER_EMAIL,
        }
    }
}

// A fixed window per key.
struct Table<K> {
    windows: HashMap<K, FixedWindow>,
    swept: Option<Instant>,
}

impl<K> Default for Table<K> {
    fn default() -> Self {
        Self {
            windows: HashMap::new(),
            swept: None,
        }
    }
}

impl<K: Eq + Hash> Table<K> {
    // Whether the key has a window or may get one. A full table first frees its expired keys, but
    // not more than once in `SWEEP_MIN_GAP`.
    fn has_room(&mut self, key: &K, now: Instant) -> bool {
        if self.windows.len() < MAX_KEYS || self.windows.contains_key(key) {
            return true;
        }
        let due = self
            .swept
            .is_none_or(|at| now.saturating_duration_since(at) >= SWEEP_MIN_GAP);
        if due {
            self.windows.retain(|_, window| window.ends() > now);
            self.swept = Some(now);
        }
        self.windows.len() < MAX_KEYS
    }

    fn count(&mut self, key: K, budget: Budget, now: Instant) -> Result<(), Duration> {
        self.windows
            .entry(key)
            .or_insert_with(|| FixedWindow::new(budget, now))
            .hit(budget, now)
    }
}

// `None` is the shared bucket of the clients that have no key of their own.
#[derive(Default)]
struct Tables {
    clients: Table<(Group, Option<IpAddr>)>,
    // Apart from `clients`, because any web page can make its visitors ask for the document, and
    // their addresses must not take the keys of a sign-in.
    openapi_clients: Table<(Group, Option<IpAddr>)>,
    // The hash of the normalised address, so the map never holds an address.
    emails: Table<(EmailGroup, [u8; 32])>,
    devices: Table<Uuid>,
    // One key, `()`: the window of `BROWSER_ERRORS_TOTAL` for the whole service.
    browser_errors: Table<()>,
}

/// Fixed-window counters for the sign-up, sign-in, password, staff PIN, device, browser error,
/// console access and OpenAPI document routes, for the PIN checks of a device and for the browser
/// error reports of the whole service, kept in memory in one process. The numbers are the constants
/// above.
#[derive(Clone, Default)]
pub(super) struct RateLimiter(Arc<Mutex<Tables>>);

// Plus-addressing reaches one mailbox, so its aliases share one budget.
fn mailbox_key(email: &Email) -> [u8; 32] {
    let address = email.as_str();
    let mailbox = match address.split_once('@') {
        Some((local, domain)) => {
            format!("{}@{domain}", local.split('+').next().unwrap_or(local))
        }
        None => address.to_owned(),
    };
    Sha256::digest(mailbox.as_bytes()).into()
}

impl RateLimiter {
    pub(super) fn new() -> Self {
        Self::default()
    }

    // The tables hold only counters, so a panic in another thread leaves nothing broken and a
    // poisoned lock is taken as it is. The lock is never held across an await.
    fn lock(&self) -> MutexGuard<'_, Tables> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn check_client(&self, group: Group, address: IpAddr, now: Instant) -> Result<(), Duration> {
        let budget = group.budget();
        let mut tables = self.lock();
        let clients = match group {
            Group::OpenApiDocument => &mut tables.openapi_clients,
            _ => &mut tables.clients,
        };
        let key = (group, Some(address));
        if clients.has_room(&key, now) {
            clients.count(key, budget, now)
        } else {
            let overflow = Budget::new(budget.limit * OVERFLOW_CLIENTS, budget.window);
            // Not capped: there is one such key per group.
            clients.count((group, None), overflow, now)
        }
    }

    /// Whether this address may still cause a request of `group`, and counts the request when it
    /// may. The caller answers an address over its budget exactly as it answers one within it, so
    /// the budget tells nothing about which addresses have an account.
    pub(super) fn email_within_budget(
        &self,
        group: EmailGroup,
        email: &Email,
        now: Instant,
    ) -> bool {
        let key = (group, mailbox_key(email));
        let mut tables = self.lock();
        // A full table lets a new address through: the budget of a mailbox is a courtesy to its
        // owner, and refusing would silently drop honest mail whenever an attacker fills the
        // table. The per-IP budget and the mail budget still bound the mail.
        if !tables.emails.has_room(&key, now) {
            return true;
        }
        tables.emails.count(key, group.budget(), now).is_ok()
    }

    /// Takes back what `email_within_budget` counted, for a request that caused no mail.
    pub(super) fn give_back_email(&self, group: EmailGroup, email: &Email) {
        let key = (group, mailbox_key(email));
        if let Some(window) = self.lock().emails.windows.get_mut(&key) {
            window.give_back();
        }
    }

    /// Counts one browser error report against the budget of the whole service, and says how long
    /// to wait when it is spent. A refused report is not counted.
    pub(super) fn browser_error_within_budget(&self, now: Instant) -> Result<(), Duration> {
        self.lock()
            .browser_errors
            .count((), BROWSER_ERRORS_TOTAL, now)
    }

    /// Counts one PIN check of a refund for the device, and says how long to wait when the device
    /// has used its budget. A check that is refused is not counted again. A full table lets a new
    /// device through, as it does for an email: the budget guards the CPU, which the permits of
    /// the hashes cap whatever this table holds.
    pub(super) fn device_pin_within_budget(
        &self,
        device_id: Uuid,
        now: Instant,
    ) -> Result<(), Duration> {
        let mut tables = self.lock();
        if !tables.devices.has_room(&device_id, now) {
            return Ok(());
        }
        tables.devices.count(device_id, REFUND_PIN, now)
    }
}

// Runs after the origin check and before the body is read or any password is hashed, so a flood
// from outside a browser is counted and refused whatever it sends. A request to a route outside
// the groups passes.
pub(super) async fn limit_clients(
    State(limiter): State<RateLimiter>,
    request: Request,
    next: Next,
) -> Response {
    let group = request
        .extensions()
        .get::<MatchedPath>()
        .and_then(|path| Group::of(request.method(), path.as_str()));
    if let Some(group) = group {
        // The server always adds the peer address, so only a request that bypassed it lacks one.
        let Some(ConnectInfo(peer)) = request.extensions().get::<ConnectInfo<SocketAddr>>() else {
            tracing::error!("a rate limited request has no peer address");
            return ApiError::Internal.into_response();
        };
        let address = client_key(peer.ip(), request.headers());
        if let Err(wait) = limiter.check_client(group, address, Instant::now()) {
            return rate_limited(wait);
        }
    }
    next.run(request).await
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINUTE: Duration = Duration::from_secs(60);

    fn ip(last: u32) -> IpAddr {
        IpAddr::from(last.to_be_bytes())
    }

    fn email(n: u32) -> Email {
        Email::parse(&format!("user{n}@example.test")).unwrap()
    }

    fn sign_in(limiter: &RateLimiter, address: IpAddr, now: Instant) -> Result<(), Duration> {
        limiter.check_client(Group::SignIn, address, now)
    }

    #[test]
    fn a_group_is_found_by_path_and_has_its_own_budget() {
        for (group, budget, method, paths) in CLIENT_GROUPS {
            assert_eq!(group.budget().limit, budget.limit);
            for path in paths {
                assert_eq!(Group::of(&method, path), Some(group));
                // Only the method of the row is counted.
                for other in [Method::GET, Method::POST, Method::PUT, Method::PATCH] {
                    if other != method {
                        assert_eq!(Group::of(&other, path), None, "{other} {path}");
                    }
                }
            }
        }
        assert_eq!(Group::of(&Method::POST, "/api/auth/sign-in/email"), None);
        assert_eq!(Group::of(&Method::PUT, "/staff/{staffId}"), None);
    }

    #[test]
    fn a_flood_on_the_document_leaves_the_keys_of_a_sign_in_free() {
        let limiter = RateLimiter::new();
        let now = Instant::now();
        for n in 0..MAX_KEYS as u32 {
            limiter
                .check_client(Group::OpenApiDocument, ip(n), now)
                .unwrap();
        }
        // More than the shared bucket of the newcomers would allow.
        for n in 0..=SIGN_IN.limit * OVERFLOW_CLIENTS {
            sign_in(&limiter, ip(n), now).unwrap();
        }
    }

    #[test]
    fn another_address_and_another_group_are_not_affected() {
        let limiter = RateLimiter::new();
        let now = Instant::now();
        for _ in 0..PASSWORD.limit {
            limiter.check_client(Group::Password, ip(1), now).unwrap();
        }
        assert!(limiter.check_client(Group::Password, ip(1), now).is_err());
        assert!(limiter.check_client(Group::Password, ip(2), now).is_ok());
        assert!(sign_in(&limiter, ip(1), now).is_ok());
    }

    #[test]
    fn clients_with_a_key_keep_it_when_the_table_is_full() {
        let limiter = RateLimiter::new();
        let now = Instant::now();
        sign_in(&limiter, ip(0), now).unwrap();
        for last in 1..MAX_KEYS as u32 + 500 {
            // The newcomers past the cap share the overflow bucket, which can run out.
            sign_in(&limiter, ip(last), now).ok();
        }
        for _ in 1..SIGN_IN.limit {
            assert!(sign_in(&limiter, ip(0), now).is_ok());
        }
        assert!(sign_in(&limiter, ip(0), now).is_err());
    }

    #[test]
    fn clients_without_a_key_share_a_bucket_of_ten_budgets() {
        let limiter = RateLimiter::new();
        let now = Instant::now();
        for last in 0..MAX_KEYS as u32 {
            sign_in(&limiter, ip(last), now).unwrap();
        }
        let newcomer = |last: u32| sign_in(&limiter, ip(MAX_KEYS as u32 + last), now);
        for last in 0..SIGN_IN.limit * OVERFLOW_CLIENTS {
            assert!(newcomer(last).is_ok(), "{last}");
        }
        assert_eq!(newcomer(0), Err(SIGN_IN.window));
        // The overflow of one group does not touch another group, and a client with a key is
        // not counted in it.
        assert!(
            limiter
                .check_client(Group::Password, ip(MAX_KEYS as u32 + 1), now)
                .is_ok()
        );
        assert!(sign_in(&limiter, ip(1), now).is_ok());
    }

    #[test]
    fn a_full_client_table_frees_its_expired_keys_for_a_new_client() {
        let limiter = RateLimiter::new();
        let start = Instant::now();
        for last in 0..MAX_KEYS as u32 {
            sign_in(&limiter, ip(last), start).unwrap();
        }
        let later = start + SIGN_IN.window + MINUTE + Duration::from_secs(1);
        // An overflow bucket would allow ten times the limit.
        let newcomer = ip(MAX_KEYS as u32);
        for _ in 0..SIGN_IN.limit {
            assert!(sign_in(&limiter, newcomer, later).is_ok());
        }
        assert!(sign_in(&limiter, newcomer, later).is_err());
    }

    #[test]
    fn a_full_table_of_live_keys_is_not_scanned_again_within_the_gap() {
        let limiter = RateLimiter::new();
        let start = Instant::now();
        for last in 0..MAX_KEYS as u32 {
            sign_in(&limiter, ip(last), start).unwrap();
        }
        // The first newcomer sweeps, finds nothing expired and shares the overflow bucket.
        let first = start + SIGN_IN.window - Duration::from_secs(30);
        sign_in(&limiter, ip(MAX_KEYS as u32), first).unwrap();
        // The keys have expired since, but a second sweep within the gap is not made, so the next
        // newcomer is still in the bucket, which allows more than one client's limit.
        let second = start + SIGN_IN.window + Duration::from_secs(1);
        for _ in 0..=SIGN_IN.limit {
            assert!(sign_in(&limiter, ip(MAX_KEYS as u32 + 1), second).is_ok());
        }
    }

    #[test]
    fn an_email_has_three_requests_per_window_and_then_nothing_more_is_counted() {
        let limiter = RateLimiter::new();
        let start = Instant::now();
        for _ in 0..RESET_PER_EMAIL.limit {
            assert!(limiter.email_within_budget(EmailGroup::Reset, &email(1), start));
        }
        assert!(!limiter.email_within_budget(EmailGroup::Reset, &email(1), start));
        assert!(limiter.email_within_budget(EmailGroup::Reset, &email(2), start));
        assert!(limiter.email_within_budget(EmailGroup::Start, &email(1), start));
        let end = start + RESET_PER_EMAIL.window;
        assert!(limiter.email_within_budget(EmailGroup::Reset, &email(1), end));
    }

    #[test]
    fn a_device_has_thirty_pin_checks_per_window_and_another_device_is_not_affected() {
        let limiter = RateLimiter::new();
        let start = Instant::now();
        let till = Uuid::from_u128(1);
        for _ in 0..REFUND_PIN.limit {
            assert_eq!(limiter.device_pin_within_budget(till, start), Ok(()));
        }
        assert_eq!(
            limiter.device_pin_within_budget(till, start),
            Err(REFUND_PIN.window)
        );
        assert_eq!(
            limiter.device_pin_within_budget(Uuid::from_u128(2), start),
            Ok(())
        );
        let end = start + REFUND_PIN.window;
        assert_eq!(limiter.device_pin_within_budget(till, end), Ok(()));
    }

    #[test]
    fn the_service_has_sixty_browser_error_reports_per_window() {
        let limiter = RateLimiter::new();
        let start = Instant::now();
        for _ in 0..BROWSER_ERRORS_TOTAL.limit {
            assert_eq!(limiter.browser_error_within_budget(start), Ok(()));
        }
        assert_eq!(
            limiter.browser_error_within_budget(start),
            Err(BROWSER_ERRORS_TOTAL.window)
        );
        let end = start + BROWSER_ERRORS_TOTAL.window;
        assert_eq!(limiter.browser_error_within_budget(end), Ok(()));
    }

    #[test]
    fn a_full_device_table_lets_a_new_device_through_and_keeps_the_counts_it_has() {
        let limiter = RateLimiter::new();
        let now = Instant::now();
        for n in 0..MAX_KEYS as u128 {
            limiter
                .device_pin_within_budget(Uuid::from_u128(n), now)
                .unwrap();
        }
        for _ in 0..=REFUND_PIN.limit {
            let newcomer = Uuid::from_u128(MAX_KEYS as u128);
            assert_eq!(limiter.device_pin_within_budget(newcomer, now), Ok(()));
        }
        for _ in 1..REFUND_PIN.limit {
            assert_eq!(
                limiter.device_pin_within_budget(Uuid::from_u128(0), now),
                Ok(())
            );
        }
        assert!(
            limiter
                .device_pin_within_budget(Uuid::from_u128(0), now)
                .is_err()
        );
    }

    #[test]
    fn a_full_email_table_lets_a_new_address_through() {
        let limiter = RateLimiter::new();
        let now = Instant::now();
        for n in 0..MAX_KEYS as u32 + 100 {
            assert!(limiter.email_within_budget(EmailGroup::Start, &email(n), now));
        }
        // An address that has a key keeps its budget, and the loop above counted one request of it.
        for _ in 1..START_PER_EMAIL.limit {
            assert!(limiter.email_within_budget(EmailGroup::Start, &email(0), now));
        }
        assert!(!limiter.email_within_budget(EmailGroup::Start, &email(0), now));
    }

    #[test]
    fn a_full_email_table_frees_its_expired_keys() {
        let limiter = RateLimiter::new();
        let start = Instant::now();
        for n in 0..MAX_KEYS as u32 {
            limiter.email_within_budget(EmailGroup::Reset, &email(n), start);
        }
        let later = start + RESET_PER_EMAIL.window + MINUTE;
        let newcomer = email(MAX_KEYS as u32);
        for _ in 0..RESET_PER_EMAIL.limit {
            assert!(limiter.email_within_budget(EmailGroup::Reset, &newcomer, later));
        }
        assert!(!limiter.email_within_budget(EmailGroup::Reset, &newcomer, later));
    }

    #[test]
    fn two_spellings_of_one_address_share_a_budget() {
        let limiter = RateLimiter::new();
        let now = Instant::now();
        let first = Email::parse(" Siti@WarungSiti.example ").unwrap();
        let second = Email::parse("siti@warungsiti.example").unwrap();
        for _ in 0..START_PER_EMAIL.limit {
            assert!(limiter.email_within_budget(EmailGroup::Start, &first, now));
        }
        assert!(!limiter.email_within_budget(EmailGroup::Start, &second, now));
    }

    #[test]
    fn plus_aliases_of_one_mailbox_share_a_budget() {
        let limiter = RateLimiter::new();
        let now = Instant::now();
        let alias = Email::parse("siti+a@warungsiti.example").unwrap();
        let plain = Email::parse("siti@warungsiti.example").unwrap();
        for n in 0..START_PER_EMAIL.limit {
            let tagged = Email::parse(&format!("siti+{n}@warungsiti.example")).unwrap();
            assert!(limiter.email_within_budget(EmailGroup::Start, &tagged, now));
        }
        assert!(!limiter.email_within_budget(EmailGroup::Start, &alias, now));
        assert!(!limiter.email_within_budget(EmailGroup::Start, &plain, now));
    }
}
