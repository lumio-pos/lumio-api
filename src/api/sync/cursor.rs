// The cursor of `pullChanges`, which a client keeps and sends back unchanged.
//
// `v7.<fingerprint>.<epoch>.c.<version>` says the device holds every change up to a version.
// `v7.<fingerprint>.<epoch>.s.<snapshot version>.<entity>.<id>` says a full download that was fixed
// at the snapshot version has sent every record up to the one named, in the order of `ALL`.
//
// A cursor that does not parse, that names another epoch or fingerprint, or whose version the
// server does not hold gets a full download, so the client never has to tell these cases apart.
//
// The log only holds what a writer stamped. A change that no writer stamps would never reach a
// device with a live cursor: the permissions of the Owner role grow with the code, and a pulled
// body that gains a field grows for every record at once. The fingerprint of the permission names
// covers the first. For the second, bump by hand in the commit that adds the field, so every cursor
// of the older shape downloads everything again: the number of the app when the bodies of one app
// alone gain it, else the prefix. One bump covers every field added before the next release, because
// only a deployed binary hands out a cursor.

use sea_orm::prelude::Uuid;
use sha2::{Digest, Sha256};

use super::{change::SyncEntityType, pull::ClientApp};
use crate::{api::fields::uuid, permission};

const PREFIX: &str = "v7";
// The shape of the bodies that only the desktop pulls. Android has no such number, so the cursors it
// holds stay as they are.
const DESKTOP_SHAPE: &str = "cashier-desktop.1";

/// Where a pull continues from.
pub(super) enum Cursor {
    /// A full download from its first record, taken for a null cursor and for any cursor refused.
    Start,
    /// Every change after this version.
    Changes { after: i64 },
    /// A full download fixed at version `at`, after the record `last`.
    Snapshot {
        at: i64,
        last: (SyncEntityType, Uuid),
    },
}

// Four bytes keep the text short, and the check is against a mistake, not an attacker.
fn fingerprint(app: ClientApp) -> String {
    let mut hasher = Sha256::new();
    for name in permission::all_names() {
        hasher.update(name.as_bytes());
        hasher.update([0]);
    }
    if matches!(app, ClientApp::CashierDesktop) {
        hasher.update(DESKTOP_SHAPE);
    }
    hasher.finalize()[..4]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub(super) fn changes(app: ClientApp, epoch: Uuid, version: i64) -> String {
    format!("{PREFIX}.{}.{epoch}.c.{version}", fingerprint(app))
}

pub(super) fn snapshot(
    app: ClientApp,
    epoch: Uuid,
    at: i64,
    entity: SyncEntityType,
    id: Uuid,
) -> String {
    format!(
        "{PREFIX}.{}.{epoch}.s.{at}.{}.{id}",
        fingerprint(app),
        entity.name()
    )
}

// Digits only: `i64::from_str` also takes a sign.
fn version(text: &str) -> Option<i64> {
    text.bytes()
        .all(|byte| byte.is_ascii_digit())
        .then(|| text.parse().ok())
        .flatten()
}

pub(super) fn parse(text: Option<&str>, app: ClientApp, epoch: Uuid) -> Cursor {
    text.and_then(|text| try_parse(text, app, epoch))
        .unwrap_or(Cursor::Start)
}

fn try_parse(text: &str, app: ClientApp, epoch: Uuid) -> Option<Cursor> {
    let parts: Vec<&str> = text.split('.').collect();
    let [prefix, print, device_epoch, kind, rest @ ..] = parts.as_slice() else {
        return None;
    };
    if *prefix != PREFIX || *print != fingerprint(app) || *device_epoch != epoch.to_string() {
        return None;
    }
    match (*kind, rest) {
        ("c", [after]) => Some(Cursor::Changes {
            after: version(after)?,
        }),
        ("s", [at, entity, id]) => Some(Cursor::Snapshot {
            at: version(at)?,
            last: (SyncEntityType::from_name(entity)?, uuid(id)?),
        }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const APP: ClientApp = ClientApp::CashierAndroid;

    fn epoch() -> Uuid {
        Uuid::from_u128(7)
    }

    #[test]
    fn a_changes_cursor_round_trips() {
        let text = changes(APP, epoch(), 42);
        assert!(matches!(
            parse(Some(&text), APP, epoch()),
            Cursor::Changes { after: 42 }
        ));
    }

    #[test]
    fn a_snapshot_cursor_round_trips() {
        let id = Uuid::from_u128(9);
        let text = snapshot(APP, epoch(), 5, SyncEntityType::StaffProfile, id);
        match parse(Some(&text), APP, epoch()) {
            Cursor::Snapshot { at, last } => {
                assert_eq!(at, 5);
                assert!(last == (SyncEntityType::StaffProfile, id));
            }
            _ => panic!("not a snapshot cursor"),
        }
    }

    #[test]
    fn a_cursor_that_is_not_for_this_device_starts_a_download() {
        let good = changes(APP, epoch(), 1);
        let other_epoch = changes(APP, Uuid::from_u128(8), 1);
        let other_print = good.replacen(&fingerprint(APP), "00000000", 1);
        let older_prefix = good.replacen(PREFIX, "v4", 1);
        for text in [
            None,
            Some(""),
            Some("garbage"),
            Some(other_epoch.as_str()),
            Some(other_print.as_str()),
            Some(older_prefix.as_str()),
            Some(PREFIX),
        ] {
            assert!(
                matches!(parse(text, APP, epoch()), Cursor::Start),
                "{text:?}"
            );
        }
    }

    #[test]
    fn a_version_is_digits_only() {
        for tail in [
            "c.-1",
            "c.+1",
            "c.1.2",
            "c.",
            "c.99999999999999999999",
            "x.1",
        ] {
            let text = format!("{PREFIX}.{}.{}.{tail}", fingerprint(APP), epoch());
            assert!(
                matches!(parse(Some(&text), APP, epoch()), Cursor::Start),
                "{tail}"
            );
        }
    }

    #[test]
    fn a_snapshot_cursor_needs_a_known_entity_and_a_uuid() {
        for tail in [
            "s.1.unknown.00000000-0000-0000-0000-000000000009",
            "s.1.role.not-a-uuid",
            "s.1.role",
        ] {
            let text = format!("{PREFIX}.{}.{}.{tail}", fingerprint(APP), epoch());
            assert!(
                matches!(parse(Some(&text), APP, epoch()), Cursor::Start),
                "{tail}"
            );
        }
    }

    // The fingerprint of the rule before each app had its own: the permission names alone.
    #[test]
    fn a_cursor_of_android_from_the_old_rule_still_holds() {
        let mut hasher = Sha256::new();
        for name in permission::all_names() {
            hasher.update(name.as_bytes());
            hasher.update([0]);
        }
        let old: String = hasher.finalize()[..4]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let text = format!("v7.{old}.{}.c.42", epoch());
        assert!(matches!(
            parse(Some(&text), ClientApp::CashierAndroid, epoch()),
            Cursor::Changes { after: 42 }
        ));
        assert!(matches!(
            parse(Some(&text), ClientApp::CashierDesktop, epoch()),
            Cursor::Start
        ));
    }
}
