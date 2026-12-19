use std::{
    collections::HashMap,
    hash::Hash,
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex, MutexGuard, PoisonError, Weak},
    time::{Duration, Instant},
};

use axum::{
    extract::{ConnectInfo, MatchedPath, Request, State},
    middleware::Next,
    response::{IntoResponse, Response},
};
use sha2::{Digest, Sha256};

use super::{
    API_PREFIX,
    client_key::client_key,
    error::{ApiError, rate_limited},
};
use crate::identity::Email;

// Each number is an assessment: `docs/open-questions.md`, item 30, says the per-IP limits are
// settled here and gives no figures. They leave room for the several back-office users of one
// shop, who share the shop router's address (`docs/stack.md`, layer 3, risk).

// A sign-up is a start and a confirm, and a typo or a lost mail costs a few more. 20 an hour lets
// a handful of people sign up from one office and stops anyone from mining the 6-digit codes.
const REGISTRATION_PER_IP: u32 = 20;
const REGISTRATION_WINDOW: Duration = Duration::from_secs(60 * 60);

// Staff sign in at shift start from one shop address. 60 in 10 minutes is far above any shop and
// is about one password check a second, which the VM can hash.
const SIGN_IN_PER_IP: u32 = 60;
const SIGN_IN_WINDOW: Duration = Duration::from_secs(10 * 60);

// Reset requests, reset confirms and password changes are rare for a person. 20 an hour covers a
// shop that resets several staff passwords in one sitting.
const PASSWORD_PER_IP: u32 = 20;
const PASSWORD_WINDOW: Duration = Duration::from_secs(60 * 60);

// One mailbox gets at most 3 sign-up emails an hour. 72 starts a day then give at most 5 + 71 = 76
// wrong codes (5 on the first code, then 1 per code), so a third party cannot reach the 100 wrong
// codes in 24 hours that drops sign-ups for someone else's address.
const START_PER_EMAIL: u32 = 3;
const START_WINDOW: Duration = Duration::from_secs(60 * 60);

// One mailbox gets at most 3 reset links in 15 minutes. The per-account throttle of 2 minutes
// stays in front of the database.
const RESET_PER_EMAIL: u32 = 3;
const RESET_WINDOW: Duration = Duration::from_secs(15 * 60);

// Every scanned address or invented email adds a key, so each map has a hard cap and never grows
// past it. A key costs about 100 bytes, so a table is about 1 MB.
const MAX_KEYS: usize = 10_000;

// Once the client map is full, a new client shares one bucket per group instead of getting a key.
// Counters that exist are never evicted, so an attacker rotating addresses cannot reset an honest
// client's budget, and the sweep frees the slots again within one window. The bucket is the budget
// of 10 clients: small enough that the VM still hashes no more than ten clients' worth of
// passwords from strangers, large enough that a few honest newcomers are not refused while an
// attacker holds the map. When it is spent, only clients without a key wait, for at most one window.
const OVERFLOW_CLIENTS: u32 = 10;

// Not too short, so the timer wakes the process rarely, and not too long, so expired keys do not
// hold the map full.
const SWEEP_EVERY: Duration = Duration::from_secs(60);

/// The routes that share one per-IP budget.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Group {
    Registration,
    SignIn,
    Password,
}

impl Group {
    fn of(path: &str) -> Option<Self> {
        match path.strip_prefix(API_PREFIX)? {
            "/auth/sign-up/email" | "/auth/verify-email" => Some(Self::Registration),
            "/auth/sign-in/email" => Some(Self::SignIn),
            "/auth/request-password-reset" | "/auth/reset-password" | "/auth/change-password" => {
                Some(Self::Password)
            }
            _ => None,
        }
    }

    fn budget(self) -> Budget {
        match self {
            Self::Registration => Budget::new(REGISTRATION_PER_IP, REGISTRATION_WINDOW),
            Self::SignIn => Budget::new(SIGN_IN_PER_IP, SIGN_IN_WINDOW),
            Self::Password => Budget::new(PASSWORD_PER_IP, PASSWORD_WINDOW),
        }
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
            Self::Start => Budget::new(START_PER_EMAIL, START_WINDOW),
            Self::Reset => Budget::new(RESET_PER_EMAIL, RESET_WINDOW),
        }
    }
}

#[derive(Clone, Copy)]
struct Budget {
    limit: u32,
    window: Duration,
}

