use axum::http::StatusCode;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use sha2::Sha256;

mod common;
use common::{
    EMAIL, PIN_ITERATIONS, Reply, SignedIn, assert_error,
    fixture::{Fixture, created, id, ok},
};

const MANAGER_EMAIL: &str = "dewi@warungsiti.example";
const CASHIER_EMAIL: &str = "agus@warungsiti.example";
const STAFF: &str = "/api/staff";
const PIN: &str = "482916";

fn staff_path(number: u32) -> String {
    format!("{STAFF}/{}", id(number))
}

fn pin_path(number: u32) -> String {
    format!("{}/pin", staff_path(number))
}

fn too_easy(reply: &Reply) {
    assert_error(reply, StatusCode::BAD_REQUEST, "E-160003", "pin");
}

fn not_six_digits(reply: &Reply) {
    assert_error(reply, StatusCode::BAD_REQUEST, "E-160002", "pin");
}

fn not_found(reply: &Reply) {
    assert_error(reply, StatusCode::NOT_FOUND, "E-160001", "_root");
}

// The salt and the key of a verifier, after the checks that its layout holds.
fn parts(verifier: &str, iterations: u32) -> (Vec<u8>, String) {
    let parts: Vec<&str> = verifier.split('$').collect();
    assert_eq!(parts.len(), 4, "{verifier}");
    assert_eq!(parts[0], "pbkdf2-sha256");
    assert_eq!(parts[1], iterations.to_string());
    assert_eq!(parts[2].len(), 24, "{verifier}");
    assert_eq!(parts[3].len(), 44, "{verifier}");
    (STANDARD.decode(parts[2]).unwrap(), parts[3].to_owned())
}

// The key that PBKDF2-HMAC-SHA256 gives for the PIN, computed here with the crates of the service.
fn key_of(pin: &str, salt: &[u8], iterations: u32) -> String {
    let mut key = [0; 32];
    pbkdf2::pbkdf2_hmac::<Sha256>(pin.as_bytes(), salt, iterations, &mut key);
    STANDARD.encode(key)
}

impl Fixture {
    // Creates a profile and checks that it answered 201.
    async fn add_profile(&self, who: &SignedIn, number: u32, role: &str, outlets: &[u32]) {
        let outlet_ids: Vec<String> = outlets.iter().map(|outlet| id(*outlet)).collect();
        created(
            &self
                .post(
                    STAFF,
                    who,
                    &json!({
                        "id": id(number),
                        "name": format!("Profile {number}"),
                        "roleId": role,
                        "hasAllOutlets": outlets.is_empty(),
                        "outletIds": outlet_ids,
                    }),
                )
                .await,
        );
    }

    async fn set_pin(&self, who: &SignedIn, number: u32, pin: &str) -> Reply {
        self.put(&pin_path(number), who, &json!({"pin": pin})).await
    }

    async fn verifier_of(&mut self, number: u32) -> Option<String> {
        self.scalar(&format!(
            "select pin_verifier from staff where id = '{}'",
            id(number)
        ))
        .await
    }

    // The lock state of the row, and whether `locked_at` is set.
    async fn lock_of(&mut self, number: u32) -> (String, bool) {
        sqlx::query_as("select lock_state, locked_at is not null from staff where id::text = $1")
            .bind(id(number))
            .fetch_one(&mut self.superuser)
            .await
            .unwrap()
    }

    async fn is_pin_set(&mut self, number: u32) -> bool {
        self.scalar(&format!(
            "select pin_set_at is not null from staff where id = '{}'",
            id(number)
        ))
        .await
    }
}

#[tokio::test]
async fn an_easy_or_malformed_pin_is_refused_on_pin_and_writes_nothing() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let cashier = f.role_id("Cashier").await;
    f.add_profile(&owner, 1, &cashier, &[]).await;

    let first = f.set_pin(&owner, 1, "000000").await;
    too_easy(&first);
    for easy in [
        "000000", "111111", "123456", "654321", "024680", "098765", "901234", "121212", "123123",
        "112233", "123321", "135790", "147258", "159357", "258369",
    ] {
        let reply = f.set_pin(&owner, 1, easy).await;
        too_easy(&reply);
        // No rule is named, so the answers of two easy PINs are the same.
        assert_eq!(reply.body, first.body, "{easy}");
    }
    let first_malformed = f.set_pin(&owner, 1, "").await;
    not_six_digits(&first_malformed);
    for malformed in ["12345", "1234567", "12345a", " 48291", "-48291", "48291 "] {
        let reply = f.set_pin(&owner, 1, malformed).await;
        not_six_digits(&reply);
        assert_eq!(reply.body, first_malformed.body, "{malformed:?}");
    }
    // A body that is not a PIN string is the shared body error, and it does not echo the value.
    for body in [
        json!({"pin": 482916}),
        json!({"pin": null}),
        json!({}),
        json!([]),
    ] {
        let reply = f.put(&pin_path(1), &owner, &body).await;
        assert_error(&reply, StatusCode::BAD_REQUEST, "E-100005", "_root");
        assert!(!reply.body.to_string().contains("482916"), "{}", reply.body);
    }

    assert_eq!(f.verifier_of(1).await, None);
    assert!(!f.is_pin_set(1).await);
    assert_eq!(f.audit_entries("staff.pin_set").await, 0);

    // A PIN that is nearly easy passes.
    for nearly in ["123457", "121213", "123124", PIN] {
        ok(&f.set_pin(&owner, 1, nearly).await);
    }
}

