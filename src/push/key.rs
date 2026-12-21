// The service-account key that signs the requests to Google. The file is input from outside, so it
// is checked here, by hand, before anything uses it: the JSON fields, the shape of the PEM and the
// DER of the key, and one test signature, because the key is parsed only when it signs.
//
// Nothing of the file is ever put in an error or a log. serde_json's own messages can quote a
// value, so only the position of a JSON error is kept.

use std::fmt;

use axum::http::Uri;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use serde::{Deserialize, Serialize};

const SCOPE: &str = "https://www.googleapis.com/auth/firebase.messaging";

// Google accepts an assertion that lives at most an hour.
const ASSERTION_LIFETIME: u64 = 3600;

// `rsaEncryption` with null parameters: the OID 1.2.840.113549.1.1.1 and the NULL after it.
const RSA_ALGORITHM: [u8; 13] = [
    0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01, 0x05, 0x00,
];

const PEM_BEGIN: &str = "-----BEGIN PRIVATE KEY-----";
const PEM_END: &str = "-----END PRIVATE KEY-----";

/// Why the key file cannot be used. The text never holds a value of the file.
#[derive(Debug, thiserror::Error)]
pub enum ServiceAccountError {
    #[error(
        "it is not JSON with the fields of a service account key (line {line}, column {column})"
    )]
    Json { line: usize, column: usize },
    #[error("its type is not service_account")]
    NotServiceAccount,
    #[error("project_id is not 1 to 63 lowercase letters, digits and hyphens")]
    InvalidProjectId,
    #[error("{0} is empty")]
    EmptyField(&'static str),
    #[error("token_uri is not an http or https URL with a host")]
    InvalidTokenUri,
    #[error("token_uri must be https://oauth2.googleapis.com/token in production")]
    ForeignTokenUri,
    #[error("private_key is not an RSA key in PKCS#8 PEM form that can sign")]
    InvalidKey,
}

// Only the fields the API uses. Google's file has more, and they are left unread.
#[derive(Deserialize)]
struct Fields {
    r#type: String,
    project_id: String,
    private_key_id: String,
    client_email: String,
    private_key: String,
    token_uri: String,
}

/// The service account that sends push alerts, read from the key file of Google. `Debug` hides the
/// key, and nothing implements `Display`.
pub struct FcmServiceAccount {
    pub(super) project_id: String,
    pub(super) client_email: String,
    pub(super) key_id: String,
    pub(super) token_uri: String,
    key: EncodingKey,
}

impl fmt::Debug for FcmServiceAccount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FcmServiceAccount")
            .field("project_id", &self.project_id)
            .field("key", &"<hidden>")
            .finish_non_exhaustive()
    }
}

#[derive(Serialize)]
struct Claims<'a> {
    iss: &'a str,
    scope: &'a str,
    aud: &'a str,
    iat: u64,
    exp: u64,
}

impl FcmServiceAccount {
    /// Reads the key file. `development` allows any http or https `token_uri`, which a stand-in for
    /// Google in a test needs, and production allows only Google's own.
    pub fn parse(json: &str, development: bool) -> Result<Self, ServiceAccountError> {
        let fields: Fields =
            serde_json::from_str(json).map_err(|error| ServiceAccountError::Json {
                line: error.line(),
                column: error.column(),
            })?;
        if fields.r#type != "service_account" {
            return Err(ServiceAccountError::NotServiceAccount);
        }
        // The id goes into the path of every request.
        if !(1..=63).contains(&fields.project_id.len())
            || !fields
                .project_id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return Err(ServiceAccountError::InvalidProjectId);
        }
        for (name, value) in [
            ("private_key_id", &fields.private_key_id),
            ("client_email", &fields.client_email),
        ] {
            if value.is_empty() {
                return Err(ServiceAccountError::EmptyField(name));
            }
        }
        check_token_uri(&fields.token_uri, development)?;
        let key = signing_key(&fields.private_key).ok_or(ServiceAccountError::InvalidKey)?;
        let account = Self {
            project_id: fields.project_id,
            client_email: fields.client_email,
            key_id: fields.private_key_id,
            token_uri: fields.token_uri,
            key,
        };
        // The key is parsed when it signs, so a bad one would otherwise fail at the first alert.
        account
            .assertion(0)
            .map_err(|_| ServiceAccountError::InvalidKey)?;
        Ok(account)
    }

    /// The signed JWT that Google exchanges for an access token, issued at `issued_at`, in seconds
    /// since the epoch.
    pub(super) fn assertion(&self, issued_at: u64) -> Result<String, jsonwebtoken::errors::Error> {
        let mut header = Header::new(Algorithm::RS256);
        header.kid = Some(self.key_id.clone());
        encode(
            &header,
            &Claims {
                iss: &self.client_email,
                scope: SCOPE,
                aud: &self.token_uri,
                iat: issued_at,
                exp: issued_at + ASSERTION_LIFETIME,
            },
            &self.key,
        )
    }
}

// Production sends the signed assertion to this address and no other, so a wrong host in the file
// cannot collect one that is good for an hour. A test or a development run points it at a
// stand-in for Google.
const GOOGLE_TOKEN_URI: &str = "https://oauth2.googleapis.com/token";

fn check_token_uri(value: &str, development: bool) -> Result<(), ServiceAccountError> {
    if !development {
        return if value == GOOGLE_TOKEN_URI {
            Ok(())
        } else {
            Err(ServiceAccountError::ForeignTokenUri)
        };
    }
    let uri: Uri = value
        .parse()
        .map_err(|_| ServiceAccountError::InvalidTokenUri)?;
    if !matches!(uri.scheme_str(), Some("http" | "https")) {
        return Err(ServiceAccountError::InvalidTokenUri);
    }
    if uri
        .authority()
        .is_some_and(|authority| !authority.as_str().contains('@'))
    {
        Ok(())
    } else {
        Err(ServiceAccountError::InvalidTokenUri)
    }
}

