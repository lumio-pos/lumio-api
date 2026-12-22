// The service-account key file of the push tests, built at run time around the test key of
// `tests/fixtures/fcm`, so the repository holds no file in the shape of a Google key file.

use serde_json::{Value, json};

pub const PRIVATE_KEY: &str = include_str!("../fixtures/fcm/private-key.pem");
pub const PUBLIC_KEY_DER: &[u8] = include_bytes!("../fixtures/fcm/public-key.der");
pub const KEY_ID: &str = "0123456789abcdef0123456789abcdef01234567";
pub const CLIENT_EMAIL: &str = "fcm-sender@lumio-test.iam.gserviceaccount.com";
pub const GOOGLE_TOKEN_URI: &str = "https://oauth2.googleapis.com/token";

// A key file that Google would give, with the token endpoint `token_uri`.
pub fn key_file(token_uri: &str) -> Value {
    json!({
        "type": "service_account",
        "project_id": "lumio-test",
        "private_key_id": KEY_ID,
        "client_email": CLIENT_EMAIL,
        "private_key": PRIVATE_KEY,
        "token_uri": token_uri,
    })
}

// The same file with one field set to `value`.
pub fn key_file_with(field: &str, value: &str) -> String {
    let mut file = key_file(GOOGLE_TOKEN_URI);
    file[field] = value.into();
    file.to_string()
}
