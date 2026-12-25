use std::time::{Duration, Instant};

/// How many requests or sends one window allows.
#[derive(Clone, Copy)]
pub(crate) struct Budget {
    pub(crate) limit: u32,
    pub(crate) window: Duration,
}

impl Budget {
    pub(crate) const fn new(limit: u32, window: Duration) -> Self {
        Self { limit, window }
    }
}

// A fixed window: up to twice the limit can pass across its edge, which the limits that use it
// allow for.
pub(crate) struct FixedWindow {
    ends: Instant,
    count: u32,
}

impl FixedWindow {
    pub(crate) fn new(budget: Budget, now: Instant) -> Self {
        Self {
            ends: now + budget.window,
            count: 0,
        }
    }

    pub(crate) fn ends(&self) -> Instant {
        self.ends
    }

    /// Counts one hit, or answers how long until the window ends when the budget is spent. A
    /// refused hit is not counted.
    pub(crate) fn hit(&mut self, budget: Budget, now: Instant) -> Result<(), Duration> {
        if self.ends <= now {
            *self = Self::new(budget, now);
        }
        if self.count >= budget.limit {
            return Err(self.ends - now);
        }
        self.count += 1;
        Ok(())
    }

    /// Takes one counted hit back.
    pub(crate) fn give_back(&mut self) {
        self.count = self.count.saturating_sub(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINUTE: Duration = Duration::from_secs(60);
    const BUDGET: Budget = Budget::new(3, Duration::from_secs(600));

    #[test]
    fn the_hit_after_the_limit_is_refused_with_the_time_left() {
        let start = Instant::now();
        let mut window = FixedWindow::new(BUDGET, start);
        for _ in 0..BUDGET.limit {
            assert!(window.hit(BUDGET, start).is_ok());
        }
        assert_eq!(
            window.hit(BUDGET, start + MINUTE),
            Err(BUDGET.window - MINUTE)
        );
    }

    #[test]
    fn a_refused_hit_is_not_counted() {
        let start = Instant::now();
        let mut window = FixedWindow::new(BUDGET, start);
        for _ in 0..BUDGET.limit {
            window.hit(BUDGET, start).unwrap();
        }
        for _ in 0..5 {
            assert!(window.hit(BUDGET, start).is_err());
        }
        let after = start + BUDGET.window;
        for _ in 0..BUDGET.limit {
            assert!(window.hit(BUDGET, after).is_ok());
        }
        assert!(window.hit(BUDGET, after).is_err());
    }

    #[test]
    fn the_window_starts_again_when_it_ends() {
        let start = Instant::now();
        let mut window = FixedWindow::new(BUDGET, start);
        for _ in 0..BUDGET.limit {
            window.hit(BUDGET, start).unwrap();
        }
        let almost = start + BUDGET.window - Duration::from_secs(1);
        assert_eq!(window.hit(BUDGET, almost), Err(Duration::from_secs(1)));
        assert!(window.hit(BUDGET, start + BUDGET.window).is_ok());
    }
}