#[tokio::test]
async fn a_pin_is_stored_as_a_salted_verifier_of_the_configured_count() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let cashier = f.role_id("Cashier").await;
    f.add_profile(&owner, 1, &cashier, &[]).await;
    let before = ok(&f.get(&staff_path(1), &owner).await).clone();
    assert_eq!(before["isPinSet"], false);
    assert_eq!(before["lockState"], "none");

    assert_eq!(ok(&f.set_pin(&owner, 1, PIN).await), &Value::Null);
    let first = f.verifier_of(1).await.unwrap();
    let (salt, key) = parts(&first, PIN_ITERATIONS);
    assert_eq!(key, key_of(PIN, &salt, PIN_ITERATIONS));
    assert!(f.is_pin_set(1).await);
    // A PIN that is not the stored one gives another key, so the check above tests the PIN.
    assert_ne!(key, key_of("482917", &salt, PIN_ITERATIONS));

    // The same PIN again gets a new salt, so a new verifier.
    ok(&f.set_pin(&owner, 1, PIN).await);
    let second = f.verifier_of(1).await.unwrap();
    let (second_salt, second_key) = parts(&second, PIN_ITERATIONS);
    assert_ne!(second_salt, salt);
    assert_ne!(second_key, key);
    assert_eq!(second_key, key_of(PIN, &second_salt, PIN_ITERATIONS));

    // The profile shows that it has a PIN and nothing of it.
    let after = f.get(&staff_path(1), &owner).await;
    assert_eq!(ok(&after)["isPinSet"], true);
    assert_eq!(ok(&after)["lockState"], "none");
    let list = f.get(STAFF, &owner).await;
    for reply in [&after, &list] {
        let text = reply.body.to_string();
        assert!(!text.contains("pbkdf2") && !text.contains(PIN), "{text}");
    }
    assert_eq!(f.audit_entries("staff.pin_set").await, 2);
}

#[tokio::test]
async fn setting_a_pin_releases_a_hard_lock_and_is_audited_without_the_pin() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let cashier = f.role_id("Cashier").await;
    f.add_profile(&owner, 1, &cashier, &[]).await;
    f.add_profile(&owner, 2, &cashier, &[]).await;
    f.run(&format!(
        "update staff set lock_state = 'hard', locked_at = now() where id in ('{}', '{}')",
        id(1),
        id(2)
    ))
    .await;
    assert_eq!(
        ok(&f.get(&staff_path(1), &owner).await)["lockState"],
        "hard"
    );
    assert_eq!(f.lock_of(1).await, ("hard".to_owned(), true));

    ok(&f.set_pin(&owner, 1, PIN).await);
    assert_eq!(
        ok(&f.get(&staff_path(1), &owner).await)["lockState"],
        "none"
    );
    assert_eq!(f.lock_of(1).await, ("none".to_owned(), false));
    assert_eq!(f.lock_of(2).await, ("hard".to_owned(), true));
    assert_eq!(f.audit_entries("staff.pin_set").await, 1);
    assert_eq!(
        f.audit_values("staff.pin_set").await,
        (
            Some(json!({"isPinSet": false, "lockState": "hard"})),
            Some(json!({"isPinSet": true, "lockState": "none"}))
        )
    );

    // A replacement of a PIN records that the profile had one.
    ok(&f.set_pin(&owner, 1, "739104").await);
    assert_eq!(
        f.audit_values("staff.pin_set").await,
        (
            Some(json!({"isPinSet": true, "lockState": "none"})),
            Some(json!({"isPinSet": true, "lockState": "none"}))
        )
    );

    let verifier = f.verifier_of(1).await.unwrap();
    let entries: Vec<String> = sqlx::query_scalar(
        "select coalesce(before::text, '') || coalesce(after::text, '') from audit_event",
    )
    .fetch_all(&mut f.superuser)
    .await
    .unwrap();
    for text in entries {
        for secret in [PIN, "739104", verifier.as_str(), "pbkdf2"] {
            assert!(!text.contains(secret), "{text}");
        }
    }
}

