use std::time::Duration;

use axum::http::StatusCode;
use serde_json::{Value, json};

use crate::common::{
    ACCEPT_INVITATION as ACCEPT, EMAIL, GET_SESSION, NEW_PASSWORD, PASSWORD, Reply, SIGN_IN,
    SignedIn, WEB_ORIGIN, app_with_transport, assert_error, assert_ok,
    fixture::{Fixture, column, commit_later, created, id, ok},
    is_token, post_json, post_json_with, resend_to, send, sign_up, stand_in,
};

const INVITED_EMAIL: &str = "dewi@warungsiti.example";
const MANAGER_EMAIL: &str = "rina@warungsiti.example";
const CASHIER_EMAIL: &str = "agus@warungsiti.example";
const OTHER_EMAIL: &str = "budi@kopibudi.example";
const INVITATIONS: &str = "/invitations";
const STAFF: &str = "/staff";
const UNKNOWN_TOKEN: &str = "3f9a1c5e7b2d40869e1a7c3b5d8f02a46c9e1b7d3a5f80c2e4b6d9a1c3e5f708";

// The test ids of staff are 1 to 99, those of invitations 101 to 199 and those of outlets 901 up.
fn staff_path(number: u32) -> String {
    format!("{STAFF}/{}", id(number))
}

fn cancel_path(number: u32) -> String {
    format!("{INVITATIONS}/{}/cancel", id(number))
}

fn invite_body(number: u32, staff: u32, email: &str) -> Value {
    json!({"id": id(number), "staffId": id(staff), "email": email})
}

fn token_refused(reply: &Reply) {
    assert_error(reply, StatusCode::BAD_REQUEST, "E-110013", "token");
}

fn not_invitable(reply: &Reply) {
    assert_error(reply, StatusCode::CONFLICT, "E-110016", "_root");
}

fn invitation_missing(reply: &Reply) {
    assert_error(reply, StatusCode::NOT_FOUND, "E-110015", "_root");
}

impl Fixture {
    async fn invite(&self, who: &SignedIn, number: u32, staff: u32, email: &str) -> Reply {
        self.post(INVITATIONS, who, &invite_body(number, staff, email))
            .await
    }

    // Invites, checks the 201 and returns the token of the email.
    async fn invite_for_token(
        &mut self,
        who: &SignedIn,
        number: u32,
        staff: u32,
        email: &str,
    ) -> String {
        created(&self.invite(who, number, staff, email).await);
        self.inbox.invitation_link().await.1
    }

    async fn accept(&self, token: &str, password: &str) -> Reply {
        post_json(
            &self.app,
            ACCEPT,
            json!({"token": token, "password": password}),
        )
        .await
    }

    async fn listed_ids(&self, who: &SignedIn, filter: &str) -> Vec<String> {
        let reply = self.get(&format!("{INVITATIONS}?{filter}"), who).await;
        column(ok(&reply), "id")
            .into_iter()
            .map(str::to_owned)
            .collect()
    }

    // Makes the invitation expire without touching its other fields.
    async fn expire(&mut self, invitation: u32) {
        self.run(&format!(
            "update invitation set expires_at = now() - interval '1 second' where id = '{}'",
            id(invitation)
        ))
        .await;
    }

    // The id of the profile that signs in with `email`.
    async fn staff_of(&mut self, email: &str) -> String {
        self.scalar(&format!(
            "select s.id::text from staff s join account a on a.id = s.account_id
             where a.email = '{email}'"
        ))
        .await
    }

    // Invites profiles 1 to `count`, as invitations 101 up, and returns their tokens in order.
    async fn invite_profiles(&mut self, who: &SignedIn, count: u32) -> Vec<String> {
        let mut tokens = Vec::new();
        for number in 1..=count {
            let email = format!("p{number}@warungsiti.example");
            tokens.push(
                self.invite_for_token(who, 100 + number, number, &email)
                    .await,
            );
        }
        tokens
    }

    // One accept per `(token, password)`, sent at once. The replies come back in the same order.
    async fn accept_at_once(&self, accepts: &[(&str, &str)]) -> Vec<Reply> {
        let tasks: Vec<_> = accepts
            .iter()
            .map(|(token, password)| {
                let app = self.app.clone();
                let body = json!({"token": token, "password": password});
                tokio::spawn(async move { post_json(&app, ACCEPT, body).await })
            })
            .collect();
        let mut replies = Vec::new();
        for task in tasks {
            replies.push(task.await.unwrap());
        }
        replies
    }

    async fn sign_in_as(&self, email: &str, password: &str) -> Reply {
        post_json(
            &self.app,
            SIGN_IN,
            json!({"email": email, "password": password}),
        )
        .await
    }

    // An owner, one outlet and cashier profiles 1 to `profiles` in it.
    async fn with_profiles(profiles: u32) -> (Self, SignedIn) {
        let mut f = Self::signed_up().await;
        let owner = f.sign_in(EMAIL).await;
        f.add_outlet(&owner, 901, "Kedai 1").await;
        let cashier = f.role_id("Cashier").await;
        for number in 1..=profiles {
            f.create_profile(&owner, number, &cashier, &[901]).await;
        }
        (f, owner)
    }
}

