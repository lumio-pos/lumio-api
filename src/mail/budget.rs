use std::{
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

use tokio::sync::Semaphore;

use crate::window::{Budget, FixedWindow};

// Assessment: well under Resend's 10 requests a second per team and under its plan quotas
// (https://resend.com/docs/api-reference/rate-limit, checked 19 December 2026), and far above what
// the sign-up and reset routes send once their per-IP and per-address limits hold.
const MAX_IN_FLIGHT: usize = 8;
// Three pools, so a flood of sign-ups for invented addresses or of invitations cannot stop the reset
// links of existing accounts. Each is an assessment under Resend's quotas.
const MAX_SIGN_UP_PER_HOUR: u32 = 150;
const MAX_ACCOUNT_PER_HOUR: u32 = 150;
// Invitations go to any address a manager types, so they get their own pool and cannot stop the
// reset links of existing accounts.
const MAX_INVITATION_PER_HOUR: u32 = 60;
const WINDOW: Duration = Duration::from_secs(60 * 60);

/// The hourly pool a message is counted in.
#[derive(Clone, Copy)]
pub(super) enum Pool {
    /// Codes for addresses that may not exist, so anyone can ask for them.
    SignUp,
    /// Mail for an existing account, which needs that account's own address.
    Account,
    /// Invitations, which a signed-in manager sends to any address.
    Invitation,
}

/// Whether a message may be sent. The first refusal of a window is told apart from the later ones,
/// so that a spent pool is reported once and not for every message it turns away.
pub(super) enum Admission {
    Sent,
    FirstRefusal,
    LaterRefusal,
}

struct PoolWindow {
    window: FixedWindow,
    refused: bool,
}

/// How many emails the API sends at once and per hour, across all clients and all kinds of
/// message. It sits in the mailer, so every message, present or future, goes through it.
pub(super) struct MailBudget {
    pub(super) in_flight: Arc<Semaphore>,
    budgets: [Budget; 3],
    windows: Mutex<[PoolWindow; 3]>,
}

impl MailBudget {
    pub(super) fn new(now: Instant) -> Self {
        Self::with_limits(
            MAX_IN_FLIGHT,
            MAX_SIGN_UP_PER_HOUR,
            MAX_ACCOUNT_PER_HOUR,
            MAX_INVITATION_PER_HOUR,
            now,
        )
    }

    pub(super) fn with_limits(
        max_in_flight: usize,
        sign_up_per_hour: u32,
        account_per_hour: u32,
        invitation_per_hour: u32,
        now: Instant,
    ) -> Self {
        // In the order of `Pool`, which indexes both arrays.
        let budgets = [
            Budget::new(sign_up_per_hour, WINDOW),
            Budget::new(account_per_hour, WINDOW),
            Budget::new(invitation_per_hour, WINDOW),
        ];
        Self {
            in_flight: Arc::new(Semaphore::new(max_in_flight)),
            budgets,
            windows: Mutex::new(budgets.map(|budget| PoolWindow {
                window: FixedWindow::new(budget, now),
                refused: false,
            })),
        }
    }

    /// Counts one send in its pool, or refuses it when the pool is spent. A send that is refused
    /// is not counted. The in-flight limit is not checked here: a send over it waits.
    pub(super) fn admit(&self, pool: Pool, now: Instant) -> Admission {
        // The windows hold only counters, so a panic in another thread leaves nothing broken.
        let mut windows = self.windows.lock().unwrap_or_else(PoisonError::into_inner);
        let slot = &mut windows[pool as usize];
        match slot.window.hit(self.budgets[pool as usize], now) {
            // A hit that counts after a refusal can only be the first of a new window.
            Ok(()) => {
                slot.refused = false;
                Admission::Sent
            }
            Err(_) if std::mem::replace(&mut slot.refused, true) => Admission::LaterRefusal,
            Err(_) => Admission::FirstRefusal,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sent(budget: &MailBudget, pool: Pool, now: Instant) -> bool {
        matches!(budget.admit(pool, now), Admission::Sent)
    }

    #[test]
    fn the_151st_send_of_a_pool_is_refused_and_the_next_window_starts_again() {
        let now = Instant::now();
        let budget = MailBudget::new(now);
        for _ in 0..MAX_SIGN_UP_PER_HOUR {
            assert!(sent(&budget, Pool::SignUp, now));
        }
        assert!(!sent(&budget, Pool::SignUp, now));
        assert!(!sent(
            &budget,
            Pool::SignUp,
            now + WINDOW - Duration::from_secs(1)
        ));
        assert!(sent(&budget, Pool::SignUp, now + WINDOW));
    }

    #[test]
    fn only_the_first_refusal_of_a_window_is_told_apart() {
        let now = Instant::now();
        let budget = MailBudget::with_limits(8, 1, 1, 1, now);
        for window_start in [now, now + WINDOW] {
            assert!(sent(&budget, Pool::SignUp, window_start));
            let refusals = [Pool::SignUp; 3].map(|pool| budget.admit(pool, window_start));
            assert!(matches!(
                refusals,
                [
                    Admission::FirstRefusal,
                    Admission::LaterRefusal,
                    Admission::LaterRefusal
                ]
            ));
        }
    }

    #[test]
    fn a_spent_sign_up_pool_leaves_the_account_pool() {
        let now = Instant::now();
        let budget = MailBudget::new(now);
        for _ in 0..MAX_SIGN_UP_PER_HOUR {
            assert!(sent(&budget, Pool::SignUp, now));
        }
        assert!(!sent(&budget, Pool::SignUp, now));
        for _ in 0..MAX_ACCOUNT_PER_HOUR {
            assert!(sent(&budget, Pool::Account, now));
        }
        assert!(!sent(&budget, Pool::Account, now));
    }

    #[test]
    fn a_spent_invitation_pool_leaves_the_account_pool() {
        let now = Instant::now();
        let budget = MailBudget::new(now);
        for _ in 0..MAX_INVITATION_PER_HOUR {
            assert!(sent(&budget, Pool::Invitation, now));
        }
        assert!(!sent(&budget, Pool::Invitation, now));
        for _ in 0..MAX_ACCOUNT_PER_HOUR {
            assert!(sent(&budget, Pool::Account, now));
        }
        assert!(!sent(&budget, Pool::Account, now));
    }

    #[tokio::test]
    async fn a_ninth_send_waits_for_a_slot_until_one_ends() {
        let budget = MailBudget::new(Instant::now());
        let mut held = Vec::new();
        for _ in 0..MAX_IN_FLIGHT {
            held.push(
                Arc::clone(&budget.in_flight)
                    .acquire_owned()
                    .await
                    .expect("the semaphore is open"),
            );
        }
        assert_eq!(budget.in_flight.available_permits(), 0);
        let ninth = tokio::spawn(Arc::clone(&budget.in_flight).acquire_owned());
        tokio::task::yield_now().await;
        assert!(!ninth.is_finished());
        held.pop();
        assert!(ninth.await.unwrap().is_ok());
    }
}
