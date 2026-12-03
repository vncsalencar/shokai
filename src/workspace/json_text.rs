//! JSON laid out again by its whitespace alone. Strings, numbers and keys
//! are copied byte for byte, so `1.10` stays `1.10`, a 20-digit id keeps
//! every digit and keys keep their order, none of which decoding the text
//! and encoding it again would promise.

use std::fmt;

/// How a document is laid out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layout {
    /// A key or an item a line, indented two spaces a level.
    Pretty,
    /// No whitespace at all: `{"a":1,"b":[1,2]}`.
    Compact,
    /// One line with a space after each `:` and `,`, the way Postgres and
    /// MySQL print `jsonb` and `json`: `{"a": 1, "b": [1, 2]}`.
    Spaced,
}

/// Where a text stops being JSON, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JsonError {
    /// From 1, in characters.
    pub line: usize,
    pub column: usize,
    pub message: &'static str,
}

impl fmt::Display for JsonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Line {}, column {}: {}",
            self.line, self.column, self.message
        )
    }
}

/// The document laid out as `layout` says, or where it isn't JSON.
pub fn reformat(text: &str, layout: Layout) -> Result<String, JsonError> {
    walk(text, Some(layout))
}

pub fn validate(text: &str) -> Result<(), JsonError> {
    walk(text, None).map(|_| ())
}

/// Whether the text is a JSON object or array, the values worth a JSON
/// editor. A bare string or number is JSON too, but nobody needs help with
/// one.
pub fn is_document(text: &str) -> bool {
    let trimmed = text.trim_start();
    (trimmed.starts_with('{') || trimmed.starts_with('[')) && validate(text).is_ok()
}

