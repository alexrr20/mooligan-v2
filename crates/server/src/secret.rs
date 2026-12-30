//! Random values and hashes.

use hmac::{Hmac, KeyInit, Mac};
use scrollrack_protocol::CODE_LENGTH;
use sha2::{Digest, Sha256};

/// Hashes with the server's secret, so that someone with only the database
/// can't try all million codes (or likely addresses) against a hash.
#[derive(Clone)]
pub struct Key(Hmac<Sha256>);

impl Key {
    pub fn new(secret: &str) -> Key {
        Key(Hmac::new_from_slice(secret.as_bytes()).expect("HMAC takes keys of any length"))
    }

    fn mac(&self, parts: &[&str]) -> Hmac<Sha256> {
        let mut mac = self.0.clone();
        for part in parts {
            // With lengths, so ("ab", "c") isn't ("a", "bc").
            mac.update(&(part.len() as u64).to_be_bytes());
            mac.update(part.as_bytes());
        }
        mac
    }

    pub fn hash(&self, parts: &[&str]) -> Vec<u8> {
        self.mac(parts).finalize().into_bytes().to_vec()
    }

    /// In constant time.
    pub fn matches(&self, parts: &[&str], hash: &[u8]) -> bool {
        self.mac(parts).verify_slice(hash).is_ok()
    }
}

/// 32 random bytes, in hex.
pub fn new_token() -> Result<String, getrandom::Error> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// Tokens are too random to guess, so a plain hash is enough. It's also what
/// makes looking one up safe: timing only says something about the hash.
pub fn token_hash(token: &str) -> Vec<u8> {
    Sha256::digest(token.as_bytes()).to_vec()
}

/// A uniformly random sign-in code.
pub fn new_code() -> Result<String, getrandom::Error> {
    const CODES: u32 = 10u32.pow(CODE_LENGTH as u32);
    loop {
        let n = getrandom::u32()?;
        // The incomplete last round would favor low codes.
        if n < u32::MAX - u32::MAX % CODES {
            return Ok(format!("{:0width$}", n % CODES, width = CODE_LENGTH));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_are_digits_and_tokens_are_long() {
        for _ in 0..1000 {
            let code = new_code().unwrap();
            assert!(code.len() == CODE_LENGTH && code.bytes().all(|b| b.is_ascii_digit()));
        }
        assert_eq!(new_token().unwrap().len(), 64);
        assert_ne!(new_token().unwrap(), new_token().unwrap());
    }

    #[test]
    fn hashes_depend_on_the_key_and_on_where_parts_end() {
        let key = Key::new("a");
        let hash = key.hash(&["ab", "c"]);
        assert!(key.matches(&["ab", "c"], &hash));
        assert!(!key.matches(&["a", "bc"], &hash));
        assert!(!Key::new("b").matches(&["ab", "c"], &hash));
    }
}
