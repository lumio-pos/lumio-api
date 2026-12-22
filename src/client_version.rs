use std::sync::Arc;

// Four parts of nine digits each fit a u32, so no value overflows.
const MAX_PARTS: usize = 4;
const MAX_DIGITS: usize = 9;

/// The version of an app as a dotted number such as `1.4.2`: 1 to 4 parts of 1 to 9 digits. Parts
/// are compared as numbers and a missing part is 0, so `1.4` equals `1.4.0`. A suffix such as
/// `-beta` is not a version, because it has no order that every app would agree on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClientVersion {
    text: Arc<str>,
    parts: [u32; MAX_PARTS],
}

impl ClientVersion {
    /// The longest text `parse` accepts: all the digits and the dots between the parts.
    pub const MAX_LEN: usize = MAX_PARTS * MAX_DIGITS + MAX_PARTS - 1;

    pub fn parse(text: &str) -> Option<Self> {
        let mut parts = [0; MAX_PARTS];
        for (count, part) in text.split('.').enumerate() {
            if count == MAX_PARTS
                || part.is_empty()
                || part.len() > MAX_DIGITS
                || !part.bytes().all(|byte| byte.is_ascii_digit())
            {
                return None;
            }
            parts[count] = part.parse().ok()?;
        }
        Some(Self {
            text: Arc::from(text),
            parts,
        })
    }

    /// The text as it was written, so the server echoes a configured value unchanged.
    pub fn as_str(&self) -> &str {
        &self.text
    }

    pub fn is_below(&self, minimum: &Self) -> bool {
        self.parts < minimum.parts
    }
}

/// Every version is at least this one, so no app is asked to update.
impl Default for ClientVersion {
    fn default() -> Self {
        Self {
            text: Arc::from("0"),
            parts: [0; MAX_PARTS],
        }
    }
}

/// The lowest version the server asks of each cashier app. An app below it gets `updateRequired`.
#[derive(Clone, Debug, Default)]
pub struct MinVersions {
    pub cashier_android: ClientVersion,
    pub cashier_desktop: ClientVersion,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn version(text: &str) -> ClientVersion {
        ClientVersion::parse(text).unwrap()
    }

    #[test]
    fn a_version_has_one_to_four_numeric_parts() {
        for text in [
            "0",
            "1",
            "1.4",
            "1.4.2",
            "1.4.2.1",
            "999999999.0.0.0",
            "01.2",
        ] {
            assert!(ClientVersion::parse(text).is_some(), "{text}");
        }
        for text in [
            "",
            ".",
            "1.",
            ".1",
            "1..2",
            "1.2.3.4.5",
            "1.2.3-beta",
            "v1",
            "1.a",
            "1000000000",
            "-1",
            "+1",
            " 1",
            "1 ",
            "1.2 ",
        ] {
            assert!(ClientVersion::parse(text).is_none(), "{text:?}");
        }
    }

    #[test]
    fn parts_are_compared_as_numbers_and_a_missing_part_is_zero() {
        assert!(version("1.9").is_below(&version("1.10")));
        assert!(version("1.4").is_below(&version("1.4.1")));
        assert!(!version("1.4").is_below(&version("1.4.0")));
        assert!(!version("1.4.0.0").is_below(&version("1.4")));
        assert!(!version("2").is_below(&version("1.99.99")));
        assert!(!version("0").is_below(&ClientVersion::default()));
    }

    #[test]
    fn the_text_is_kept_as_written() {
        assert_eq!(version("1.04.2").as_str(), "1.04.2");
        assert_eq!(ClientVersion::default().as_str(), "0");
    }
}
