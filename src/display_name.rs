use std::ops::RangeInclusive;

// The blanks of the `display_name` domain in the first migration, which plain btrim and
// char::is_whitespace do not match one for one.
const BLANKS: [char; 19] = [
    '\u{20}', '\u{a0}', '\u{1680}', '\u{2000}', '\u{2001}', '\u{2002}', '\u{2003}', '\u{2004}',
    '\u{2005}', '\u{2006}', '\u{2007}', '\u{2008}', '\u{2009}', '\u{200a}', '\u{200b}', '\u{202f}',
    '\u{205f}', '\u{3000}', '\u{feff}',
];

/// Whether the character is a control character of the `display_name` domain. The separators of a
/// line and a paragraph count as control characters.
pub fn is_control(c: char) -> bool {
    c.is_control() || matches!(c, '\u{2028}' | '\u{2029}')
}

/// Whether the `display_name` domain accepts the text, with `len` as its length in characters:
/// no blank at either end and no control character.
pub fn is_valid(text: &str, len: RangeInclusive<usize>) -> bool {
    let is_blank = |c: char| BLANKS.contains(&c);
    len.contains(&text.chars().count())
        && !text.starts_with(is_blank)
        && !text.ends_with(is_blank)
        && !text.chars().any(is_control)
}
