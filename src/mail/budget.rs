use std::{
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

use tokio::sync::{OwnedSemaphorePermit, Semaphore};

// Assessment: well under Resend's 10 requests a second per team and under its plan quotas
// (https://resend.com/docs/api-reference/rate-limit, checked 19 December 2026), and far above what
// the sign-up and reset routes send once their per-IP and per-address limits hold.
const MAX_IN_FLIGHT: usize = 8;
const MAX_PER_HOUR: u32 = 300;
const WINDOW: Duration = Duration::from_secs(60 * 60);

/// How many emails the API sends at once and per hour, across all clients and all kinds of
/// message. It sits in the mailer, so every message, present or future, goes through it.
pub(super) struct MailBudget {
    in_flight: Arc<Semaphore>,
    max_per_hour: u32,
    hour: Mutex<Hour>,
}

// A fixed window: up to twice the limit can go out across its edge.
struct Hour {
    ends: Instant,
    sent: u32,
}

impl MailBudget {
    pub(super) fn new(now: Instant) -> Self {
        Self::with_limits(MAX_IN_FLIGHT, MAX_PER_HOUR, now)
    }

    pub(super) fn with_limits(max_in_flight: usize, max_per_hour: u32, now: Instant) -> Self {
        Self {
            in_flight: Arc::new(Semaphore::new(max_in_flight)),
            max_per_hour,
            hour: Mutex::new(Hour {
                ends: now + WINDOW,
                sent: 0,
            }),
        }
    }

    /// Counts one send and returns the permit to hold until it ends, or `None` when it would pass
    /// either limit. A send that is refused is not counted.
    pub(super) fn admit(&self, now: Instant) -> Option<OwnedSemaphorePermit> {
        let permit = Arc::clone(&self.in_flight).try_acquire_owned().ok()?;
        // The counter holds only a number, so a panic in another thread leaves nothing broken.
        let mut hour = self.hour.lock().unwrap_or_else(PoisonError::into_inner);
        if hour.ends <= now {
            *hour = Hour {
                ends: now + WINDOW,
                sent: 0,
            };
        }
        if hour.sent >= self.max_per_hour {
            return None;
        }
        hour.sent += 1;
        Some(permit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ninth_send_in_flight_is_refused_until_one_ends() {
        let now = Instant::now();
        let budget = MailBudget::new(now);
        let mut held: Vec<_> = (0..MAX_IN_FLIGHT)
            .map(|_| budget.admit(now).expect("within the limit"))
            .collect();
        assert!(budget.admit(now).is_none());
        held.pop();
        assert!(budget.admit(now).is_some());
    }

    #[test]
    fn the_301st_send_in_a_window_is_refused_and_the_next_window_starts_again() {
        let now = Instant::now();
        let budget = MailBudget::new(now);
        for _ in 0..MAX_PER_HOUR {
            assert!(budget.admit(now).is_some());
        }
        assert!(budget.admit(now).is_none());
        assert!(
            budget
                .admit(now + WINDOW - Duration::from_secs(1))
                .is_none()
        );
        assert!(budget.admit(now + WINDOW).is_some());
    }

    #[test]
    fn a_send_over_the_hourly_limit_does_not_keep_its_permit() {
        let now = Instant::now();
        let budget = MailBudget::with_limits(1, 1, now);
        drop(budget.admit(now));
        assert!(budget.admit(now).is_none());
        assert_eq!(budget.in_flight.available_permits(), 1);
    }
}
