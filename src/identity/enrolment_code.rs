use rand::{TryRng, rngs::SysRng};
use sha2::{Digest, Sha256};

const CHARS: usize = 10;
pub(super) const HANDLE_CHARS: usize = 4;
// Crockford base32: no I, L, O or U. 32 symbols, so a random byte masked to 5 bits is uniform.
const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// 50 bits from the operating system's CSPRNG, as 10 symbols of the alphabet.
pub(crate) fn random_symbols() -> Result<String, rand::rngs::SysError> {
    let mut bytes = [0; CHARS];
    SysRng.try_fill_bytes(&mut bytes)?;
    Ok(bytes
        .iter()
        .map(|byte| char::from(ALPHABET[usize::from(byte & 0x1f)]))
        .collect())
}

/// The code a manager reads out to a till: 10 Crockford base32 characters. The first 4 are the
/// handle, which finds the code, and the last 6 are the secret. Only the hash is stored.
pub struct EnrolmentCode(String);

impl EnrolmentCode {
    pub fn generate() -> Result<Self, rand::rngs::SysError> {
        random_symbols().map(Self)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn handle(&self) -> &str {
        &self.0[..HANDLE_CHARS]
    }

    /// What the database stores: the SHA-256 of the handle and the secret together.
    pub fn hash(&self) -> Vec<u8> {
        Sha256::digest(self.0.as_bytes()).to_vec()
    }
}

/// Reads a typed code as Crockford base32 does: any case, no hyphens or spaces, `I` and `L` as `1`,
/// `O` as `0`. None when the result is not 10 symbols of the alphabet.
pub(crate) fn normalise(typed: &str) -> Option<String> {
    let code: String = typed
        .chars()
        .filter(|c| !matches!(c, '-' | ' '))
        .map(|c| match c.to_ascii_uppercase() {
            'I' | 'L' => '1',
            'O' => '0',
            other => other,
        })
        .collect();
    (code.len() == CHARS && code.bytes().all(|byte| ALPHABET.contains(&byte))).then_some(code)
}

/// The handle and the hash a typed code is looked up by. A code of the wrong shape gets the empty
/// handle, which no row holds, and the hash of its text, so it costs the same work as any other.
pub(super) fn lookup(typed: &str) -> (String, Vec<u8>) {
    match normalise(typed) {
        Some(code) => {
            let code = EnrolmentCode(code);
            (code.handle().to_owned(), code.hash())
        }
        None => (String::new(), Sha256::digest(typed.as_bytes()).to_vec()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_generated_code_is_ten_symbols_of_the_alphabet() {
        let code = EnrolmentCode::generate().unwrap();
        assert_eq!(code.as_str().len(), 10);
        assert!(code.as_str().bytes().all(|byte| ALPHABET.contains(&byte)));
        assert_eq!(normalise(code.as_str()).as_deref(), Some(code.as_str()));
        assert_eq!(code.handle(), &code.as_str()[..4]);
    }

    #[test]
    fn a_typed_code_is_read_as_crockford_base32() {
        for typed in ["7K2M9QXB4T", "7k2m-9qxb-4t", " 7K2M 9QXB 4T ", "7K2M9QXB4t"] {
            assert_eq!(normalise(typed).as_deref(), Some("7K2M9QXB4T"), "{typed}");
        }
        assert_eq!(normalise("OIL0-0000-00").as_deref(), Some("0110000000"));
    }

    #[test]
    fn a_typed_code_of_another_shape_is_refused() {
        for typed in [
            "",
            "7K2M9QXB4",
            "7K2M9QXB4T7",
            "7K2M9QXB4U",
            "7K2M9QXB4!",
            "７K2M9QXB4T",
        ] {
            assert_eq!(normalise(typed), None, "{typed}");
        }
    }

    #[test]
    fn the_lookup_of_a_wrong_shape_has_no_handle() {
        let (handle, hash) = lookup("nonsense");
        assert_eq!(handle, "");
        assert_eq!(hash.len(), 32);
        let (handle, hash) = lookup("7k2m-9qxb-4t");
        assert_eq!(handle, "7K2M");
        assert_eq!(hash, Sha256::digest(b"7K2M9QXB4T").to_vec());
    }
}
