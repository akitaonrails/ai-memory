//! What `ai-memory redact` looks for in stored text: whatever the current
//! rules match, or one value the operator already knows leaked.

use crate::sanitize::{Sanitizer, json_escape_at};

/// Shown in place of text that cannot be printed because it holds the value.
const MASK: &str = "[REDACTED]";

/// What a redaction pass searches stored text for.
#[derive(Debug, Clone)]
pub enum RedactionTarget {
    /// Anything the sanitizer would redact today.
    Rules(Sanitizer),
    /// One known value, also when JSON-escaped or URL-encoded.
    Value(SecretNeedle),
}

impl RedactionTarget {
    /// Whether `text` holds something to redact.
    #[must_use]
    pub fn matches(&self, text: &str) -> bool {
        match self {
            Self::Rules(sanitizer) => sanitizer.detects(text),
            Self::Value(needle) => needle.found_in(text),
        }
    }

    /// `text` made safe to print in a report.
    #[must_use]
    pub fn mask(&self, text: &str) -> String {
        match self {
            Self::Rules(sanitizer) => sanitizer.scrub(text),
            Self::Value(needle) => needle.mask(text),
        }
    }
}

/// Why a value cannot be searched for. Never carries the value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SecretNeedleError {
    /// Too short to search for, or only whitespace.
    #[error(
        "the value must be at least {} bytes and not blank",
        SecretNeedle::MIN_BYTES
    )]
    TooShort,
    /// Longer than [`SecretNeedle::MAX_BYTES`].
    #[error("the value must be at most {} bytes", SecretNeedle::MAX_BYTES)]
    TooLong,
}

/// A leaked value to search for. `Debug` never prints it.
#[derive(Clone)]
pub struct SecretNeedle(String);

impl std::fmt::Debug for SecretNeedle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SecretNeedle(..)")
    }
}

impl SecretNeedle {
    /// Shorter values would match ordinary text everywhere.
    const MIN_BYTES: usize = 4;
    /// Room for a multi-line key while bounding the request.
    pub const MAX_BYTES: usize = 16 * 1024;

    /// Accept `value` as something to search for.
    ///
    /// # Errors
    /// Returns [`SecretNeedleError`] when it is blank or out of bounds.
    pub fn new(value: &str) -> Result<Self, SecretNeedleError> {
        if value.len() < Self::MIN_BYTES || value.trim().is_empty() {
            return Err(SecretNeedleError::TooShort);
        }
        if value.len() > Self::MAX_BYTES {
            return Err(SecretNeedleError::TooLong);
        }
        Ok(Self(value.to_owned()))
    }

    // The stored text is decoded rather than the value encoded: encoders
    // disagree on which characters to escape and on hex case.
    fn found_in(&self, text: &str) -> bool {
        let found = |haystack: &str| haystack.contains(&self.0);
        if found(text) {
            return true;
        }
        if text.contains('\\') {
            // Twice: a tool result is often JSON inside a JSON string.
            let once = unescape_json(text);
            if found(&once) || found(&unescape_json(&once)) {
                return true;
            }
        }
        if text.contains('%') && found(&percent_decode(text)) {
            return true;
        }
        text.contains('+') && found(&percent_decode(&text.replace('+', " ")))
    }

    fn mask(&self, text: &str) -> String {
        let replaced = text.replace(&self.0, MASK);
        if self.found_in(&replaced) {
            // An encoded form has no span to cut out.
            return MASK.to_owned();
        }
        replaced
    }
}

fn unescape_json(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut index = 0;
    while let Some(c) = text[index..].chars().next() {
        let (decoded, len) = json_escape_at(text.as_bytes(), index).unwrap_or((c, c.len_utf8()));
        out.push(decoded);
        index += len;
    }
    out
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while let Some(&byte) = bytes.get(index) {
        let hex = |at: usize| bytes.get(at).and_then(|b| char::from(*b).to_digit(16));
        match (byte, hex(index + 1), hex(index + 2)) {
            (b'%', Some(high), Some(low)) => {
                out.push((high * 16 + low) as u8);
                index += 3;
            }
            _ => {
                out.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    const VALUE: &str = "p@ss w/rd\"7é";

    fn needle() -> RedactionTarget {
        RedactionTarget::Value(SecretNeedle::new(VALUE).unwrap())
    }

    /// Every encoded form a capture can hold, each as some encoder writes it.
    const ENCODED: &[&str] = &[
        "p@ss w/rd\"7é",
        r#"{"note":"p@ss w/rd\"7é"}"#,
        r#"{"note":"p@ss w\/rd\"7\u00e9"}"#,
        r#"{"output":"{\"note\":\"p@ss w/rd\\\"7é\"}"}"#,
        "redis://u:p%40ss%20w%2Frd%227%C3%A9@host",
        "redis://u:p%40ss%20w%2frd%227%c3%a9@host",
        "q=p%40ss+w%2Frd%227%C3%A9",
        // Only some characters escaped, as `encodeURIComponent` leaves others.
        "p@ss%20w/rd%227é",
    ];

    #[test]
    fn value_is_found_in_every_encoded_form_and_masked_out() {
        for form in ENCODED {
            let text = format!("before {form} after");
            assert!(needle().matches(&text), "{text}");
            let masked = needle().mask(&text);
            assert!(!needle().matches(&masked), "{text} -> {masked}");
            assert!(masked.contains(MASK), "{masked}");
        }
    }

    #[test]
    fn mask_keeps_the_text_around_a_raw_value() {
        let masked = needle().mask(&format!("notes/{VALUE}.md"));
        assert_eq!(masked, "notes/[REDACTED].md");
    }

    #[test]
    fn near_misses_do_not_match_and_are_left_alone() {
        for text in [
            "p@ss w/rd\"7",
            "P@SS W/RD\"7É",
            "p%40ss%20w%2Frd%227",
            "ordinary text",
            "",
        ] {
            assert!(!needle().matches(text), "{text}");
            assert_eq!(needle().mask(text), text);
        }
    }

    #[test]
    fn needle_length_is_bounded_and_debug_hides_the_value() {
        for short in ["", "abc", "      "] {
            assert!(matches!(
                SecretNeedle::new(short),
                Err(SecretNeedleError::TooShort)
            ));
        }
        assert!(SecretNeedle::new("abcd").is_ok());
        assert!(SecretNeedle::new(&"a".repeat(SecretNeedle::MAX_BYTES)).is_ok());
        assert!(matches!(
            SecretNeedle::new(&"a".repeat(SecretNeedle::MAX_BYTES + 1)),
            Err(SecretNeedleError::TooLong)
        ));
        let debug = format!("{:?}", needle());
        assert!(!debug.contains("p@ss"), "{debug}");
    }
}
