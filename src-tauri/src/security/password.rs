//! User password hashing (Argon2id) and password policy.

use argon2::password_hash::phc::PasswordHash;
use argon2::password_hash::{PasswordHasher, PasswordVerifier};
use argon2::Argon2;

use crate::error::{AppError, AppResult};

pub const MIN_LENGTH: usize = 10;

pub fn validate_policy(password: &str) -> AppResult<()> {
    if password.chars().count() < MIN_LENGTH {
        return Err(AppError::invalid(format!("password must be at least {MIN_LENGTH} characters")));
    }
    if password.len() > 256 {
        return Err(AppError::invalid("password is too long"));
    }
    let has_letter = password.chars().any(|c| c.is_alphabetic());
    let has_other = password.chars().any(|c| !c.is_alphabetic());
    if !(has_letter && has_other) {
        return Err(AppError::invalid("password must contain letters and at least one digit or symbol"));
    }
    Ok(())
}

pub fn hash(password: &str) -> AppResult<String> {
    // A random salt is generated from the operating system RNG.
    Argon2::default()
        .hash_password(password.as_bytes())
        .map(|h| h.to_string())
        .map_err(|e| AppError::internal(format!("password hashing failed: {e}")))
}

pub fn verify(password: &str, stored: &str) -> bool {
    match PasswordHash::new(stored) {
        Ok(parsed) => Argon2::default().verify_password(password.as_bytes(), &parsed).is_ok(),
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_and_verify() {
        let h = hash("correct horse 1").unwrap();
        assert!(h.starts_with("$argon2id$"));
        assert!(verify("correct horse 1", &h));
        assert!(!verify("correct horse 2", &h));
        assert!(!verify("correct horse 1", "not-a-hash"));
    }

    #[test]
    fn policy() {
        assert!(validate_policy("short1").is_err());
        assert!(validate_policy("onlyletterslong").is_err());
        assert!(validate_policy("1234567890123").is_err());
        assert!(validate_policy("longenough-1").is_ok());
    }
}