/// Whether two texts are the same document, whatever their whitespace.
pub fn same_document(a: &str, b: &str) -> bool {
    match (reformat(a, Layout::Compact), reformat(b, Layout::Compact)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// The one-line layout a text is already in: spaced if laying it out spaced
/// changes nothing, compact otherwise.
pub fn one_line_layout(text: &str) -> Layout {
    match reformat(text, Layout::Spaced) {
        Ok(spaced) if spaced == text => Layout::Spaced,
        _ => Layout::Compact,
    }
}

/// What may come next.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Expect {
    /// A value: the document, a property's, or an array's item after a comma.
    Value {
        item: bool,
    },
    /// An array's first item, or its end.
    FirstItem,
    /// A property's name after a comma.
    Key,
    /// An object's first property, or its end.
    FirstKey,
    Colon,
    /// A comma or the end of the container.
    Next,
    End,
}

struct Frame {
    close: u8,
}

/// Checks the text as JSON, and with a layout, writes it out laid out so.
/// Containers are tracked on a stack rather than by recursion, so however
/// deep a document nests it can't overflow the thread's stack.
fn walk(text: &str, layout: Option<Layout>) -> Result<String, JsonError> {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(if layout.is_some() {
        text.len() + text.len() / 4
    } else {
        0
    });
    let mut stack: Vec<Frame> = Vec::new();
    let mut expect = Expect::Value { item: false };
    let mut at = 0;
    let fail = |at: usize, message: &'static str| Err(error_at(text, at, message));

    loop {
        at = skip_whitespace(bytes, at);
        if expect == Expect::End {
            if at == bytes.len() {
                return Ok(out);
            }
            return fail(at, "there is more text after the end of the document");
        }
        let Some(&byte) = bytes.get(at) else {
            let message = if expect == (Expect::Value { item: false }) && stack.is_empty() {
                "the value is empty"
            } else {
                "the document ends too soon"
            };
            return fail(at, message);
        };

        match expect {
            Expect::Colon => {
                if byte != b':' {
                    return fail(at, "expected ':' after the property name");
                }
                if let Some(layout) = layout {
                    out.push(':');
                    if layout != Layout::Compact {
                        out.push(' ');
                    }
                }
                at += 1;
                expect = Expect::Value { item: false };
                continue;
            }
            Expect::Next => {
                let close = stack.last().map_or(b'}', |frame| frame.close);
                if byte == b',' {
                    if let Some(layout) = layout {
                        out.push(',');
                        if layout == Layout::Spaced {
                            out.push(' ');
                        }
                    }
                    at += 1;
                    expect = if close == b'}' {
                        Expect::Key
                    } else {
                        Expect::Value { item: true }
                    };
                    continue;
                }
                if byte != close {
                    return fail(
                        at,
                        if close == b'}' {
                            "expected ',' or '}'"
                        } else {
                            "expected ',' or ']'"
                        },
                    );
                }
                stack.pop();
                if layout == Some(Layout::Pretty) {
                    new_line(&mut out, stack.len());
                }
                if layout.is_some() {
                    out.push(close as char);
                }
                at += 1;
                expect = after_value(&stack);
                continue;
            }
            Expect::FirstItem | Expect::FirstKey if byte == b']' || byte == b'}' => {
                let close = stack.last().map_or(b'}', |frame| frame.close);
                if byte != close {
                    return fail(at, "this bracket doesn't close the one that is open");
                }
                stack.pop();
                if layout.is_some() {
                    out.push(close as char);
                }
                at += 1;
                expect = after_value(&stack);
                continue;
            }
            Expect::FirstKey | Expect::Key => {
                if byte != b'"' {
                    return fail(at, "expected a property name in double quotes");
                }
                if layout == Some(Layout::Pretty) {
                    new_line(&mut out, stack.len());
                }
                let end = string_end(text, at)?;
                if layout.is_some() {
                    out.push_str(&text[at..end]);
                }
                at = end;
                expect = Expect::Colon;
                continue;
            }
            Expect::Value { item: true } | Expect::FirstItem => {
                if layout == Some(Layout::Pretty) {
                    new_line(&mut out, stack.len());
                }
            }
            Expect::Value { item: false } | Expect::End => {}
        }

        // A value starts here.
        match byte {
            b'{' | b'[' => {
                if layout.is_some() {
                    out.push(byte as char);
                }
                let close = if byte == b'{' { b'}' } else { b']' };
                stack.push(Frame { close });
                at += 1;
                expect = if close == b'}' {
                    Expect::FirstKey
                } else {
                    Expect::FirstItem
                };
            }
            b'"' => {
                let end = string_end(text, at)?;
                if layout.is_some() {
                    out.push_str(&text[at..end]);
                }
                at = end;
                expect = after_value(&stack);
            }
            b'-' | b'0'..=b'9' => {
                let end =
                    number_end(bytes, at).ok_or_else(|| error_at(text, at, "invalid number"))?;
                if layout.is_some() {
                    out.push_str(&text[at..end]);
                }
                at = end;
                expect = after_value(&stack);
            }
            _ => {
                let Some(word) = ["true", "false", "null"]
                    .into_iter()
                    .find(|word| bytes[at..].starts_with(word.as_bytes()))
                else {
                    return fail(at, "expected a value");
                };
                if layout.is_some() {
                    out.push_str(word);
                }
                at += word.len();
                expect = after_value(&stack);
            }
        }
    }
}

fn after_value(stack: &[Frame]) -> Expect {
    if stack.is_empty() {
        Expect::End
    } else {
        Expect::Next
    }
}

fn new_line(out: &mut String, depth: usize) {
    out.push('\n');
    for _ in 0..depth {
        out.push_str("  ");
    }
}

fn skip_whitespace(bytes: &[u8], mut at: usize) -> usize {
    while at < bytes.len() && matches!(bytes[at], b' ' | b'\t' | b'\n' | b'\r') {
        at += 1;
    }
    at
}

/// Where the string starting at `start`, on its opening quote, ends: just
/// past its closing quote.
fn string_end(text: &str, start: usize) -> Result<usize, JsonError> {
    let bytes = text.as_bytes();
    let mut at = start + 1;
    loop {
        let Some(&byte) = bytes.get(at) else {
            return Err(error_at(text, start, "this string is never closed"));
        };
        match byte {
            b'"' => return Ok(at + 1),
            b'\\' => match bytes.get(at + 1) {
                Some(b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't') => at += 2,
                Some(b'u')
                    if bytes
                        .get(at + 2..at + 6)
                        .is_some_and(|hex| hex.iter().all(u8::is_ascii_hexdigit)) =>
                {
                    at += 6
                }
                _ => return Err(error_at(text, at, "invalid escape in a string")),
            },
            0x00..=0x1f => {
                return Err(error_at(
                    text,
                    at,
                    "a string can't hold a line break or tab as it is; write \\n or \\t",
                ));
            }
            _ => at += 1,
        }
    }
}

/// Where the number starting at `start` ends, if it is a number as JSON
/// writes them: no leading zeros, no bare dot, no `+`.
fn number_end(bytes: &[u8], start: usize) -> Option<usize> {
    let digits = |at: usize| {
        let mut end = at;
        while end < bytes.len() && bytes[end].is_ascii_digit() {
            end += 1;
        }
        (end > at).then_some(end)
    };
    let mut at = start;
    if bytes.get(at) == Some(&b'-') {
        at += 1;
    }
    at = match bytes.get(at) {
        Some(b'0') => at + 1,
        Some(b'1'..=b'9') => digits(at)?,
        _ => return None,
    };
    if bytes.get(at) == Some(&b'.') {
        at = digits(at + 1)?;
    }
    if matches!(bytes.get(at), Some(b'e' | b'E')) {
        at += 1;
        if matches!(bytes.get(at), Some(b'+' | b'-')) {
            at += 1;
        }
        at = digits(at)?;
    }
    Some(at)
}

fn error_at(text: &str, at: usize, message: &'static str) -> JsonError {
    let before = &text[..at.min(text.len())];
    let line_start = before.rfind('\n').map_or(0, |ix| ix + 1);
    JsonError {
        line: before.matches('\n').count() + 1,
        column: before[line_start..].chars().count() + 1,
        message,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pretty_indents_each_level() {
        let text = r#"{"a":1,"b":[true,null,{"c":"d"}],"e":{}}"#;
        assert_eq!(
            reformat(text, Layout::Pretty).unwrap(),
            "{\n  \"a\": 1,\n  \"b\": [\n    true,\n    null,\n    {\n      \"c\": \"d\"\n    }\n  ],\n  \"e\": {}\n}"
        );
    }

    #[test]
    fn compact_and_spaced_are_one_line() {
        let text = "{ \"a\" : 1 ,\n \"b\" : [ 1 , 2 ] }";
        assert_eq!(
            reformat(text, Layout::Compact).unwrap(),
            r#"{"a":1,"b":[1,2]}"#
        );
        assert_eq!(
            reformat(text, Layout::Spaced).unwrap(),
            r#"{"a": 1, "b": [1, 2]}"#
        );
    }

    #[test]
    fn empty_containers_stay_on_one_line() {
        assert_eq!(reformat("[ ]", Layout::Pretty).unwrap(), "[]");
        assert_eq!(reformat("{\n}", Layout::Pretty).unwrap(), "{}");
        assert_eq!(
            reformat("[[],{}]", Layout::Pretty).unwrap(),
            "[\n  [],\n  {}\n]"
        );
    }

    #[test]
    fn numbers_and_strings_are_copied_as_written() {
        let text = r#"{"price":1.10,"id":123456789012345678901234567890,"big":1E400,"s":"a\"{}[],:\u00e9 é"}"#;
        let pretty = reformat(text, Layout::Pretty).unwrap();
        assert!(pretty.contains("1.10"));
        assert!(pretty.contains("123456789012345678901234567890"));
        assert!(pretty.contains("1E400"));
        assert!(pretty.contains(r#""a\"{}[],:\u00e9 é""#));
        assert_eq!(reformat(&pretty, Layout::Compact).unwrap(), text);
    }

    #[test]
    fn keys_keep_their_order() {
        let text = r#"{"z":1,"a":2,"m":3}"#;
        assert_eq!(reformat(text, Layout::Compact).unwrap(), text);
    }

    #[test]
    fn scalars_are_documents_too() {
        assert_eq!(reformat("  42 ", Layout::Pretty).unwrap(), "42");
        assert_eq!(reformat("\"x\"", Layout::Compact).unwrap(), "\"x\"");
        assert_eq!(reformat("null", Layout::Spaced).unwrap(), "null");
        assert!(!is_document("42"));
        assert!(is_document(" [1]"));
        assert!(!is_document("{nope}"));
    }

    #[test]
    fn errors_say_where() {
        let error = validate("{\n  \"a\": 1\n  \"b\": 2\n}").unwrap_err();
        assert_eq!((error.line, error.column), (3, 3));
        assert_eq!(error.message, "expected ',' or '}'");

        let error = validate("[1, 2").unwrap_err();
        assert_eq!(error.message, "the document ends too soon");

        let error = validate("{\"é\": x}").unwrap_err();
        assert_eq!((error.line, error.column), (1, 7));
        assert_eq!(error.message, "expected a value");

        assert_eq!(validate("").unwrap_err().message, "the value is empty");
        assert_eq!(
            validate("{} x").unwrap_err().message,
            "there is more text after the end of the document"
        );
    }

    #[test]
    fn rejects_what_json_does_not_allow() {
        for text in [
            "{a: 1}",
            "[1,]",
            "{\"a\":1,}",
            "[01]",
            "[1.]",
            "[.5]",
            "[+1]",
            "[1e]",
            "[\"\\x\"]",
            "[\"\\u12\"]",
            "[\"a\tb\"]",
            "[\"open",
            "[}",
            "{]",
            "nul",
            "truex",
            "'a'",
        ] {
            assert!(validate(text).is_err(), "{text} should be rejected");
        }
        for text in [
            "-0",
            "0.5e-3",
            "1E+2",
            "\"\\u00FF\\n\"",
            "[[[[]]]]",
            " \r\n\t{} ",
        ] {
            assert!(validate(text).is_ok(), "{text} should be accepted");
        }
    }

    #[test]
    fn deep_nesting_does_not_overflow() {
        let depth = 200_000;
        let text = "[".repeat(depth) + &"]".repeat(depth);
        assert!(validate(&text).is_ok());
    }

    #[test]
    fn same_document_ignores_whitespace_only() {
        assert!(same_document(
            r#"{"a": [1, 2]}"#,
            "{\n  \"a\": [\n    1,\n    2\n  ]\n}"
        ));
        assert!(!same_document(r#"{"a": 1.0}"#, r#"{"a": 1}"#));
        assert!(!same_document(r#"{"a": 1, "b": 2}"#, r#"{"b": 2, "a": 1}"#));
        assert!(!same_document("{bad", "{bad"));
    }

    #[test]
    fn one_line_layout_tells_spaced_from_compact() {
        assert_eq!(one_line_layout(r#"{"a": 1, "b": [1, 2]}"#), Layout::Spaced);
        assert_eq!(one_line_layout(r#"{"a":1,"b":[1,2]}"#), Layout::Compact);
        // Neither exactly: compact is the safer guess.
        assert_eq!(one_line_layout(r#"{"a" : 1}"#), Layout::Compact);
    }
}