#[tokio::test]
async fn an_invitation_is_mailed_once_and_accepted_once() {
    let (mut f, owner) = Fixture::with_profiles(1).await;
    let cashier = f.role_id("Cashier").await;
    let inviter = f.staff_of(EMAIL).await;

    let request = json!({"id": id(101), "staffId": id(1), "email": " Dewi@WarungSiti.example "});
    let first = f.post(INVITATIONS, &owner, &request).await;
    let record = created(&first).clone();
    assert_eq!(
        record,
        json!({
            "id": id(101),
            "staffId": id(1),
            "email": INVITED_EMAIL,
            "status": "pending",
            "expiresAt": record["expiresAt"],
            "createdAt": record["createdAt"],
            "createdByStaffId": inviter,
        })
    );
    let seven_days: bool = f
        .scalar(
            "select expires_at between now() + interval '7 days' - interval '1 minute'
                                  and now() + interval '7 days' from invitation",
        )
        .await;
    assert!(seven_days);

    // The link is built from the configured origin, and the token sits after the `#`, which a
    // browser never sends to a server.
    let (link, token) = f.inbox.invitation_link().await;
    assert_eq!(
        link,
        format!("{WEB_ORIGIN}/accept-invitation#token={token}")
    );
    assert!(is_token(&token));
    // Only the hash is stored, and the entry holds neither the token nor the email.
    let hashed: bool = f
        .scalar(&format!(
            "select token_hash = sha256(convert_to('{token}', 'UTF8')) from invitation"
        ))
        .await;
    assert!(hashed);
    assert_eq!(f.audit_entries("invitation.create").await, 1);
    assert_eq!(
        f.audit_values("invitation.create").await,
        (None, Some(json!({"staffId": id(1)})))
    );

    // A repeat answers the stored invitation and sends nothing.
    let repeat = f.post(INVITATIONS, &owner, &request).await;
    assert_eq!(ok(&repeat), &record);
    f.inbox.assert_empty().await;
    assert_eq!(f.count("invitation").await, 1);
    assert_eq!(f.audit_entries("invitation.create").await, 1);
    let other = f.invite(&owner, 101, 1, "other@warungsiti.example").await;
    assert_error(&other, StatusCode::CONFLICT, "E-100009", "_root");

    let listed = f.get(INVITATIONS, &owner).await;
    assert_eq!(ok(&listed), &json!([record]));
    assert_eq!(listed.body["meta"]["total"], 1);

    assert_ok(&f.accept(&token, NEW_PASSWORD).await);
    assert_eq!(
        ok(&f.get(&staff_path(1), &owner).await)["hasBackOfficeAccess"],
        true
    );
    let listed = f.get(INVITATIONS, &owner).await;
    assert_eq!(ok(&listed)[0]["status"], "accepted");
    assert_eq!(f.audit_entries("invitation.accept").await, 1);
    assert_eq!(
        f.audit_values("invitation.accept").await,
        (
            Some(json!({"status": "pending"})),
            Some(json!({"status": "accepted"}))
        )
    );
    let actor: String = f
        .scalar("select actor_staff_id::text from audit_event where action = 'invitation.accept'")
        .await;
    assert_eq!(actor, id(1));

    // The person signs in with the profile's role and outlets.
    let signed_in = SignedIn::of(&f.sign_in_as(INVITED_EMAIL, NEW_PASSWORD).await);
    let session = f.get(GET_SESSION, &signed_in).await;
    let session = ok(&session);
    assert_eq!(session["staffId"], id(1));
    assert_eq!(session["email"], INVITED_EMAIL);
    assert_eq!(session["role"]["id"], cashier);
    assert_eq!(session["outletIds"], json!([id(901)]));

    // The token worked once.
    token_refused(&f.accept(&token, NEW_PASSWORD).await);
    assert_eq!(f.count("account").await, 2);
    assert_eq!(f.audit_entries("invitation.accept").await, 1);
}

