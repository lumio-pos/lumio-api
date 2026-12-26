// Places for work that is counted against a limit: all of the process, those of one tenant and those
// of one user. One user or one tenant cannot take every place, so the others keep some.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use sea_orm::prelude::Uuid;

/// The most places that are taken at once.
#[derive(Clone, Copy)]
pub(super) struct Limits {
    pub(super) process: usize,
    pub(super) tenant: usize,
    /// Of one user, which each caller names by an id of its own: the account or the sign-in.
    pub(super) user: usize,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Scope {
    Process,
    Tenant(Uuid),
    User(Uuid),
}

// Only scopes with a taken place have an entry, so the map cannot grow past them.
type Counts = Arc<Mutex<HashMap<Scope, usize>>>;

#[derive(Clone)]
pub(super) struct Places {
    limits: Limits,
    counts: Counts,
}

/// One place, given back when it is dropped.
pub(super) struct Place {
    counts: Counts,
    scopes: [Scope; 3],
}

impl Places {
    pub(super) fn new(limits: Limits) -> Self {
        Self {
            limits,
            counts: Counts::default(),
        }
    }

    /// A place for this user, or none when a limit is reached. A refusal counts nothing.
    pub(super) fn take(&self, tenant_id: Uuid, user_id: Uuid) -> Option<Place> {
        let limits = [
            (Scope::Process, self.limits.process),
            (Scope::Tenant(tenant_id), self.limits.tenant),
            (Scope::User(user_id), self.limits.user),
        ];
        let mut counts = lock(&self.counts);
        if limits
            .iter()
            .any(|(scope, limit)| counts.get(scope).is_some_and(|taken| taken >= limit))
        {
            return None;
        }
        for (scope, _) in limits {
            *counts.entry(scope).or_default() += 1;
        }
        Some(Place {
            counts: Arc::clone(&self.counts),
            scopes: limits.map(|(scope, _)| scope),
        })
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut counts = lock(&self.counts);
        for scope in self.scopes {
            if let Some(taken) = counts.get_mut(&scope) {
                *taken -= 1;
                if *taken == 0 {
                    counts.remove(&scope);
                }
            }
        }
    }
}

// The map holds only counters, so a panic in another thread leaves nothing broken.
fn lock(counts: &Counts) -> MutexGuard<'_, HashMap<Scope, usize>> {
    counts.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_limit_holds_and_a_dropped_place_is_free_again() {
        let places = Places::new(Limits {
            process: 4,
            tenant: 3,
            user: 2,
        });
        let take = |tenant, user| places.take(Uuid::from_u128(tenant), Uuid::from_u128(user));

        let _first = take(1, 11).unwrap();
        let second = take(1, 11).unwrap();
        assert!(take(1, 11).is_none(), "the user has two");
        let _of_colleague = take(1, 12).unwrap();
        assert!(take(1, 13).is_none(), "the tenant has three");
        let of_other_tenant = take(2, 21).unwrap();
        assert!(take(2, 21).is_none(), "the process has four");

        drop(of_other_tenant);
        drop(second);
        assert!(take(1, 11).is_some());
        // The process, the tenant and its two users.
        assert_eq!(lock(&places.counts).len(), 4);
    }
}
