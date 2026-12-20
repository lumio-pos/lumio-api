// A cashier device that sends its access token: what `getSubscriptionStatus` answers it.

use axum::{
    body::Body,
    http::{Method, Request, StatusCode, header},
};
use serde_json::json;

mod common;
use common::{
    APP_SIGN_IN, EMAIL, PASSWORD, Reply, SUBSCRIPTION_STATUS, SignedIn, assert_error,
    assert_not_signed_in, bearer,
    device::{Enrolled, KEY_A, KEY_B, TestKey, revoke_path},
    fixture::{Fixture, created, ok},
    post_json, send, sign_up,
};

const OTHER_EMAIL: &str = "budi@kopibudi.example";

struct Till {
    device: Enrolled,
    access: String,
}

impl Fixture {
    async fn enrolled_till(&self, who: &SignedIn, outlet: u32, key: &TestKey) -> Till {
        let code = self.code(who, outlet, None).await;
        let reply = self.enrol(&code, key, None).await;
        let access = created(&reply)["tokens"]["accessToken"]
            .as_str()
            .unwrap()
            .to_owned();
        Till {
            device: Enrolled::of(&reply),
            access,
        }
    }

    async fn status_by(&self, access: &str) -> Reply {
        send(&self.app, bearer(Method::GET, SUBSCRIPTION_STATUS, access)).await
    }

    async fn last_contact(&mut self, device: &str) -> String {
        self.scalar(&format!(
            "select last_contact_at::text from device where id = '{device}'"
        ))
        .await
    }
}

fn revoked(reply: &Reply) {
    assert_error(reply, StatusCode::FORBIDDEN, "E-170005", "_root");
}

#[tokio::test]
async fn an_active_and_a_locked_device_read_the_state_of_their_tenant() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    let till = f.enrolled_till(&owner, 1, &KEY_A).await;
    let by_user = ok(&f.get(SUBSCRIPTION_STATUS, &owner).await).clone();

    assert_eq!(ok(&f.status_by(&till.access).await), &by_user);

    // A device that has been silent for 8 days is locked, and may still ask. The call is no
    // contact, so it does not unlock it.
    f.run(&format!(
        "update device set last_contact_at = now() - interval '8 days' where id = '{}'",
        till.device.device
    ))
    .await;
    let silent = f.last_contact(&till.device.device).await;
    assert_eq!(ok(&f.status_by(&till.access).await), &by_user);
    assert_eq!(f.last_contact(&till.device.device).await, silent);

    // The state follows the tenant: a lapsed one answers 200 with selling blocked.
    f.run("update subscription set trial_ends_at = now() - interval '8 days'")
        .await;
    let result = ok(&f.status_by(&till.access).await).clone();
    assert_eq!(result["state"], "read_only");
    assert_eq!(result["sellingAllowed"], false);
    assert_eq!(&result, ok(&f.get(SUBSCRIPTION_STATUS, &owner).await));

    // The owner app's token still works on the same route.
    let app_tokens = post_json(
        &f.app,
        APP_SIGN_IN,
        json!({"email": EMAIL, "password": PASSWORD}),
    )
    .await;
    let app_access = ok(&app_tokens)["accessToken"].as_str().unwrap().to_owned();
    assert_eq!(ok(&f.status_by(&app_access).await), &result);
}

#[tokio::test]
async fn a_revoked_device_gets_403_with_the_token_it_had_and_with_a_new_one() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    let till = f.enrolled_till(&owner, 1, &KEY_A).await;
    ok(&f.status_by(&till.access).await);

    ok(&f
        .post(&revoke_path(&till.device.device), &owner, &json!({}))
        .await);
    revoked(&f.status_by(&till.access).await);

    // A revoked device may refresh to push, and the new access token is no more welcome here.
    let renewed = ok(&f.refresh_with(&KEY_A, &till.device).await).clone();
    let access = renewed["accessToken"].as_str().unwrap();
    assert_ne!(access, till.access);
    revoked(&f.status_by(access).await);

    // A drained device is still revoked.
    f.run("update device set drained_at = now()").await;
    revoked(&f.status_by(access).await);
}

#[tokio::test]
async fn a_credential_that_is_not_a_live_device_token_gets_401() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    let till = f.enrolled_till(&owner, 1, &KEY_A).await;

    for token in [
        "0".repeat(64),
        "abc".to_owned(),
        till.device.refresh.clone(),
    ] {
        assert_not_signed_in(&f.status_by(&token).await);
    }
    let reply = send(
        &f.app,
        Request::get(SUBSCRIPTION_STATUS)
            .header(header::AUTHORIZATION, "Basic abc")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_not_signed_in(&reply);

    // A cookie and a bearer token are two claims to who the caller is.
    let reply = send(
        &f.app,
        Request::get(SUBSCRIPTION_STATUS)
            .header(header::COOKIE, &owner.cookie)
            .header(header::AUTHORIZATION, format!("Bearer {}", till.access))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_not_signed_in(&reply);

    f.run(&format!(
        "update credential set expires_at = now() - interval '1 second',
                idle_expires_at = now() - interval '1 second'
         where device_id = '{}' and kind = 'device_access'",
        till.device.device
    ))
    .await;
    assert_not_signed_in(&f.status_by(&till.access).await);
}

#[tokio::test]
async fn a_new_enrolment_ends_the_token_of_the_old_one() {
    let f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    f.add_outlet(&owner, 2, "Kedai 2").await;
    let till = f.enrolled_till(&owner, 1, &KEY_A).await;
    ok(&f.status_by(&till.access).await);

    let code = f.code(&owner, 2, Some(&till.device.device)).await;
    let reply = f.enrol(&code, &KEY_A, Some(&till.device.device)).await;
    let new_access = created(&reply)["tokens"]["accessToken"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_not_signed_in(&f.status_by(&till.access).await);
    ok(&f.status_by(&new_access).await);
}

#[tokio::test]
async fn a_device_reads_the_state_of_its_own_tenant_only() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    sign_up(&f.app, &mut f.inbox, OTHER_EMAIL).await;
    let other = f.sign_in(OTHER_EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    f.add_outlet(&other, 1, "Warung").await;
    let first = f.enrolled_till(&owner, 1, &KEY_A).await;
    let second = f.enrolled_till(&other, 1, &KEY_B).await;
    f.run(&format!(
        "update subscription set trial_ends_at = now() - interval '8 days'
         where tenant_id = (select tenant_id from account where email = '{OTHER_EMAIL}')"
    ))
    .await;

    assert_eq!(ok(&f.status_by(&first.access).await)["state"], "trial");
    assert_eq!(ok(&f.status_by(&second.access).await)["state"], "read_only");
}