#[tokio::test]
async fn every_token_that_cannot_work_gets_the_same_answer() {
    let (mut f, owner) = Fixture::with_profiles(5).await;
    let accepted = f
        .invite_for_token(&owner, 101, 1, "a@warungsiti.example")
        .await;
    assert_ok(&f.accept(&accepted, NEW_PASSWORD).await);
    let cancelled = f
        .invite_for_token(&owner, 102, 2, "b@warungsiti.example")
        .await;
    assert_eq!(
        ok(&f.post(&cancel_path(102), &owner, &json!({})).await)["status"],
        "cancelled"
    );
    let expired = f
        .invite_for_token(&owner, 103, 3, "c@warungsiti.example")
        .await;
    f.expire(103).await;
    let inactive = f
        .invite_for_token(&owner, 104, 4, "d@warungsiti.example")
        .await;
    // Switched off behind the back of the API, so the invitation itself is still pending.
    f.run(&format!(
        "update staff set deactivated_at = now() where id = '{}'",
        id(4)
    ))
    .await;
    let accounts = f.count("account").await;

    let mut answers = Vec::new();
    for token in [
        accepted.as_str(),
        &cancelled,
        &expired,
        &inactive,
        UNKNOWN_TOKEN,
        "short",
        &UNKNOWN_TOKEN.to_uppercase(),
    ] {
        let reply = f.accept(token, NEW_PASSWORD).await;
        token_refused(&reply);
        answers.push(reply.body);
    }
    assert!(answers.windows(2).all(|pair| pair[0] == pair[1]));
    assert_eq!(f.count("account").await, accounts);
    assert_eq!(f.audit_entries("invitation.accept").await, 1);

    // A body that is not an object with both fields is an invalid body, and a short password is
    // refused first, so the token that goes with it is still good.
    let live = f
        .invite_for_token(&owner, 105, 5, "e@warungsiti.example")
        .await;
    assert_error(
        &post_json(&f.app, ACCEPT, json!({"token": live})).await,
        StatusCode::BAD_REQUEST,
        "E-100005",
        "_root",
    );
    assert_error(
        &f.accept(&live, "short").await,
        StatusCode::BAD_REQUEST,
        "E-110002",
        "password",
    );
    assert_ok(&f.accept(&live, NEW_PASSWORD).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_accepts_of_one_token_at_once_let_one_win() {
    let (mut f, owner) = Fixture::with_profiles(1).await;
    let token = f.invite_for_token(&owner, 101, 1, INVITED_EMAIL).await;

    let replies = f
        .accept_at_once(&[(&token, PASSWORD), (&token, NEW_PASSWORD)])
        .await;
    let wins = replies
        .iter()
        .filter(|reply| reply.status == StatusCode::OK)
        .count();
    assert_eq!(
        wins,
        1,
        "{:?}",
        replies.iter().map(|r| &r.body).collect::<Vec<_>>()
    );
    let lost = replies
        .iter()
        .find(|reply| reply.status != StatusCode::OK)
        .unwrap();
    token_refused(lost);
    let accounts: i64 = f
        .scalar(&format!(
            "select count(*) from account where email = '{INVITED_EMAIL}'"
        ))
        .await;
    assert_eq!(accounts, 1);
    assert_eq!(f.audit_entries("invitation.accept").await, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_invitations_to_one_email_at_once_make_one_account() {
    let (mut f, owner) = Fixture::with_profiles(2).await;
    // Neither create is refused: an email is not checked against the accounts until it is accepted.
    let first = f.invite_for_token(&owner, 101, 1, INVITED_EMAIL).await;
    let second = f.invite_for_token(&owner, 102, 2, INVITED_EMAIL).await;

    let replies = f
        .accept_at_once(&[(&first, NEW_PASSWORD), (&second, NEW_PASSWORD)])
        .await;
    assert_eq!(
        replies
            .iter()
            .filter(|reply| reply.status == StatusCode::OK)
            .count(),
        1
    );
    let lost = replies
        .iter()
        .find(|reply| reply.status != StatusCode::OK)
        .unwrap();
    assert_error(lost, StatusCode::CONFLICT, "E-110014", "_root");
    let accounts: i64 = f
        .scalar(&format!(
            "select count(*) from account where email = '{INVITED_EMAIL}'"
        ))
        .await;
    assert_eq!(accounts, 1);
    // The refused invitation stays pending: no account is made and nothing is audited for it.
    let linked: i64 = f
        .scalar("select count(*) from staff where account_id is not null and name like 'Profile %'")
        .await;
    assert_eq!(linked, 1);
    assert_eq!(f.audit_entries("invitation.accept").await, 1);
    assert_eq!(f.listed_ids(&owner, "status=pending").await.len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_accept_beyond_the_hashing_permits_answers_429_and_keeps_its_token() {
    let (mut f, owner) = Fixture::with_profiles(4).await;
    let tokens = f.invite_profiles(&owner, 4).await;

    let accepts: Vec<_> = tokens
        .iter()
        .map(|token| (token.as_str(), NEW_PASSWORD))
        .collect();
    let mut busy = Vec::new();
    for (token, reply) in tokens.iter().zip(f.accept_at_once(&accepts).await) {
        if reply.status != StatusCode::OK {
            assert_error(&reply, StatusCode::TOO_MANY_REQUESTS, "E-110009", "_root");
            busy.push(token);
        }
    }
    assert!(!busy.is_empty(), "no accept was refused");
    // The refused token was not used up, so a retry works.
    for token in busy {
        assert_ok(&f.accept(token, NEW_PASSWORD).await);
    }
    assert_eq!(f.audit_entries("invitation.accept").await, 4);
}

#[tokio::test]
async fn an_email_with_an_account_is_refused_at_accept_and_not_at_create() {
    let (mut f, owner) = Fixture::with_profiles(2).await;
    sign_up(&f.app, &mut f.inbox, OTHER_EMAIL).await;

    // An account of this tenant and one of another tenant are not told apart, and no create tells.
    let own = f.invite_for_token(&owner, 101, 1, EMAIL).await;
    let foreign = f.invite_for_token(&owner, 102, 2, OTHER_EMAIL).await;
    for token in [&own, &foreign] {
        assert_error(
            &f.accept(token, NEW_PASSWORD).await,
            StatusCode::CONFLICT,
            "E-110014",
            "_root",
        );
    }
    assert_eq!(f.listed_ids(&owner, "status=pending").await.len(), 2);
    assert_eq!(
        ok(&f.get(&staff_path(1), &owner).await)["hasBackOfficeAccess"],
        false
    );
    assert_eq!(f.audit_entries("invitation.accept").await, 0);
    assert_eq!(f.count("account").await, 2);
}

#[tokio::test]
async fn a_profile_that_cannot_be_invited_is_refused_and_an_expired_invitation_is_replaced() {
    let (mut f, owner) = Fixture::with_profiles(3).await;
    f.add_staff(MANAGER_EMAIL, "Manager", &[]).await;
    let manager_staff = f.staff_of(MANAGER_EMAIL).await;

    // A profile that has an account, and one that is deactivated.
    let has_account = f
        .post(
            INVITATIONS,
            &owner,
            &json!({"id": id(101), "staffId": manager_staff, "email": INVITED_EMAIL}),
        )
        .await;
    not_invitable(&has_account);
    ok(&f.deactivate(&owner, 3).await);
    not_invitable(&f.invite(&owner, 102, 3, INVITED_EMAIL).await);
    assert_eq!(f.count("invitation").await, 0);

    // A profile that has a pending invitation. A repeat of the first create still answers 200.
    let old = f.invite_for_token(&owner, 103, 1, INVITED_EMAIL).await;
    not_invitable(&f.invite(&owner, 104, 1, "other@warungsiti.example").await);
    assert_eq!(
        f.invite(&owner, 103, 1, INVITED_EMAIL).await.status,
        StatusCode::OK
    );
    f.inbox.assert_empty().await;

    // Once it has expired a new one can be made. The old one reads as expired and its link is dead.
    f.expire(103).await;
    let new = f
        .invite_for_token(&owner, 104, 1, "other@warungsiti.example")
        .await;
    assert_eq!(f.listed_ids(&owner, "status=expired").await, [id(103)]);
    assert_eq!(f.listed_ids(&owner, "status=pending").await, [id(104)]);
    token_refused(&f.accept(&old, NEW_PASSWORD).await);
    // The expired invitation still answers a repeat of its own create.
    assert_eq!(
        f.invite(&owner, 103, 1, INVITED_EMAIL).await.status,
        StatusCode::OK
    );
    f.inbox.assert_empty().await;
    assert_ok(&f.accept(&new, NEW_PASSWORD).await);
}

#[tokio::test]
async fn two_creates_for_one_profile_at_once_make_one_invitation() {
    let (mut f, owner) = Fixture::with_profiles(1).await;
    let (a, b) = tokio::join!(
        f.invite(&owner, 101, 1, INVITED_EMAIL),
        f.invite(&owner, 102, 1, "other@warungsiti.example"),
    );
    let (made, refused) = if a.status == StatusCode::CREATED {
        (a, b)
    } else {
        (b, a)
    };
    created(&made);
    not_invitable(&refused);
    assert_eq!(f.count("invitation").await, 1);
    f.inbox.invitation_link().await;
    f.inbox.assert_empty().await;
}

#[tokio::test]
async fn a_manager_cannot_invite_above_their_rights_and_a_cashier_cannot_invite() {
    let (mut f, owner) = Fixture::with_profiles(1).await;
    let owner_role = f.role_id("Owner").await;
    f.create_profile(&owner, 2, &owner_role, &[]).await;
    let manager = f.add_staff(MANAGER_EMAIL, "Manager", &[]).await;
    let cashier = f.add_staff(CASHIER_EMAIL, "Cashier", &[]).await;

    assert_error(
        &f.invite(&manager, 101, 2, INVITED_EMAIL).await,
        StatusCode::FORBIDDEN,
        "E-130005",
        "_root",
    );
    created(&f.invite(&manager, 102, 1, INVITED_EMAIL).await);
    // The owner can invite a person onto the Owner role.
    created(&f.invite(&owner, 103, 2, "owner2@warungsiti.example").await);
    assert_eq!(f.count("invitation").await, 2);

    for reply in [
        f.invite(&cashier, 104, 1, "x@warungsiti.example").await,
        f.get(INVITATIONS, &cashier).await,
        f.post(&cancel_path(102), &cashier, &json!({})).await,
    ] {
        assert_error(&reply, StatusCode::FORBIDDEN, "E-110011", "_root");
    }

    // The CSRF token and the session are needed, and an invitation is a write of the web only.
    let body = invite_body(105, 1, "y@warungsiti.example");
    let no_csrf = send(
        &f.app,
        post_json_with(INVITATIONS, Some(&manager.cookie), None, &body),
    )
    .await;
    assert_error(&no_csrf, StatusCode::FORBIDDEN, "E-110007", "_root");
    let no_session = post_json(&f.app, INVITATIONS, body).await;
    assert_error(&no_session, StatusCode::UNAUTHORIZED, "E-110006", "_root");
    assert_eq!(f.count("invitation").await, 2);
}

#[tokio::test]
async fn the_21st_invitation_of_an_hour_answers_429_and_sends_nothing() {
    let (mut f, owner) = Fixture::with_profiles(21).await;
    for number in 1..=20 {
        let email = format!("p{number}@warungsiti.example");
        f.invite_for_token(&owner, 100 + number, number, &email)
            .await;
    }

    let refused = f.invite(&owner, 121, 21, "p21@warungsiti.example").await;
    assert_error(&refused, StatusCode::TOO_MANY_REQUESTS, "E-100007", "_root");
    assert!(refused.body["meta"]["retryAfterSeconds"].as_u64().unwrap() >= 1);
    assert_eq!(f.count("invitation").await, 20);
    f.inbox.assert_empty().await;

    // A repeat sends nothing, so the spent budget does not refuse it.
    let repeat = f.invite(&owner, 101, 1, "p1@warungsiti.example").await;
    assert_eq!(repeat.status, StatusCode::OK);
    // Cancelling frees the profile but not the budget, which counts the creates.
    ok(&f.post(&cancel_path(101), &owner, &json!({})).await);
    let again = f.invite(&owner, 122, 1, "p1@warungsiti.example").await;
    assert_error(&again, StatusCode::TOO_MANY_REQUESTS, "E-100007", "_root");
    f.inbox.assert_empty().await;
}

#[tokio::test]
async fn the_wait_after_the_20th_invitation_ends_when_the_oldest_leaves_the_hour() {
    let (mut f, owner) = Fixture::with_profiles(21).await;
    for number in 1..=20 {
        let email = format!("p{number}@warungsiti.example");
        f.invite_for_token(&owner, 100 + number, number, &email)
            .await;
    }
    // The 20 entries are 10 minutes old, and the first is 55 minutes old, so a slot opens in 5.
    f.run("update audit_event set at = now() - interval '10 minutes' where action = 'invitation.create'")
        .await;
    f.run(&format!(
        "update audit_event set at = now() - interval '55 minutes' where entity_id = '{}'",
        id(101)
    ))
    .await;

    let refused = f.invite(&owner, 121, 21, "p21@warungsiti.example").await;
    assert_error(&refused, StatusCode::TOO_MANY_REQUESTS, "E-100007", "_root");
    let wait = refused.body["meta"]["retryAfterSeconds"].as_u64().unwrap();
    assert!((295..=300).contains(&wait), "{wait}");
    assert_eq!(refused.headers["retry-after"], wait.to_string().as_str());
}

#[tokio::test]
async fn a_manager_cannot_cancel_the_invitation_of_an_owner_profile() {
    let (mut f, owner) = Fixture::with_profiles(0).await;
    let owner_role = f.role_id("Owner").await;
    f.create_profile(&owner, 2, &owner_role, &[]).await;
    let manager = f.add_staff(MANAGER_EMAIL, "Manager", &[]).await;
    f.invite_for_token(&owner, 101, 2, INVITED_EMAIL).await;

    assert_error(
        &f.post(&cancel_path(101), &manager, &json!({})).await,
        StatusCode::FORBIDDEN,
        "E-130005",
        "_root",
    );
    assert_eq!(f.listed_ids(&owner, "status=pending").await, [id(101)]);
    assert_eq!(f.audit_entries("invitation.cancel").await, 0);
    assert_eq!(
        ok(&f.post(&cancel_path(101), &owner, &json!({})).await)["status"],
        "cancelled"
    );
}

#[tokio::test]
async fn bad_requests_are_refused_on_their_field_and_write_nothing() {
    let (mut f, owner) = Fixture::with_profiles(1).await;
    for email in ["", "not-an-address", "a@b", "\"quoted\"@warungsiti.example"] {
        assert_error(
            &f.invite(&owner, 101, 1, email).await,
            StatusCode::BAD_REQUEST,
            "E-110001",
            "email",
        );
    }
    assert_error(
        &f.post(
            INVITATIONS,
            &owner,
            &json!({"id": "x", "staffId": id(1), "email": INVITED_EMAIL}),
        )
        .await,
        StatusCode::BAD_REQUEST,
        "E-100005",
        "id",
    );
    assert_error(
        &f.post(
            INVITATIONS,
            &owner,
            &json!({"id": id(101), "staffId": "x", "email": INVITED_EMAIL}),
        )
        .await,
        StatusCode::BAD_REQUEST,
        "E-100005",
        "staffId",
    );
    assert_error(
        &f.invite(&owner, 101, 50, INVITED_EMAIL).await,
        StatusCode::NOT_FOUND,
        "E-160001",
        "_root",
    );
    for (filter, field) in [
        ("status=done", "_root"),
        ("sort=name", "sort"),
        ("page=0", "page"),
        ("staffId=x", "staffId"),
        ("pageSize=201", "pageSize"),
    ] {
        assert_error(
            &f.get(&format!("{INVITATIONS}?{filter}"), &owner).await,
            StatusCode::BAD_REQUEST,
            "E-100008",
            field,
        );
    }
    assert_error(
        &f.post("/invitations/x/cancel", &owner, &json!({})).await,
        StatusCode::BAD_REQUEST,
        "E-100008",
        "invitationId",
    );
    assert_eq!(f.count("invitation").await, 0);
    assert_eq!(f.audit_entries("invitation.create").await, 0);
    f.inbox.assert_empty().await;
}

#[tokio::test]
async fn the_list_filters_by_status_and_profile_and_pages_in_the_order_asked() {
    let (mut f, owner) = Fixture::with_profiles(4).await;
    let tokens = f.invite_profiles(&owner, 4).await;
    for number in 1..=4 {
        // Distinct creation times, so the order is the order of the creates.
        f.run(&format!(
            "update invitation set created_at = now() - interval '{} minutes' where id = '{}'",
            10 - number,
            id(100 + number)
        ))
        .await;
    }
    assert_ok(&f.accept(&tokens[0], NEW_PASSWORD).await);
    ok(&f.post(&cancel_path(102), &owner, &json!({})).await);
    f.expire(103).await;

    for (status, number) in [
        ("accepted", 101),
        ("cancelled", 102),
        ("expired", 103),
        ("pending", 104),
    ] {
        assert_eq!(
            f.listed_ids(&owner, &format!("status={status}")).await,
            [id(number)]
        );
    }
    assert_eq!(
        f.listed_ids(&owner, "").await,
        [id(104), id(103), id(102), id(101)]
    );
    assert_eq!(
        f.listed_ids(&owner, "sort=createdAt").await,
        [id(101), id(102), id(103), id(104)]
    );
    let page = f
        .get(
            &format!("{INVITATIONS}?sort=createdAt&pageSize=2&page=2"),
            &owner,
        )
        .await;
    assert_eq!(column(ok(&page), "id"), [id(103), id(104)]);
    assert_eq!(page.body["meta"]["total"], 4);
    assert_eq!(page.body["meta"]["page"], 2);
    assert_eq!(
        f.listed_ids(&owner, &format!("staffId={}", id(2))).await,
        [id(102)]
    );
    assert_eq!(
        f.listed_ids(&owner, &format!("staffId={}&status=pending", id(2)))
            .await,
        Vec::<String>::new()
    );
}

#[tokio::test]
async fn a_user_who_works_in_some_outlets_sees_and_cancels_only_their_part() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 901, "Kedai 1").await;
    f.add_outlet(&owner, 902, "Kedai 2").await;
    let cashier = f.role_id("Cashier").await;
    f.create_profile(&owner, 1, &cashier, &[901]).await;
    f.create_profile(&owner, 2, &cashier, &[902]).await;
    f.create_profile(&owner, 3, &cashier, &[]).await;
    let outlet = id(901);
    let manager = f
        .add_staff(MANAGER_EMAIL, "Manager", &[outlet.as_str()])
        .await;
    for number in 1..=3 {
        let email = format!("p{number}@warungsiti.example");
        f.invite_for_token(&owner, 100 + number, number, &email)
            .await;
    }

    // Profile 2 works in another outlet, and profile 3 in all of them, which the manager does not.
    let list = f.get(INVITATIONS, &manager).await;
    assert_eq!(column(ok(&list), "id"), [id(101)]);
    assert_eq!(list.body["meta"]["total"], 1);
    assert!(
        f.listed_ids(&manager, &format!("staffId={}", id(2)))
            .await
            .is_empty()
    );
    assert_error(
        &f.invite(&manager, 104, 2, INVITED_EMAIL).await,
        StatusCode::NOT_FOUND,
        "E-160001",
        "_root",
    );
    // The login would reach every outlet of the profile, also the one the manager does not.
    f.create_profile(&owner, 4, &cashier, &[901, 902]).await;
    assert_error(
        &f.invite(&manager, 105, 4, INVITED_EMAIL).await,
        StatusCode::FORBIDDEN,
        "E-180002",
        "_root",
    );
    // The same answer as for an id nobody has.
    for number in [102, 103, 150] {
        invitation_missing(&f.post(&cancel_path(number), &manager, &json!({})).await);
    }
    assert_eq!(f.listed_ids(&owner, "status=pending").await.len(), 3);

    let cancelled = f.post(&cancel_path(101), &manager, &json!({})).await;
    assert_eq!(ok(&cancelled)["status"], "cancelled");
    // A repeat changes nothing and is not audited again.
    let repeat = f.post(&cancel_path(101), &manager, &json!({})).await;
    assert_eq!(ok(&repeat), ok(&cancelled));
    assert_eq!(f.audit_entries("invitation.cancel").await, 1);
    assert_eq!(
        f.audit_values("invitation.cancel").await,
        (
            Some(json!({"status": "pending"})),
            Some(json!({"status": "cancelled"}))
        )
    );
    let actor: String = f
        .scalar("select actor_staff_id::text from audit_event where action = 'invitation.cancel'")
        .await;
    let manager_staff = f.staff_of(MANAGER_EMAIL).await;
    assert_eq!(actor, manager_staff);
}

#[tokio::test]
async fn a_role_change_or_a_deactivation_cancels_the_pending_invitation() {
    let (mut f, owner) = Fixture::with_profiles(3).await;
    f.add_outlet(&owner, 902, "Kedai 2").await;
    let cashier = f.role_id("Cashier").await;
    let manager_role = f.role_id("Manager").await;
    let tokens = f.invite_profiles(&owner, 3).await;

    // A change of the name, of the outlets, or to the role the profile has leaves it.
    ok(&f
        .patch(&staff_path(3), &owner, &json!({"name": "Baru"}))
        .await);
    ok(&f
        .patch(
            &staff_path(3),
            &owner,
            &json!({"outletIds": [id(901), id(902)]}),
        )
        .await);
    ok(&f
        .patch(&staff_path(2), &owner, &json!({"roleId": cashier}))
        .await);
    assert_eq!(f.listed_ids(&owner, "status=pending").await.len(), 3);
    assert_eq!(f.audit_entries("invitation.cancel").await, 0);

    ok(&f
        .patch(&staff_path(1), &owner, &json!({"roleId": manager_role}))
        .await);
    assert_eq!(f.listed_ids(&owner, "status=cancelled").await, [id(101)]);
    token_refused(&f.accept(&tokens[0], NEW_PASSWORD).await);
    assert_eq!(f.audit_entries("invitation.cancel").await, 1);
    assert_eq!(
        f.audit_values("invitation.cancel").await,
        (
            Some(json!({"status": "pending"})),
            Some(json!({"status": "cancelled"}))
        )
    );
    let entity: String = f
        .scalar("select entity_id::text from audit_event where action = 'invitation.cancel'")
        .await;
    assert_eq!(entity, id(101));

    ok(&f.deactivate(&owner, 2).await);
    assert_eq!(f.listed_ids(&owner, "status=cancelled").await.len(), 2);
    token_refused(&f.accept(&tokens[1], NEW_PASSWORD).await);
    assert_eq!(f.audit_entries("invitation.cancel").await, 2);
    // A repeat of the deactivation cancels nothing and records nothing.
    ok(&f.deactivate(&owner, 2).await);
    assert_eq!(f.audit_entries("invitation.cancel").await, 2);

    assert_ok(&f.accept(&tokens[2], NEW_PASSWORD).await);
}

#[tokio::test]
async fn a_deactivation_cancels_the_pending_invitations_the_profile_made() {
    let (mut f, owner) = Fixture::with_profiles(3).await;
    let outlet = id(901);
    let manager = f
        .add_staff(MANAGER_EMAIL, "Manager", &[outlet.as_str()])
        .await;
    let first = f
        .invite_for_token(&manager, 101, 1, "p1@warungsiti.example")
        .await;
    let second = f
        .invite_for_token(&manager, 102, 2, "p2@warungsiti.example")
        .await;
    let by_owner = f
        .invite_for_token(&owner, 103, 3, "p3@warungsiti.example")
        .await;

    let manager_path = format!("{STAFF}/{}", f.staff_of(MANAGER_EMAIL).await);
    ok(&f
        .post(&format!("{manager_path}/deactivate"), &owner, &json!({}))
        .await);
    assert_eq!(f.listed_ids(&owner, "status=cancelled").await.len(), 2);
    token_refused(&f.accept(&first, NEW_PASSWORD).await);
    token_refused(&f.accept(&second, NEW_PASSWORD).await);
    assert_eq!(f.audit_entries("invitation.cancel").await, 2);
    let owner_staff = f.staff_of(EMAIL).await;
    let actors: i64 = f
        .scalar(&format!(
            "select count(*) from audit_event
             where action = 'invitation.cancel' and actor_staff_id = '{owner_staff}'"
        ))
        .await;
    assert_eq!(actors, 2);
    // The invitation of another maker stays.
    assert_ok(&f.accept(&by_owner, NEW_PASSWORD).await);
}

#[tokio::test]
async fn a_profile_deactivated_while_the_request_ran_makes_no_invitation() {
    let (mut f, _owner) = Fixture::with_profiles(1).await;
    let outlet = id(901);
    let manager = f
        .add_staff(MANAGER_EMAIL, "Manager", &[outlet.as_str()])
        .await;
    // The deactivation has not committed when the request authenticates, so the session still
    // works. The request must then wait for it and refuse.
    let mut other = f
        .hold(&format!(
            "update staff set deactivated_at = now()
             where account_id = (select id from account where email = '{MANAGER_EMAIL}')"
        ))
        .await;

    let invite = f.invite(&manager, 101, 1, INVITED_EMAIL);
    let (reply, ()) = tokio::join!(invite, commit_later(&mut other));
    assert_error(&reply, StatusCode::UNAUTHORIZED, "E-110006", "_root");
    assert_eq!(f.count("invitation").await, 0);
    assert_eq!(f.audit_entries("invitation.create").await, 0);
}

#[tokio::test]
async fn a_read_only_tenant_can_accept_list_and_cancel_but_not_invite() {
    let (mut f, owner) = Fixture::with_profiles(3).await;
    let sent = f.invite_for_token(&owner, 101, 1, INVITED_EMAIL).await;
    let token = f
        .invite_for_token(&owner, 102, 2, "p2@warungsiti.example")
        .await;
    f.run("update subscription set trial_ends_at = now() - interval '8 days'")
        .await;

    assert_error(
        &f.invite(&owner, 103, 3, "p3@warungsiti.example").await,
        StatusCode::FORBIDDEN,
        "E-100010",
        "_root",
    );
    assert_eq!(f.listed_ids(&owner, "status=pending").await.len(), 2);
    assert_eq!(f.count("invitation").await, 2);

    // A cancel only removes access, so a link sent to a wrong address can still be stopped.
    let cancelled = f.post(&cancel_path(101), &owner, &json!({})).await;
    assert_eq!(ok(&cancelled)["status"], "cancelled");
    assert_eq!(f.audit_entries("invitation.cancel").await, 1);
    token_refused(&f.accept(&sent, NEW_PASSWORD).await);

    assert_ok(&f.accept(&token, NEW_PASSWORD).await);
    assert_eq!(
        f.sign_in_as("p2@warungsiti.example", NEW_PASSWORD)
            .await
            .status,
        StatusCode::OK
    );
}

#[tokio::test]
async fn a_profile_that_was_only_invited_can_be_deleted_and_takes_its_invitations_along() {
    let (mut f, owner) = Fixture::with_profiles(4).await;
    let pending = f
        .invite_for_token(&owner, 101, 1, "p1@warungsiti.example")
        .await;
    f.invite_for_token(&owner, 102, 2, "p2@warungsiti.example")
        .await;
    ok(&f.post(&cancel_path(102), &owner, &json!({})).await);
    f.invite_for_token(&owner, 103, 3, "p3@warungsiti.example")
        .await;
    f.expire(103).await;
    let accepted = f
        .invite_for_token(&owner, 104, 4, "p4@warungsiti.example")
        .await;
    assert_ok(&f.accept(&accepted, NEW_PASSWORD).await);

    for number in 1..=3 {
        assert_eq!(
            ok(&f.delete(&staff_path(number), &owner).await),
            &Value::Null
        );
    }
    assert_eq!(f.listed_ids(&owner, "").await, [id(104)]);
    assert_eq!(f.count("invitation").await, 1);
    token_refused(&f.accept(&pending, NEW_PASSWORD).await);

    // The account of the fourth names its profile.
    assert_error(
        &f.delete(&staff_path(4), &owner).await,
        StatusCode::CONFLICT,
        "E-160004",
        "_root",
    );
    assert_eq!(f.count("invitation").await, 1);
    assert_eq!(f.audit_entries("staff.delete").await, 3);
}

#[tokio::test]
async fn a_failed_send_still_answers_201_and_a_resend_is_a_cancel_and_a_new_invitation() {
    let (mut f, owner) = Fixture::with_profiles(1).await;
    let (endpoint, mut received) =
        stand_in(StatusCode::INTERNAL_SERVER_ERROR, Duration::ZERO).await;
    f.app = app_with_transport(f.db.database(), resend_to(&endpoint));

    let reply = f.invite(&owner, 101, 1, INVITED_EMAIL).await;
    assert_eq!(created(&reply)["status"], "pending");
    tokio::time::timeout(Duration::from_secs(10), received.recv())
        .await
        .expect("no email was sent")
        .unwrap();

    ok(&f.post(&cancel_path(101), &owner, &json!({})).await);
    created(&f.invite(&owner, 102, 1, INVITED_EMAIL).await);
}

#[tokio::test]
async fn another_tenant_cannot_see_or_cancel_an_invitation_and_ids_repeat_across_tenants() {
    let (mut f, owner) = Fixture::with_profiles(1).await;
    sign_up(&f.app, &mut f.inbox, OTHER_EMAIL).await;
    let other = f.sign_in(OTHER_EMAIL).await;
    let other_role: String = f
        .scalar(&format!(
            "select r.id::text from role r join account a on a.tenant_id = r.tenant_id
             where a.email = '{OTHER_EMAIL}' and r.name = 'Cashier'"
        ))
        .await;
    f.create_profile(&other, 1, &other_role, &[]).await;
    let token = f.invite_for_token(&owner, 101, 1, INVITED_EMAIL).await;

    invitation_missing(&f.post(&cancel_path(101), &other, &json!({})).await);
    assert_eq!(f.listed_ids(&other, "").await.len(), 0);
    // The profile of the first tenant is not found for the second, and the ids are free there.
    let own = f
        .invite_for_token(&other, 101, 1, "p1@kopibudi.example")
        .await;
    assert_eq!(f.listed_ids(&owner, "status=pending").await, [id(101)]);
    assert_eq!(f.listed_ids(&other, "status=pending").await, [id(101)]);

    // Each token reaches its own tenant's profile, whoever sends it.
    assert_ok(&f.accept(&own, NEW_PASSWORD).await);
    assert_eq!(f.listed_ids(&owner, "status=pending").await, [id(101)]);
    assert_eq!(f.listed_ids(&other, "status=accepted").await, [id(101)]);
    assert_ok(&f.accept(&token, NEW_PASSWORD).await);
    assert_eq!(f.listed_ids(&owner, "status=accepted").await, [id(101)]);
}
