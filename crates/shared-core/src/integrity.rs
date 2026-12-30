//! Small, shared SHA-256 wire-format helpers. No secret material or logging.
pub fn sha256_hex(digest: &[u8; 32]) -> String {
    use std::fmt::Write;
    let mut text = String::with_capacity(64);
    for byte in digest {
        // Writing into a String cannot fail.
        let _ = write!(&mut text, "{byte:02x}");
    }
    text
}

pub fn is_valid_sha256(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    #[test]
    fn canonical_sha256_hex() {
        let expected = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert_eq!(sha256_hex(&Sha256::digest(b"abc").into()), expected);
        assert!(is_valid_sha256(expected));
        assert!(!is_valid_sha256(&expected.to_uppercase()));
        assert!(!is_valid_sha256("short"));
    }
}
