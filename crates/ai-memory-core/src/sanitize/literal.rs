//! Finding one exact value in the forms ordinary tools write it (#3279).
//!
//! A credential pasted into a prompt is stored as typed, but the same
//! credential in a tool result, a request body or a connection URL is stored
//! escaped. [`literal_spans`] finds the value as written, inside one or two
//! layers of JSON string escapes, percent-encoded (whole or in part, hex in
//! either case) and with `+` for a space, and returns the bytes of the stored
//! text each copy covers. Base64, a split value and any other transformation
//! are not recognized.

use super::json_escape_at;

/// JSON string layers looked through: a tool result stored as JSON, and JSON
/// text quoted inside it.
const JSON_LAYERS: usize = 2;

/// `text` with one more layer of JSON string escapes decoded, and where in
/// the stored text each byte of it starts.
struct View {
    text: String,
    /// One entry per byte of `text`, plus the end of the stored text, so the
    /// end of a match is the start of what follows it.
    origin: Vec<usize>,
}

impl View {
    /// `None` when `text` holds no escape, so the view would be the same.
    fn decode(text: &str, origin: impl Fn(usize) -> usize) -> Option<Self> {
        if !text.contains('\\') {
            return None;
        }
        let mut view = Self {
            text: String::with_capacity(text.len()),
            origin: Vec::with_capacity(text.len() + 1),
        };
        let mut index = 0;
        while let Some(c) = text[index..].chars().next() {
            let (decoded, len) =
                json_escape_at(text.as_bytes(), index).unwrap_or((c, c.len_utf8()));
            view.text.push(decoded);
            view.origin
                .extend(std::iter::repeat_n(origin(index), decoded.len_utf8()));
            index += len;
        }
        view.origin.push(origin(index));
        Some(view)
    }
}

/// The spans of `text` that hold `value`, in every form the module names.
/// Spans from different layers can overlap.
pub(super) fn literal_spans(text: &str, value: &str) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    find_in_layer(text, value, |at| at, &mut spans);
    let mut view = View::decode(text, |at| at);
    for _ in 0..JSON_LAYERS {
        let Some(layer) = view else { break };
        find_in_layer(&layer.text, value, |at| layer.origin[at], &mut spans);
        view = View::decode(&layer.text, |at| layer.origin[at]);
    }
    spans
}

/// Every copy of `value` in one layer, its ends mapped back by `origin`.
fn find_in_layer(
    text: &str,
    value: &str,
    origin: impl Fn(usize) -> usize,
    spans: &mut Vec<(usize, usize)>,
) {
    if !text.contains(['%', '+']) {
        spans.extend(
            text.match_indices(value)
                .map(|(start, found)| (origin(start), origin(start + found.len()))),
        );
        return;
    }
    let mut start = 0;
    let mut readings = Readings::default();
    while start < text.len() {
        match readings.end_of(text.as_bytes(), start, value.as_bytes()) {
            Some(end) => {
                spans.push((origin(start), origin(end)));
                start = end;
            }
            None => start += 1,
        }
    }
}

/// The positions the search has reached in the text. A `%` in the value can
/// stand for itself or be written `%25`, so more than one reading can be open
/// at once. They differ in length and only survive while the text supports
/// both, so the set stays tiny. Kept between starts to reuse its buffers.
#[derive(Default)]
struct Readings {
    at: Vec<usize>,
    next: Vec<usize>,
}

impl Readings {
    /// Where `value` ends if it starts at `text[start]`, each of its bytes
    /// written as itself, as `%XX`, or as `+` for a space.
    fn end_of(&mut self, text: &[u8], start: usize, value: &[u8]) -> Option<usize> {
        self.at.clear();
        self.at.push(start);
        for &want in value {
            self.next.clear();
            for &at in &self.at {
                let raw = text.get(at).copied();
                if raw == Some(want) || (want == b' ' && raw == Some(b'+')) {
                    self.next.push(at + 1);
                }
                if raw == Some(b'%') && percent_byte(text, at) == Some(want) {
                    self.next.push(at + 3);
                }
            }
            self.next.sort_unstable();
            self.next.dedup();
            std::mem::swap(&mut self.at, &mut self.next);
            if self.at.is_empty() {
                return None;
            }
        }
        self.at.last().copied()
    }
}

