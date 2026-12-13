//! Lowercase hexadecimal, as `{:x}` printed a `digest` 0.10 output.
//!
//! Digest output of the `digest` 0.11 generation (`hybrid_array::Array`)
//! has no `LowerHex`. Stored token hashes, content addresses, `ETag` values
//! and `Message-ID` values were written with `{:x}`, so the text this produces
//! must stay byte-for-byte what that printed: two lowercase digits a byte,
//! no separator.

/// `bytes` as lowercase hexadecimal.
#[must_use]
pub fn lower(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(char::from(DIGITS[usize::from(byte >> 4)]));
        out.push(char::from(DIGITS[usize::from(byte & 0x0f)]));
    }
    out
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    use sha2::{Digest as _, Sha256};

    use super::lower;

    #[test]
    fn every_byte_is_two_lowercase_digits() {
        let all: Vec<u8> = (0..=u8::MAX).collect();
        let mut expected = String::new();
        for byte in &all {
            write!(expected, "{byte:02x}").unwrap();
        }
        assert_eq!(lower(&all), expected);
        assert_eq!(lower(&[]), "");
    }

    #[test]
    fn sha256_text_is_unchanged() {
        // FIPS 180-2 appendix B.1, as `{:x}` printed it under sha2 0.10.
        assert_eq!(
            lower(&Sha256::digest(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
