// The CSV file of `exportReport` (RFC 4180): comma between cells, CRLF after every record, and a
// cell quoted when it holds a comma, a double quote or a line break, or has the guard against a
// formula. Written by hand, because the file has two fixed shapes and no crate is needed.

/// The byte order mark of UTF-8. Excel on Windows reads a file with no mark in the ANSI code page
/// of the machine, which garbles a name with a character outside it, so the file starts with it.
pub(super) const BYTE_ORDER_MARK: &str = "\u{feff}";

/// One cell of a record.
pub(super) enum Cell<'a> {
    /// Text the user or a till typed, or an id or a date. It is made safe for a spreadsheet.
    Text(&'a str),
    /// A whole number, written as it is. A spreadsheet reads a leading `-` here as a sign.
    Number(i64),
    /// A decimal number that the server made, written as it is, like `Number`.
    Decimal(&'a str),
}

/// Writes one record and its CRLF.
pub(super) fn record(out: &mut String, cells: &[Cell<'_>]) {
    for (index, cell) in cells.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        match cell {
            Cell::Text(text) => text_cell(out, text),
            Cell::Number(number) => out.push_str(&number.to_string()),
            Cell::Decimal(text) => out.push_str(text),
        }
    }
    out.push_str("\r\n");
}

// A spreadsheet runs a cell that starts with one of these as a formula, and the item names come
// from the tills (OWASP, "CSV injection"). A single quote in front, with the whole cell quoted,
// is the guard that OWASP gives. A name that starts with one of these is changed by the quote.
fn is_formula_start(character: char) -> bool {
    matches!(character, '=' | '+' | '-' | '@' | '\t' | '\r')
}

fn text_cell(out: &mut String, text: &str) {
    let guard = text.starts_with(is_formula_start);
    let needs_quotes = guard || text.contains([',', '"', '\r', '\n']);
    if needs_quotes {
        out.push('"');
    }
    if guard {
        out.push('\'');
    }
    for character in text.chars() {
        if character == '"' {
            out.push('"');
        }
        out.push(character);
    }
    if needs_quotes {
        out.push('"');
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn written(cells: &[Cell<'_>]) -> String {
        let mut out = String::new();
        record(&mut out, cells);
        out
    }

    #[test]
    fn a_record_ends_with_a_crlf_and_separates_cells_with_commas() {
        assert_eq!(
            written(&[Cell::Text("a"), Cell::Number(-5000), Cell::Number(0)]),
            "a,-5000,0\r\n"
        );
    }

    #[test]
    fn a_cell_with_a_comma_a_quote_or_a_line_break_is_quoted_and_the_quotes_doubled() {
        assert_eq!(written(&[Cell::Text("Es, kopi")]), "\"Es, kopi\"\r\n");
        assert_eq!(written(&[Cell::Text("a \"b\"")]), "\"a \"\"b\"\"\"\r\n");
        assert_eq!(written(&[Cell::Text("a\nb")]), "\"a\nb\"\r\n");
        assert_eq!(written(&[Cell::Text("a\rb")]), "\"a\rb\"\r\n");
        assert_eq!(written(&[Cell::Text("")]), "\r\n");
    }

    #[test]
    fn a_text_that_starts_like_a_formula_gets_a_quote_in_front_and_is_quoted() {
        for (text, cell) in [
            ("=SUM(A1)", "\"'=SUM(A1)\""),
            ("+1", "\"'+1\""),
            ("-1", "\"'-1\""),
            ("@home", "\"'@home\""),
            ("\tx", "\"'\tx\""),
        ] {
            assert_eq!(written(&[Cell::Text(text)]), format!("{cell}\r\n"));
        }
        assert_eq!(written(&[Cell::Text("=1,2")]), "\"'=1,2\"\r\n");
        assert_eq!(written(&[Cell::Text("a=b")]), "a=b\r\n");
        assert_eq!(written(&[Cell::Text("\rx")]), "\"'\rx\"\r\n");
    }

    #[test]
    fn a_number_is_never_guarded() {
        assert_eq!(written(&[Cell::Number(-1)]), "-1\r\n");
        assert_eq!(written(&[Cell::Decimal("-700.5")]), "-700.5\r\n");
    }
}
