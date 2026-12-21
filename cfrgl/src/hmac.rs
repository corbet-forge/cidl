//! Webhook signatures: HMAC-SHA256 over the raw body and a constant-time comparison.
use sha2::{Digest, Sha256};

/// HMAC-SHA256 (RFC 2104) built on the SHA-256 the crate already depends on.
pub fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    const BLOCK: usize = 64;
    let mut padded = [0u8; BLOCK];
    if key.len() > BLOCK {
        padded[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        padded[..key.len()].copy_from_slice(key);
    }
    let mut inner = Sha256::new();
    inner.update(padded.map(|b| b ^ 0x36));
    inner.update(message);
    let inner = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(padded.map(|b| b ^ 0x5c));
    outer.update(inner);
    let mut mac = [0u8; 32];
    mac.copy_from_slice(&outer.finalize());
    mac
}

pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn hex_decode(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    text.as_bytes()
        .chunks(2)
        .map(|pair| {
            let hi = (pair[0] as char).to_digit(16)?;
            let lo = (pair[1] as char).to_digit(16)?;
            u8::try_from(hi * 16 + lo).ok()
        })
        .collect()
}

/// `header` is the value of `X-Forgejo-Signature` (hex) or
/// `X-Hub-Signature-256` (`sha256=` and hex) for the raw request body.
pub fn verify_signature(secret: &[u8], body: &[u8], header: &str) -> bool {
    let hex = header.trim();
    let hex = hex.strip_prefix("sha256=").unwrap_or(hex);
    match hex_decode(hex) {
        Some(sent) => constant_time_eq(&sent, &hmac_sha256(secret, body)),
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    #[test]
    fn rfc4231_case_1() {
        let mac = hmac_sha256(&[0x0bu8; 20], b"Hi There");
        assert_eq!(
            hex(&mac),
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );
    }

    #[test]
    fn rfc4231_case_2() {
        let mac = hmac_sha256(b"Jefe", b"what do ya want for nothing?");
        assert_eq!(
            hex(&mac),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }

    #[test]
    fn rfc4231_case_6_key_longer_than_block() {
        let mac = hmac_sha256(
            &[0xaau8; 131],
            b"Test Using Larger Than Block-Size Key - Hash Key First",
        );
        assert_eq!(
            hex(&mac),
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
        );
    }

    #[test]
    fn constant_time_eq_identical_slices() {
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(constant_time_eq(&[0xa5u8; 32], &[0xa5u8; 32]));
    }

    #[test]
    fn constant_time_eq_empty_slices() {
        assert!(constant_time_eq(b"", b""));
    }

    #[test]
    fn constant_time_eq_single_bit_difference() {
        assert!(!constant_time_eq(&[0b1010_1010u8], &[0b1010_1011u8]));
        assert!(!constant_time_eq(b"abc", b"abd"));
    }

    #[test]
    fn constant_time_eq_different_lengths() {
        assert!(!constant_time_eq(b"abc", b"abcd"));
        assert!(!constant_time_eq(b"abcd", b"abc"));
        assert!(!constant_time_eq(b"", b"x"));
    }

    fn signature() -> String {
        hex(&hmac_sha256(b"secret", b"body"))
    }

    #[test]
    fn verify_signature_raw_lowercase_hex() {
        assert!(verify_signature(b"secret", b"body", &signature()));
    }

    #[test]
    fn verify_signature_sha256_prefix() {
        assert!(verify_signature(
            b"secret",
            b"body",
            &format!("sha256={}", signature())
        ));
    }

    #[test]
    fn verify_signature_uppercase_hex() {
        assert!(verify_signature(
            b"secret",
            b"body",
            &signature().to_uppercase()
        ));
    }

    #[test]
    fn verify_signature_surrounding_whitespace() {
        assert!(verify_signature(
            b"secret",
            b"body",
            &format!("  {}  ", signature())
        ));
        assert!(verify_signature(
            b"secret",
            b"body",
            &format!("  sha256={}  ", signature())
        ));
    }

    #[test]
    fn verify_signature_wrong_digest() {
        let other = hex(&hmac_sha256(b"secret", b"different body"));
        assert!(!verify_signature(b"secret", b"body", &other));
    }

    #[test]
    fn verify_signature_wrong_secret() {
        assert!(!verify_signature(b"wrong", b"body", &signature()));
    }

    #[test]
    fn verify_signature_odd_length_hex() {
        assert!(!verify_signature(
            b"secret",
            b"body",
            &format!("{}a", signature())
        ));
        let digest = signature();
        assert!(!verify_signature(
            b"secret",
            b"body",
            &digest[..digest.len() - 1]
        ));
    }

    #[test]
    fn verify_signature_non_hex_characters() {
        let mut bad = signature();
        bad.replace_range(0..1, "g");
        assert!(!verify_signature(b"secret", b"body", &bad));
        assert!(!verify_signature(b"secret", b"body", "not hex at all"));
    }
}
