//! Lowercase hex encoding for digests and other byte strings.
//!
//! `sha2` 0.11 returns a `hybrid_array::Array`, which has no `LowerHex`
//! impl, so `format!("{:x}", digest)` no longer compiles. This helper
//! produces the same two-digits-per-byte lowercase text that 0.10's
//! `GenericArray` formatting did, which every persisted digest (content
//! hashes, event ids, spool names, cache keys) depends on.

/// Encodes `bytes` as lowercase hex, two digits per byte.
#[must_use]
pub fn lower_hex(bytes: impl AsRef<[u8]>) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let bytes = bytes.as_ref();
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(char::from(DIGITS[usize::from(b >> 4)]));
        out.push(char::from(DIGITS[usize::from(b & 0x0f)]));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::lower_hex;

    #[test]
    fn encodes_lowercase_two_digits_per_byte() {
        assert_eq!(lower_hex([]), "");
        assert_eq!(lower_hex([0x00, 0x0f, 0xa0, 0xff]), "000fa0ff");
    }
}
