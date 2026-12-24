// The open owner dashboard streams that are counted against a limit: all of the process, those of
// one tenant and those of one sign-in of the owner app. One sign-in or one tenant cannot take every
// place, so the streams of the other tenants stay open to them.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use sea_orm::prelude::Uuid;

/// Streams open at once. One is a task, a small buffer and a socket, so 50 fit in the memory
/// budget of the VM (`docs/stack.md`, "Memory budget on the VM", capped SSE streams). A starting
/// value to measure on the VM.
const MAX_STREAMS: usize = 50;
/// The owners and managers of one business with the app open at once (assessment).
const MAX_PER_TENANT: usize = 10;
/// The app holds one stream. The others cover a phone that changes its network a few times before
/// the server has seen that the old connections are gone (assessment).
const MAX_PER_SESSION: usize = 5;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Scope {
    Process,
    Tenant(Uuid),
    Session(Uuid),
}

// Only scopes with an open stream have an entry, so the map cannot grow past them.
type Counts = Arc<Mutex<HashMap<Scope, usize>>>;

#[derive(Clone, Default)]
pub(super) struct Places(Counts);

/// The place of one stream, given back when it is dropped.
pub(super) struct Place {
    counts: Counts,
    scopes: [Scope; 3],
}

impl Places {
    /// A place for a stream of this sign-in, or none when a limit is reached. A refusal counts
    /// nothing.
    pub(super) fn take(&self, tenant_id: Uuid, family_id: Uuid) -> Option<Place> {
        let limits = [
            (Scope::Process, MAX_STREAMS),
            (Scope::Tenant(tenant_id), MAX_PER_TENANT),
            (Scope::Session(family_id), MAX_PER_SESSION),
        ];
        let mut counts = lock(&self.0);
        if limits
            .iter()
            .any(|(scope, limit)| counts.get(scope).is_some_and(|open| open >= limit))
        {
            return None;
        }
        for (scope, _) in limits {
            *counts.entry(scope).or_default() += 1;
        }
        Some(Place {
            counts: Arc::clone(&self.0),
            scopes: limits.map(|(scope, _)| scope),
        })
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut counts = lock(&self.counts);
        for scope in self.scopes {
            if let Some(open) = counts.get_mut(&scope) {
                *open -= 1;
                if *open == 0 {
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