// jsonwebtoken, without its `use_pem` feature, takes only the PKCS#1 DER of an RSA key, and Google
// writes PKCS#8. The wrapper is a fixed shape, so it is unwrapped here and the crate and the `rsa`
// crate behind it judge the key inside.
fn signing_key(pem: &str) -> Option<EncodingKey> {
    let body = pem.trim().strip_prefix(PEM_BEGIN)?.strip_suffix(PEM_END)?;
    let body: String = body.split_whitespace().collect();
    let pkcs8 = STANDARD.decode(body).ok()?;
    Some(EncodingKey::from_rsa_der(pkcs1_of(&pkcs8)?))
}

// PrivateKeyInfo ::= SEQUENCE { version INTEGER 0, algorithm rsaEncryption, privateKey OCTET STRING }
// and nothing after it. The octet string holds the PKCS#1 RSAPrivateKey.
fn pkcs1_of(der: &[u8]) -> Option<&[u8]> {
    let (info, rest) = read(der, 0x30)?;
    let (version, info) = read(info, 0x02)?;
    let algorithm_len = RSA_ALGORITHM.len() + 2;
    let (algorithm, info) = (info.get(..algorithm_len)?, info.get(algorithm_len..)?);
    let (key, info) = read(info, 0x04)?;
    // The header of the algorithm sequence is `30 0d`, the length of the OID and the NULL.
    (rest.is_empty()
        && info.is_empty()
        && version == [0]
        && algorithm.starts_with(&[0x30, 0x0d])
        && algorithm[2..] == RSA_ALGORITHM)
        .then_some(key)
}

// One definite-length element with the tag: its content, and what follows it.
fn read(input: &[u8], tag: u8) -> Option<(&[u8], &[u8])> {
    let (&first, input) = input.split_first()?;
    if first != tag {
        return None;
    }
    let (&length, input) = input.split_first()?;
    let (length, input) = if length < 0x80 {
        (usize::from(length), input)
    } else {
        // 1 to 4 length bytes. 0x80 is the indefinite form, which DER does not have.
        let count = usize::from(length & 0x7f);
        if !(1..=4).contains(&count) {
            return None;
        }
        let bytes = input.get(..count)?;
        let length = bytes
            .iter()
            .fold(0usize, |acc, byte| (acc << 8) | usize::from(*byte));
        (length, &input[count..])
    };
    Some((input.get(..length)?, &input[length..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PEM: &str = include_str!("../../tests/fixtures/fcm/private-key.pem");

    fn pkcs8() -> Vec<u8> {
        let body: String = PEM
            .trim()
            .strip_prefix(PEM_BEGIN)
            .unwrap()
            .strip_suffix(PEM_END)
            .unwrap()
            .split_whitespace()
            .collect();
        STANDARD.decode(body).unwrap()
    }

    #[test]
    fn the_fixture_key_is_unwrapped_and_signs() {
        let der = pkcs8();
        let inner = pkcs1_of(&der).unwrap();
        // PKCS#1 RSAPrivateKey is a SEQUENCE that starts with the version 0.
        assert_eq!(&inner[..1], [0x30]);
        let file = serde_json::json!({
            "type": "service_account",
            "project_id": "lumio-test",
            "private_key_id": "key-id",
            "client_email": "sender@lumio-test.example",
            "private_key": PEM,
            "token_uri": GOOGLE_TOKEN_URI,
        });
        let account = FcmServiceAccount::parse(&file.to_string(), false).unwrap();
        assert_eq!(account.project_id, "lumio-test");
        assert_eq!(
            account.assertion(1_700_000_000).unwrap().split('.').count(),
            3
        );
    }

    #[test]
    fn a_truncated_or_extended_key_is_refused() {
        let der = pkcs8();
        for cut in [1, 2, 20, 100, der.len() - 1] {
            assert!(pkcs1_of(&der[..der.len() - cut]).is_none(), "cut {cut}");
        }
        let mut extended = der.clone();
        extended.push(0);
        assert!(pkcs1_of(&extended).is_none());
        assert!(pkcs1_of(&[]).is_none());
    }

    #[test]
    fn another_algorithm_or_version_is_refused() {
        let mut der = pkcs8();
        // The last byte of the algorithm OID, in the first bytes of the file.
        let oid_end = der
            .windows(2)
            .position(|pair| pair == [0x05, 0x00])
            .unwrap();
        der[oid_end - 1] ^= 1;
        assert!(pkcs1_of(&der).is_none());
        let mut der = pkcs8();
        let version = der
            .windows(3)
            .position(|run| run == [0x02, 0x01, 0x00])
            .unwrap();
        der[version + 2] = 1;
        assert!(pkcs1_of(&der).is_none());
    }

    #[test]
    fn a_length_that_overruns_the_input_is_refused() {
        assert!(read(&[0x30, 0x05, 0x01], 0x30).is_none());
        assert!(read(&[0x30, 0x80], 0x30).is_none());
        assert!(read(&[0x30, 0x85, 0, 0, 0, 0, 0], 0x30).is_none());
        assert!(read(&[0x31, 0x00], 0x30).is_none());
        assert_eq!(
            read(&[0x30, 0x01, 0x07, 0x09], 0x30),
            Some((&[7][..], &[9][..]))
        );
    }
}
