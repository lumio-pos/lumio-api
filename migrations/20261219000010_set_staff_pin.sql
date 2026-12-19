alter table staff
    -- PBKDF2 verifier of the PIN, in the layout of docs/contract/staff.md, "The PIN verifier". A till
    -- pulls it to check PINs offline. No route returns it.
    add column pin_verifier text,
    add column pin_set_at timestamptz,
    -- The lock the server holds. A timed lock lives on the till only.
    add column lock_state text not null default 'none',
    add column locked_at timestamptz,
    add constraint staff_pin_check check ((pin_verifier is null) = (pin_set_at is null)),
    add constraint staff_lock_state_check check (lock_state in ('none', 'hard')),
    add constraint staff_locked_at_check check ((lock_state = 'hard') = (locked_at is not null));

-- A PIN is set by a route, and a hard lock is set and released by routes that come later, so the app
-- may write all four columns.
grant update (pin_verifier, pin_set_at, lock_state, locked_at) on staff to lumio_app;
