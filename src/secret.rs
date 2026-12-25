//! Secrets at rest (specs/storage.md section 5): account passwords are stored as Argon2id hashes
//! and tokens as SHA-256, so a copy of the database does not let anyone sign in.

use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
use sha2::{Digest, Sha256};

/// A salted Argon2id hash of `password` (PHC text form).
pub fn hash_password(password: &str) -> String {
    let mut salt = [0u8; 16];
    getrandom::fill(&mut salt).expect("random bytes");
    let salt = SaltString::encode_b64(&salt).expect("salt");
    Argon2::default().hash_password(password.as_bytes(), &salt).expect("argon2").to_string()
}

pub fn verify_password(password: &str, hash: &str) -> bool {
    PasswordHash::new(hash).is_ok_and(|h| Argon2::default().verify_password(password.as_bytes(), &h).is_ok())
}

/// Tokens are long random strings, so a plain SHA-256 (hex) is enough to look them up by.
pub fn token_hash(token: &str) -> String {
    Sha256::digest(token.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passwords_verify_only_against_their_own_hash() {
        let h = hash_password("a-long-password");
        assert!(h.starts_with("$argon2id$") && !h.contains("a-long-password"));
        assert!(verify_password("a-long-password", &h));
        assert!(!verify_password("other", &h));
        assert!(!verify_password("a-long-password", "a-long-password"), "a plain stored value never verifies");
        assert_ne!(hash_password("a-long-password"), h, "salted");
    }

    #[test]
    fn token_hashes_are_stable() {
        assert_eq!(token_hash("abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }
}
