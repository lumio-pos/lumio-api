use std::fmt;

use rand::{TryRng, rngs::SysRng};
use sha2::{Digest, Sha256};

const TOKEN_BYTES: usize = 32;
const TOKEN_CHARS: usize = TOKEN_BYTES * 2;
const HEX: &[u8; 16] = b"0123456789abcdef";

// 256 bits from the operating system's CSPRNG, as 64 lowercase hex characters.
fn random_hex() -> Result<String, rand::rngs::SysError> {
    let mut bytes = [0; TOKEN_BYTES];
    SysRng.try_fill_bytes(&mut bytes)?;
    Ok(bytes
        .iter()
        .flat_map(|byte| [HEX[usize::from(byte >> 4)], HEX[usize::from(byte & 0x0f)]])
        .map(char::from)
        .collect())
}

// The one way a token is hashed for storage and lookup.
fn sha256(token: &str) -> Vec<u8> {
    Sha256::digest(token.as_bytes()).to_vec()
}

// Whether the text has the shape of a token we make: 64 lowercase hex characters.
fn is_token_shaped(raw: &str) -> bool {
    raw.len() == TOKEN_CHARS
        && raw
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

// Each token type hides its secret from `Debug` and is made the same way. A `hash_only` one is also
// hashed for storage. A `hashed` one is that and is also parsed from what a client sends.
macro_rules! secret_token {
    ($(#[$doc:meta])* hashed $name:ident) => {
        secret_token!($(#[$doc])* hash_only $name);

        impl $name {
            /// The token a client sent, or none when the value cannot be one of ours.
            pub fn parse(raw: &str) -> Option<Self> {
                is_token_shaped(raw).then(|| Self(raw.to_owned()))
            }
        }
    };
    ($(#[$doc:meta])* hash_only $name:ident) => {
        secret_token!($(#[$doc])* $name);

        impl $name {
            /// What the database stores and looks the token up by.
            pub fn hash(&self) -> Vec<u8> {
                sha256(&self.0)
            }
        }
    };
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        pub struct $name(String);

        impl $name {
            pub fn generate() -> Result<Self, rand::rngs::SysError> {
                random_hex().map(Self)
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(concat!(stringify!($name), "(<hidden>)"))
            }
        }
    };
}

secret_token!(
    /// The secret in the session cookie. Only its hash is stored. `Debug` hides it, so no log line
    /// can print it.
    hashed SessionToken
);

secret_token!(
    /// The bearer token of the owner app. Only its hash is stored, and it lives 15 minutes. `Debug`
    /// hides it, so no log line can print it.
    hashed AppAccessToken
);

secret_token!(
    /// The token the owner app swaps for a new pair, which works once. Only its hash is stored.
    /// `Debug` hides it, so no log line can print it.
    hashed AppRefreshToken
);

secret_token!(
    /// The bearer token of a cashier device. Only its hash is stored, and it lives 15 minutes.
    /// `Debug` hides it, so no log line can print it.
    hashed DeviceAccessToken
);

secret_token!(
    /// The token a cashier device swaps for a new pair, which works once. Only its hash is stored.
    /// `Debug` hides it, so no log line can print it.
    hashed DeviceRefreshToken
);

secret_token!(
    /// The secret in a password reset link. Only its hash is stored, and it works once. `Debug`
    /// hides it, so no log line can print it. `as_str` is for the link in the email, the only place
    /// the raw token leaves the identity layer.
    hashed ResetToken
);

secret_token!(
    /// The secret in an invitation link. Only its hash is stored, and it works once. `Debug` hides
    /// it, so no log line can print it. `as_str` is for the link in the email, the only place the
    /// raw token leaves the identity layer.
    hashed InvitationToken
);

secret_token!(
    /// The secret in the set-up link of a member of the Lumio staff. Only its hash is stored, and
    /// one set-up uses it up. `Debug` hides it, so no log line can print it. `as_str` is for the
    /// link, the only place the raw token leaves the identity layer.
    hash_only SetupToken
);

secret_token!(
    /// The value a browser sends in `x-csrf-token`, bound to one session. `Debug` hides it.
    CsrfToken
);

impl CsrfToken {
    pub fn from_stored(stored: String) -> Self {
        Self(stored)
    }

    /// Compares in constant time, so the time taken does not say how much of a guess was right.
    pub fn matches(&self, presented: &[u8]) -> bool {
        let stored = self.0.as_bytes();
        // Both lengths are public: ours is fixed and the guess has to be that long.
        stored.len() == presented.len()
            && stored
                .iter()
                .zip(presented)
                .fold(0, |difference, (a, b)| difference | (a ^ b))
                == 0
    }
}
