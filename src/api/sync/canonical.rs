// The hash that says whether an operation is the one the server already holds (`docs/contract/
// sync.md`, "pushOperations", Idempotency).
//
// The form is the server's own: a device never computes it. It must never change, because a change
// turns the replay of every stored operation into a clash (`E-200004`).

use serde_json::Value;
use sha2::{Digest, Sha256};

// The keys of an operation that are not payload.
const ENVELOPE: [&str; 6] = [
    "id",
    "createdEpoch",
    "sequence",
    "type",
    "version",
    "createdAt",
];

/// The SHA-256 of `{"payload":{..},"type":..,"version":..}` written with sorted keys and no
/// spaces, where `payload` holds every key of the operation outside the envelope whose value is
/// not null. It is built from the JSON as received, so a field the server does not know changes the
/// hash, and it needs no type to be known, so an operation of an unknown type has one too.
pub(super) fn payload_hash(operation: &Value) -> Vec<u8> {
    let payload = operation
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(key, value)| !ENVELOPE.contains(&key.as_str()) && !value.is_null());
    let mut text = String::from(r#"{"payload":"#);
    write_object(&mut text, payload);
    text.push_str(r#","type":"#);
    write(&mut text, operation.get("type").unwrap_or(&Value::Null));
    text.push_str(r#","version":"#);
    write(&mut text, operation.get("version").unwrap_or(&Value::Null));
    text.push('}');
    Sha256::digest(text.as_bytes()).to_vec()
}

// Keys in the order of their text. `preserve_order` is on, so the map keeps the order received and
// the sort is explicit.
fn write_object<'a>(text: &mut String, entries: impl Iterator<Item = (&'a String, &'a Value)>) {
    let mut entries: Vec<_> = entries.collect();
    entries.sort_by(|a, b| a.0.cmp(b.0));
    text.push('{');
    for (index, (key, value)) in entries.into_iter().enumerate() {
        if index > 0 {
            text.push(',');
        }
        // A string quotes and escapes as serde_json writes it.
        text.push_str(&Value::String(key.clone()).to_string());
        text.push(':');
        write(text, value);
    }
    text.push('}');
}

fn write(text: &mut String, value: &Value) {
    match value {
        Value::Object(map) => write_object(text, map.iter()),
        Value::Array(items) => {
            text.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    text.push(',');
                }
                write(text, item);
            }
            text.push(']');
        }
        scalar => text.push_str(&scalar.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn hash_of(text: &[u8]) -> Vec<u8> {
        Sha256::digest(text).to_vec()
    }

    fn report() -> Value {
        json!({
            "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f01",
            "createdEpoch": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d30",
            "sequence": 7,
            "type": "staff_lock.report",
            "version": 1,
            "createdAt": "2026-12-20T09:00:00.000Z",
            "staffLockReport": {
                "occurredAt": "2026-12-20T09:00:00.000Z",
                "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f02",
                "failedAttempts": 5,
                "event": "hard_lock",
                "staffId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f03"
            },
            "saleCreate": null
        })
    }

    #[test]
    fn the_form_is_fixed() {
        let expected = concat!(
            r#"{"payload":{"staffLockReport":{"event":"hard_lock","failedAttempts":5,"#,
            r#""id":"0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f02","occurredAt":"2026-12-20T09:00:00.000Z","#,
            r#""staffId":"0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f03"}},"#,
            r#""type":"staff_lock.report","version":1}"#
        );
        assert_eq!(payload_hash(&report()), hash_of(expected.as_bytes()));
    }

    #[test]
    fn the_order_of_the_keys_and_the_envelope_do_not_matter() {
        let reordered: Value = serde_json::from_str(
            r#"{"staffLockReport": {"staffId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f03",
                "event": "hard_lock", "failedAttempts": 5,
                "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f02",
                "occurredAt": "2026-12-20T09:00:00.000Z"},
                "version": 1, "type": "staff_lock.report", "sequence": 99, "id": "x",
                "createdEpoch": "y", "createdAt": "2020-01-01T00:00:00Z"}"#,
        )
        .unwrap();
        assert_eq!(payload_hash(&reordered), payload_hash(&report()));
    }

    #[test]
    fn a_field_the_server_does_not_know_changes_the_hash() {
        let mut extra = report();
        extra["staffLockReport"]["note"] = json!("x");
        assert_ne!(payload_hash(&extra), payload_hash(&report()));
        let mut other_field = report();
        other_field["saleCreate"] = json!({});
        assert_ne!(payload_hash(&other_field), payload_hash(&report()));
    }

    #[test]
    fn a_changed_value_type_or_version_changes_the_hash() {
        for (key, value) in [
            ("version", json!(2)),
            ("version", json!("1")),
            ("type", json!("sale.create")),
        ] {
            let mut changed = report();
            changed[key] = value;
            assert_ne!(payload_hash(&changed), payload_hash(&report()));
        }
        let mut changed = report();
        changed["staffLockReport"]["failedAttempts"] = json!(6);
        assert_ne!(payload_hash(&changed), payload_hash(&report()));
    }

    #[test]
    fn strings_are_escaped_and_an_operation_without_type_has_a_hash() {
        let operation = json!({"staffLockReport": {"a\"b": "line\nbreak\u{0}"}});
        let expected = concat!(
            r#"{"payload":{"staffLockReport":{"a\"b":"line\nbreak\u0000"}},"#,
            r#""type":null,"version":null}"#
        );
        assert_eq!(payload_hash(&operation), hash_of(expected.as_bytes()));
    }
}