/// The byte `%XX` at `text[at..]` stands for.
fn percent_byte(text: &[u8], at: usize) -> Option<u8> {
    let hex = |at: usize| char::from(*text.get(at)?).to_digit(16);
    u8::try_from(hex(at + 1)? * 16 + hex(at + 2)?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const VALUE: &str = "p@ss w/rd\"7é";

    /// `text` with every found span replaced by `#`.
    fn cut(text: &str, value: &str) -> String {
        let mut out = text.to_string();
        let mut spans = literal_spans(text, value);
        spans.sort_unstable();
        spans.dedup();
        for (start, end) in spans.into_iter().rev() {
            out.replace_range(start..end, "#");
        }
        out
    }

    #[test]
    fn every_encoded_form_is_found_and_cut_out_whole() {
        for (text, want) in [
            ("a p@ss w/rd\"7é b", "a # b"),
            (r#"{"note":"p@ss w/rd\"7é"}"#, r##"{"note":"#"}"##),
            (r#"{"note":"p@ss w\/rd\"7\u00e9"}"#, r##"{"note":"#"}"##),
            (r#"{"note":"p@ss w\/rd\"7\u00E9."}"#, r##"{"note":"#."}"##),
            (
                r#"{"output":"{\"note\":\"p@ss w/rd\\\"7é\"}"}"#,
                r##"{"output":"{\"note\":\"#\"}"}"##,
            ),
            (
                r#"{"output":"{\"note\":\"p@ss w\\/rd\\\"7\\u00e9\"}"}"#,
                r##"{"output":"{\"note\":\"#\"}"}"##,
            ),
            (
                "redis://u:p%40ss%20w%2Frd%227%C3%A9@host",
                "redis://u:#@host",
            ),
            (
                "redis://u:p%40ss%20w%2frd%227%c3%a9@host",
                "redis://u:#@host",
            ),
            ("q=p%40ss+w%2Frd%227%C3%A9&x=1", "q=#&x=1"),
            // `encodeURIComponent` leaves some characters as they are.
            ("p@ss%20w/rd%227é", "#"),
            // A URL inside a JSON string.
            (
                r#"{"u":"redis:\/\/u:p%40ss%20w%2Frd%227%C3%A9@h"}"#,
                r##"{"u":"redis:\/\/u:#@h"}"##,
            ),
        ] {
            assert_eq!(cut(text, VALUE), want, "{text}");
        }
    }

    #[test]
    fn a_value_of_percent_signs_plus_signs_or_backslashes_is_matched_as_itself() {
        for (text, value, want) in [
            ("x 100%25ab+cd y", "100%25ab+cd", "x # y"),
            ("x 100%2525ab%2Bcd y", "100%25ab+cd", "x # y"),
            (r"x C:\new\table y", r"C:\new\table", "x # y"),
            (
                r#"{"p":"C:\\new\\table"}"#,
                r"C:\new\table",
                r##"{"p":"#"}"##,
            ),
        ] {
            assert_eq!(cut(text, value), want, "{text}");
        }
    }

    #[test]
    fn a_near_miss_is_left_alone() {
        for text in [
            "p@ss w/rd\"7",
            "P@SS W/RD\"7É",
            "p%40ss%20w%2Frd%227",
            "p%40ss%20w%2Frd%227%C3",
            "p%4",
            "ordinary text, 100% + more \\ text \\u00",
            "",
        ] {
            assert!(literal_spans(text, VALUE).is_empty(), "{text}");
        }
    }

    /// A `%` with two readings must not double the work at each one: this
    /// would never return if it did.
    #[test]
    fn many_readings_of_one_text_stay_cheap() {
        let value = format!("{}x", "%25".repeat(300));
        let text = "%25".repeat(2000);
        assert!(literal_spans(&text, &value).is_empty());
        assert_eq!(literal_spans(&format!("{text}x"), &value).len(), 1);
    }
}
