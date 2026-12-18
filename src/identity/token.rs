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

/// The secret in the session cookie. Only its hash is stored. `Debug` hides it, so no log line can
/// print it.
pub struct SessionToken(String);

impl SessionToken {
    pub fn generate() -> Result<Self, rand::rngs::SysError> {
        random_hex().map(Self)
    }

    /// The token of a cookie, or none when the value cannot be one of ours.
    pub fn parse(raw: &str) -> Option<Self> {
        let shaped = raw.len() == TOKEN_CHARS
            && raw
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
        shaped.then(|| Self(raw.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// What the database stores and looks the session up by.
    pub fn hash(&self) -> Vec<u8> {
        Sha256::digest(self.0.as_bytes()).to_vec()
    }
}

impl fmt::Debug for SessionToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SessionToken(<hidden>)")
    }
}

/// The value a browser sends in `x-csrf-token`, bound to one session. `Debug` hides it.
pub struct CsrfToken(String);

impl CsrfToken {
    pub fn generate() -> Result<Self, rand::rngs::SysError> {
        random_hex().map(Self)
    }

    pub fn from_stored(stored: String) -> Self {
        Self(stored)
    }

    pub fn as_str(&self) -> &str {
        &self.0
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

impl fmt::Debug for CsrfToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("CsrfToken(<hidden>)")
    }
}