impl Budget {
    fn new(limit: u32, window: Duration) -> Self {
        Self { limit, window }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Client {
    Address(IpAddr),
    Overflow,
}

// The hash of the normalised address, so the map never holds an address.
type EmailKey = [u8; 32];

struct Window {
    ends: Instant,
    count: u32,
}

// A fixed window per key. A client can send up to twice the limit across the edge of a window,
// which the limits here allow for.
struct Table<K> {
    windows: HashMap<K, Window>,
}

impl<K: Eq + Hash> Table<K> {
    fn new() -> Self {
        Self {
            windows: HashMap::new(),
        }
    }

    // Counts one request, or answers how long until the window ends when the budget is spent. A
    // refused request is not counted. `None` means the key is new and the table is full.
    fn hit(&mut self, key: K, budget: Budget, now: Instant) -> Option<Result<(), Duration>> {
        let full = self.windows.len() >= MAX_KEYS;
        if full && !self.windows.contains_key(&key) {
            return None;
        }
        Some(self.count(key, budget, now))
    }

    fn count(&mut self, key: K, budget: Budget, now: Instant) -> Result<(), Duration> {
        let window = self.windows.entry(key).or_insert(Window {
            ends: now + budget.window,
            count: 0,
        });
        if window.ends <= now {
            *window = Window {
                ends: now + budget.window,
                count: 0,
            };
        }
        if window.count >= budget.limit {
            return Err(window.ends - now);
        }
        window.count += 1;
        Ok(())
    }

    fn sweep(&mut self, now: Instant) {
        self.windows.retain(|_, window| window.ends > now);
    }
}

struct Tables {
    clients: Table<(Group, Client)>,
    emails: Table<(EmailGroup, EmailKey)>,
}

/// Fixed-window counters for the sign-up, sign-in and password routes, kept in memory in one
/// process. The numbers are the constants above.
#[derive(Clone)]
pub(super) struct RateLimiter(Arc<Mutex<Tables>>);

impl RateLimiter {
    /// Starts the task that sweeps expired windows. It ends when the last clone of the limiter is
    /// dropped, which is when the server stops, so it needs a running tokio runtime.
    pub(super) fn new() -> Self {
        let limiter = Self(Arc::new(Mutex::new(Tables {
            clients: Table::new(),
            emails: Table::new(),
        })));
        tokio::spawn(sweep_forever(Arc::downgrade(&limiter.0)));
        limiter
    }

    fn lock(&self) -> MutexGuard<'_, Tables> {
        // The tables hold only counters, so a panic in another thread leaves nothing broken.
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn check_client(&self, group: Group, address: IpAddr, now: Instant) -> Result<(), Duration> {
        let budget = group.budget();
        let mut tables = self.lock();
        match tables
            .clients
            .hit((group, Client::Address(address)), budget, now)
        {
            Some(outcome) => outcome,
            None => {
                let overflow = Budget::new(budget.limit * OVERFLOW_CLIENTS, budget.window);
                // Not capped: there is one such key per group.
                tables
                    .clients
                    .count((group, Client::Overflow), overflow, now)
            }
        }
    }

    /// Whether this address may still cause a request of `group`, and counts the request when it
    /// may. The caller answers an address over its budget exactly as it answers one within it, so
    /// the budget tells nothing about which addresses have an account.
    pub(super) fn email_within_budget(&self, group: EmailGroup, email: &Email) -> bool {
        self.check_email(
            group,
            Sha256::digest(email.as_str().as_bytes()).into(),
            Instant::now(),
        )
    }

    // A full table lets a new address through: the budget of a mailbox is a courtesy to its owner,
    // and refusing would silently drop honest mail whenever an attacker fills the table. The
    // per-IP budget and the global mail budget still bound the mail.
    fn check_email(&self, group: EmailGroup, key: EmailKey, now: Instant) -> bool {
        self.lock()
            .emails
            .hit((group, key), group.budget(), now)
            .is_none_or(|outcome| outcome.is_ok())
    }

    fn sweep(&self, now: Instant) {
        let mut tables = self.lock();
        tables.clients.sweep(now);
        tables.emails.sweep(now);
    }
}

// Holds only a weak reference, so the task does not keep the limiter alive. The lock is taken and
// released inside `sweep`, never across the await.
async fn sweep_forever(tables: Weak<Mutex<Tables>>) {
    let mut tick = tokio::time::interval(SWEEP_EVERY);
    loop {
        tick.tick().await;
        let Some(tables) = tables.upgrade() else {
            return;
        };
        RateLimiter(tables).sweep(Instant::now());
    }
}

// Runs before the body is read, before the origin check and before any password is hashed, so a
// flood is counted and refused whatever it sends. A request to a route outside the groups passes.
pub(super) async fn limit_clients(
    State(limiter): State<RateLimiter>,
    request: Request,
    next: Next,
) -> Response {
    let group = request
        .extensions()
        .get::<MatchedPath>()
        .and_then(|path| Group::of(path.as_str()));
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

    fn limiter() -> RateLimiter {
        RateLimiter(Arc::new(Mutex::new(Tables {
            clients: Table::new(),
            emails: Table::new(),
        })))
    }

    fn ip(last: u32) -> IpAddr {
        IpAddr::from(last.to_be_bytes())
    }

    fn email_key(last: u32) -> EmailKey {
        let mut key = [0; 32];
        key[..4].copy_from_slice(&last.to_be_bytes());
        key
    }

    #[test]
    fn the_request_after_the_limit_is_refused_with_the_time_left() {
        let limiter = limiter();
        let start = Instant::now();
        for _ in 0..SIGN_IN_PER_IP {
            assert!(limiter.check_client(Group::SignIn, ip(1), start).is_ok());
        }
        let later = start + MINUTE;
        assert_eq!(
            limiter.check_client(Group::SignIn, ip(1), later),
            Err(SIGN_IN_WINDOW - MINUTE)
        );
    }

    #[test]
    fn a_refused_request_is_not_counted() {
        let limiter = limiter();
        let start = Instant::now();
        for _ in 0..PASSWORD_PER_IP {
            limiter.check_client(Group::Password, ip(1), start).unwrap();
        }
        for _ in 0..5 {
            assert!(limiter.check_client(Group::Password, ip(1), start).is_err());
        }
        let after = start + PASSWORD_WINDOW;
        assert!(limiter.check_client(Group::Password, ip(1), after).is_ok());
    }

    #[test]
    fn the_window_starts_again_when_it_ends() {
        let limiter = limiter();
        let start = Instant::now();
        for _ in 0..REGISTRATION_PER_IP {
            limiter
                .check_client(Group::Registration, ip(1), start)
                .unwrap();
        }
        let almost = start + REGISTRATION_WINDOW - Duration::from_secs(1);
        assert_eq!(
            limiter.check_client(Group::Registration, ip(1), almost),
            Err(Duration::from_secs(1))
        );
        let end = start + REGISTRATION_WINDOW;
        for _ in 0..REGISTRATION_PER_IP {
            assert!(
                limiter
                    .check_client(Group::Registration, ip(1), end)
                    .is_ok()
            );
        }
        assert!(
            limiter
                .check_client(Group::Registration, ip(1), end)
                .is_err()
        );
    }

    #[test]
    fn another_address_and_another_group_are_not_affected() {
        let limiter = limiter();
        let now = Instant::now();
        for _ in 0..PASSWORD_PER_IP {
            limiter.check_client(Group::Password, ip(1), now).unwrap();
        }
        assert!(limiter.check_client(Group::Password, ip(1), now).is_err());
        assert!(limiter.check_client(Group::Password, ip(2), now).is_ok());
        assert!(limiter.check_client(Group::SignIn, ip(1), now).is_ok());
    }

    #[test]
    fn the_client_table_never_passes_its_cap_and_clients_with_a_key_keep_it() {
        let limiter = limiter();
        let now = Instant::now();
        limiter.check_client(Group::SignIn, ip(0), now).unwrap();
        for last in 1..MAX_KEYS as u32 + 500 {
            let _ = limiter.check_client(Group::SignIn, ip(last), now);
        }
        // The cap, and one overflow bucket for the one group in use.
        assert_eq!(limiter.lock().clients.windows.len(), MAX_KEYS + 1);
        // The first client still has its own counter and its own full budget.
        for _ in 1..SIGN_IN_PER_IP {
            assert!(limiter.check_client(Group::SignIn, ip(0), now).is_ok());
        }
        assert!(limiter.check_client(Group::SignIn, ip(0), now).is_err());
    }

    #[test]
    fn clients_without_a_key_share_a_bucket_of_ten_budgets() {
        let limiter = limiter();
        let now = Instant::now();
        for last in 0..MAX_KEYS as u32 {
            limiter.check_client(Group::SignIn, ip(last), now).unwrap();
        }
        let newcomer =
            |last: u32| limiter.check_client(Group::SignIn, ip(MAX_KEYS as u32 + last), now);
        for last in 0..SIGN_IN_PER_IP * OVERFLOW_CLIENTS {
            assert!(newcomer(last).is_ok(), "{last}");
        }
        assert_eq!(newcomer(0), Err(SIGN_IN_WINDOW));
        // The overflow of one group does not touch another group, and a client with a key is
        // not counted in it.
        assert!(
            limiter
                .check_client(Group::Password, ip(MAX_KEYS as u32 + 1), now)
                .is_ok()
        );
        assert!(limiter.check_client(Group::SignIn, ip(1), now).is_ok());
    }

    #[test]
    fn a_sweep_frees_the_expired_keys_and_keeps_the_live_ones() {
        let limiter = limiter();
        let start = Instant::now();
        for last in 0..MAX_KEYS as u32 {
            limiter
                .check_client(Group::SignIn, ip(last), start)
                .unwrap();
        }
        limiter
            .check_client(Group::Registration, ip(0), start)
            .unwrap();
        limiter.check_email(EmailGroup::Reset, email_key(1), start);
        limiter.check_email(EmailGroup::Start, email_key(1), start);

        limiter.sweep(start + RESET_WINDOW);
        {
            let tables = limiter.lock();
            assert_eq!(tables.clients.windows.len(), 1);
            assert_eq!(tables.emails.windows.len(), 1);
        }
        assert!(
            limiter
                .check_client(Group::SignIn, ip(MAX_KEYS as u32), start + RESET_WINDOW)
                .is_ok()
        );
    }

    #[test]
    fn an_email_has_three_requests_per_window_and_then_nothing_more_is_counted() {
        let limiter = limiter();
        let start = Instant::now();
        for _ in 0..RESET_PER_EMAIL {
            assert!(limiter.check_email(EmailGroup::Reset, email_key(1), start));
        }
        assert!(!limiter.check_email(EmailGroup::Reset, email_key(1), start));
        assert!(limiter.check_email(EmailGroup::Reset, email_key(2), start));
        assert!(limiter.check_email(EmailGroup::Start, email_key(1), start));
        assert!(limiter.check_email(EmailGroup::Reset, email_key(1), start + RESET_WINDOW));
    }

    #[test]
    fn a_full_email_table_lets_a_new_address_through_and_never_grows() {
        let limiter = limiter();
        let now = Instant::now();
        for last in 0..MAX_KEYS as u32 + 100 {
            assert!(limiter.check_email(EmailGroup::Start, email_key(last), now));
        }
        assert_eq!(limiter.lock().emails.windows.len(), MAX_KEYS);
        // An address that has a key keeps its budget, and the loop above counted one request of it.
        for _ in 1..START_PER_EMAIL {
            assert!(limiter.check_email(EmailGroup::Start, email_key(0), now));
        }
        assert!(!limiter.check_email(EmailGroup::Start, email_key(0), now));
    }

    #[test]
    fn the_email_key_is_a_hash_and_two_spellings_of_one_address_share_it() {
        let limiter = limiter();
        let first = Email::parse(" Siti@WarungSiti.example ").unwrap();
        let second = Email::parse("siti@warungsiti.example").unwrap();
        for _ in 0..START_PER_EMAIL {
            assert!(limiter.email_within_budget(EmailGroup::Start, &first));
        }
        assert!(!limiter.email_within_budget(EmailGroup::Start, &second));
        let tables = limiter.lock();
        let (_, key) = tables.emails.windows.keys().next().unwrap();
        assert!(!key.windows(5).any(|part| part == b"siti@"));
    }

    #[test]
    fn only_the_six_auth_routes_are_in_a_group() {
        let routes = [
            ("/api/auth/sign-up/email", Some(Group::Registration)),
            ("/api/auth/verify-email", Some(Group::Registration)),
            ("/api/auth/sign-in/email", Some(Group::SignIn)),
            ("/api/auth/request-password-reset", Some(Group::Password)),
            ("/api/auth/reset-password", Some(Group::Password)),
            ("/api/auth/change-password", Some(Group::Password)),
            ("/api/auth/get-session", None),
            ("/api/auth/sign-out", None),
            ("/api/health/live", None),
            ("/auth/sign-in/email", None),
        ];
        for (path, group) in routes {
            assert_eq!(Group::of(path), group, "{path}");
        }
    }
}
