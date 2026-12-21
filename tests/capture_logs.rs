// The log capture and the whole-token match that the log tests rely on. Only one test here
// captures logs: a second capture in the binary would rebuild the callsite interest and hide the
// failure that the first one guards against.

use common::{capture_logs, holds_token};

mod common;

fn warn_from_a_shared_callsite() {
    tracing::warn!("a shared callsite");
}

// Another test thread reaching a callsite first must not hide its events from this capture.
#[test]
fn a_callsite_first_reached_on_another_thread_is_still_captured() {
    let (logs, guard) = capture_logs();
    std::thread::spawn(warn_from_a_shared_callsite)
        .join()
        .unwrap();
    assert!(logs.text().is_empty(), "{}", logs.text());

    warn_from_a_shared_callsite();

    assert!(logs.text().contains("a shared callsite"), "{}", logs.text());

    drop(guard);
    let before = logs.text();
    warn_from_a_shared_callsite();
    assert_eq!(logs.text(), before, "the capture outlived its guard");
}

#[test]
fn a_secret_as_a_json_value_or_a_debug_field_is_held() {
    assert!(holds_token(r#"{"pin":"482916"}"#, "482916"));
    assert!(holds_token(r#"{"staffPin":482916}"#, "482916"));
    assert!(holds_token("pin: 482916, id: 3", "482916"));
    assert!(holds_token("482916", "482916"));
}

#[test]
fn digits_inside_a_longer_number_or_a_float_are_not_held() {
    assert!(!holds_token("2026-12-21T10:00:00.482916Z", "482916"));
    assert!(!holds_token(r#""elapsed_secs":0.000482916"#, "482916"));
    assert!(!holds_token(r#""elapsed_secs":482916.5"#, "482916"));
    assert!(!holds_token(r#""id":1482916"#, "482916"));
    assert!(!holds_token(r#""id":4829161"#, "482916"));
    assert!(!holds_token("id482916", "482916"));
}

#[test]
fn a_later_whole_match_is_found_after_an_embedded_one() {
    assert!(holds_token(
        r#""elapsed_secs":0.000482916,"pin":482916"#,
        "482916"
    ));
}
