use rand::{TryRng, rngs::SysRng};

const EMAIL_LEN: std::ops::RangeInclusive<usize> = 3..=254;
const LOCAL_LEN: std::ops::RangeInclusive<usize> = 1..=64;
const LABEL_LEN: std::ops::RangeInclusive<usize> = 1..=63;
// The punctuation RFC 5322 allows in an unquoted local part, next to letters and digits.
const LOCAL_SYMBOLS: &str = "!#$%&'*+/=?^_`{|}~-";
const PASSWORD_LEN: std::ops::RangeInclusive<usize> = 8..=128;
const BUSINESS_NAME_LEN: std::ops::RangeInclusive<usize> = 1..=100;
const CODE_DIGITS: usize = 6;
const CODE_VALUES: u32 = 1_000_000;

// The blanks of the `display_name` domain in the first migration, which plain btrim and
// char::is_whitespace do not match one for one.
const BLANKS: [char; 19] = [
    '\u{20}', '\u{a0}', '\u{1680}', '\u{2000}', '\u{2001}', '\u{2002}', '\u{2003}', '\u{2004}',
    '\u{2005}', '\u{2006}', '\u{2007}', '\u{2008}', '\u{2009}', '\u{200a}', '\u{200b}', '\u{202f}',
    '\u{205f}', '\u{3000}', '\u{feff}',
];

/// A plain address `local@domain`, trimmed and lowercased. The address reaches a mail service, so
/// only the common shape is accepted: no quoted local part, no comment, no IP literal and no
/// internationalised name.
#[derive(Debug)]
pub struct Email(String);

impl Email {
    pub fn parse(raw: &str) -> Option<Self> {
        // ASCII only, so Rust's lowercase and PostgreSQL's lower() agree on every address.
        let email = raw.trim().to_ascii_lowercase();
        let shape_ok = email
            .split_once('@')
            .is_some_and(|(local, domain)| is_local_part(local) && is_domain(domain));
        (EMAIL_LEN.contains(&email.len()) && shape_ok).then_some(Self(email))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

// A dot-atom: atoms of letters, digits and symbols, with dots only between them.
fn is_local_part(local: &str) -> bool {
    LOCAL_LEN.contains(&local.len())
        && local.split('.').all(|atom| {
            !atom.is_empty()
                && atom
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || LOCAL_SYMBOLS.contains(c))
        })
}

// Two or more labels of letters, digits and hyphens, none starting or ending with a hyphen.
fn is_domain(domain: &str) -> bool {
    domain.contains('.')
        && domain.split('.').all(|label| {
            LABEL_LEN.contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        })
}

/// A password of 8 to 128 characters. It has no `Debug`, so no log line can print it.
pub struct Password(String);

impl Password {
    pub fn parse(raw: String) -> Option<Self> {
        PASSWORD_LEN
            .contains(&raw.chars().count())
            .then_some(Self(raw))
    }

    pub fn as_bytes(&self) -> &[u8] {
        self.0.as_bytes()
    }
}

/// A tenant name: 1 to 100 characters, no blank at either end and no control character, which is
/// what the `display_name` domain accepts.
#[derive(Debug)]
pub struct BusinessName(String);

impl BusinessName {
    pub fn parse(raw: String) -> Option<Self> {
        let is_blank = |c: char| BLANKS.contains(&c);
        let is_control = |c: char| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}');
        let ok = BUSINESS_NAME_LEN.contains(&raw.chars().count())
            && !raw.starts_with(is_blank)
            && !raw.ends_with(is_blank)
            && !raw.chars().any(is_control);
        ok.then_some(Self(raw))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The 6 digits mailed to an address. It has no `Debug`, so no log line can print it.
pub struct RegistrationCode(String);

impl RegistrationCode {
    /// Uniform over 000000 to 999999, from the operating system's CSPRNG.
    pub fn generate() -> Result<Self, rand::rngs::SysError> {
        // Values from the top of the u32 range are dropped, so the modulo does not favour any digit.
        let limit = u32::MAX - u32::MAX % CODE_VALUES;
        let value = loop {
            let value = SysRng.try_next_u32()?;
            if value < limit {
                break value % CODE_VALUES;
            }
        };
        Ok(Self(format!("{value:0CODE_DIGITS$}")))
    }

    pub fn parse(raw: &str) -> Option<Self> {
        (raw.len() == CODE_DIGITS && raw.bytes().all(|byte| byte.is_ascii_digit()))
            .then(|| Self(raw.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}