#[tokio::test]
async fn a_deactivated_profile_gets_a_pin_and_stays_deactivated() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let cashier = f.role_id("Cashier").await;
    f.add_profile(&owner, 1, &cashier, &[]).await;
    ok(&f
        .post(&format!("{}/deactivate", staff_path(1)), &owner, &json!({}))
        .await);

    ok(&f.set_pin(&owner, 1, PIN).await);
    let profile = f.get(&staff_path(1), &owner).await;
    assert_eq!(ok(&profile)["isPinSet"], true);
    assert_eq!(ok(&profile)["isActive"], false);
}

#[tokio::test]
async fn a_manager_sets_pins_only_inside_their_outlets_and_rights() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 901, "Kedai 1").await;
    f.add_outlet(&owner, 902, "Kedai 2").await;
    let cashier = f.role_id("Cashier").await;
    let owner_role = f.role_id("Owner").await;
    let manager = f
        .add_staff(MANAGER_EMAIL, "Manager", &[id(901).as_str()])
        .await;
    f.add_profile(&owner, 1, &cashier, &[901]).await;
    f.add_profile(&owner, 2, &cashier, &[902]).await;
    f.add_profile(&owner, 3, &cashier, &[]).await;
    f.add_profile(&owner, 4, &owner_role, &[901]).await;
    let audit_before = f.count("audit_event").await;

    // A profile in no outlet of the manager, or in all outlets, is not found.
    not_found(&f.set_pin(&manager, 2, PIN).await);
    not_found(&f.set_pin(&manager, 3, PIN).await);
    not_found(&f.set_pin(&owner, 99, PIN).await);
    // A profile whose role holds a permission the manager lacks.
    assert_error(
        &f.set_pin(&manager, 4, PIN).await,
        StatusCode::FORBIDDEN,
        "E-130005",
        "_root",
    );
    for number in [2, 3, 4] {
        assert_eq!(f.verifier_of(number).await, None);
    }
    assert_eq!(f.count("audit_event").await, audit_before);

    ok(&f.set_pin(&manager, 1, PIN).await);
    assert!(f.is_pin_set(1).await);
    // The owner holds every permission, so the owner sets the PIN of an owner and of a profile in
    // all outlets.
    ok(&f.set_pin(&owner, 4, PIN).await);
    ok(&f.set_pin(&owner, 3, PIN).await);
    assert_eq!(f.audit_entries("staff.pin_set").await, 3);
}

#[tokio::test]
async fn a_read_only_tenant_cannot_set_a_pin() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let cashier = f.role_id("Cashier").await;
    f.add_profile(&owner, 1, &cashier, &[]).await;
    f.run("update subscription set trial_ends_at = now() - interval '8 days'")
        .await;
    let audit_before = f.count("audit_event").await;

    assert_error(
        &f.set_pin(&owner, 1, PIN).await,
        StatusCode::FORBIDDEN,
        "E-100010",
        "_root",
    );
    assert_eq!(f.verifier_of(1).await, None);
    assert_eq!(f.count("audit_event").await, audit_before);
}

#[tokio::test]
async fn a_profile_that_had_a_pin_cannot_be_deleted() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let cashier = f.role_id("Cashier").await;
    f.add_profile(&owner, 1, &cashier, &[]).await;
    f.add_profile(&owner, 2, &cashier, &[]).await;
    ok(&f.set_pin(&owner, 1, PIN).await);

    assert_error(
        &f.delete(&staff_path(1), &owner).await,
        StatusCode::CONFLICT,
        "E-160004",
        "_root",
    );
    assert_eq!(ok(&f.get(&staff_path(1), &owner).await)["isPinSet"], true);
    assert_eq!(f.audit_entries("staff.delete").await, 0);
    // The profile that never had one goes.
    assert_eq!(ok(&f.delete(&staff_path(2), &owner).await), &Value::Null);
}

#[tokio::test]
async fn the_route_checks_the_permission_before_the_body_and_the_path() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let cashier_role = f.role_id("Cashier").await;
    let cashier = f.add_staff(CASHIER_EMAIL, "Cashier", &[]).await;
    f.add_profile(&owner, 1, &cashier_role, &[]).await;

    // Without `staff.manage` a bad PIN is not even read, so the caller learns nothing and makes the
    // service hash nothing.
    for pin in ["12345", "123456", PIN] {
        assert_error(
            &f.set_pin(&cashier, 1, pin).await,
            StatusCode::FORBIDDEN,
            "E-110011",
            "_root",
        );
    }
    assert_error(
        &f.put(&pin_path(1), &cashier, &json!({"pin": 482916})).await,
        StatusCode::FORBIDDEN,
        "E-110011",
        "_root",
    );
    assert_error(
        &f.put("/api/staff/x/pin", &owner, &json!({"pin": PIN}))
            .await,
        StatusCode::BAD_REQUEST,
        "E-100008",
        "_root",
    );
    assert_eq!(f.verifier_of(1).await, None);
}
