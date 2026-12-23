//! Validator key management.
//!
//! A validator's identity is a secp256k1 keypair; the on-chain validator
//! address is the keccak256-derived Ethereum address of the public key. The
//! private key is stored as a hex file with restrictive permissions.

use std::fs;
use std::path::{Path, PathBuf};

use alloy_primitives::{keccak256, Address};
use k256::ecdsa::{SigningKey, VerifyingKey};

#[derive(Debug, thiserror::Error)]
pub enum KeyError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid key material: {0}")]
    Invalid(String),
}

/// A loaded validator signing key.
pub struct ValidatorKey {
    signing_key: SigningKey,
    address: Address,
}

impl ValidatorKey {
    pub fn address(&self) -> Address {
        self.address
    }

    pub fn signing_key(&self) -> &SigningKey {
        &self.signing_key
    }

    /// Generate a fresh random validator key.
    pub fn generate() -> Self {
        let signing_key = SigningKey::random(&mut rand::thread_rng());
        let address = address_from_verifying_key(signing_key.verifying_key());
        ValidatorKey {
            signing_key,
            address,
        }
    }

    /// Build from raw 32-byte private key material.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, KeyError> {
        let signing_key = SigningKey::from_slice(bytes)
            .map_err(|e| KeyError::Invalid(e.to_string()))?;
        let address = address_from_verifying_key(signing_key.verifying_key());
        Ok(ValidatorKey {
            signing_key,
            address,
        })
    }

    /// The canonical on-disk location of the validator key within a data dir.
    pub fn default_path(data_dir: &Path) -> PathBuf {
        data_dir.join("validator.key")
    }

    /// Load the key from `path`, or generate and persist a new one if it does
    /// not exist. This resolves the long-standing "where does the validator
    /// key live" question: it lives at `<data_dir>/validator.key` as 64 hex
    /// chars.
    pub fn load_or_create(path: &Path) -> Result<Self, KeyError> {
        if path.exists() {
            let contents = fs::read_to_string(path)?;
            let trimmed = contents.trim();
            let bytes = alloy_primitives::hex::decode(trimmed.trim_start_matches("0x"))
                .map_err(|e| KeyError::Invalid(e.to_string()))?;
            Self::from_bytes(&bytes)
        } else {
            let key = Self::generate();
            key.persist(path)?;
            Ok(key)
        }
    }

    /// Write the private key to `path` (hex, no prefix), restricting
    /// permissions to the owner on Unix.
    pub fn persist(&self, path: &Path) -> Result<(), KeyError> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let hex = alloy_primitives::hex::encode(self.signing_key.to_bytes());
        fs::write(path, &hex)?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = fs::metadata(path)?.permissions();
            perms.set_mode(0o600);
            fs::set_permissions(path, perms)?;
        }
        Ok(())
    }
}

fn address_from_verifying_key(vk: &VerifyingKey) -> Address {
    let encoded = vk.to_encoded_point(false);
    // Drop the 0x04 prefix, hash the 64-byte X||Y, take the last 20 bytes.
    let hash = keccak256(&encoded.as_bytes()[1..]);
    Address::from_slice(&hash[12..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generate_and_roundtrip() {
        let dir = tempfile_dir();
        let path = ValidatorKey::default_path(&dir);
        let k1 = ValidatorKey::load_or_create(&path).unwrap();
        let addr1 = k1.address();
        // Second load reads the same persisted key.
        let k2 = ValidatorKey::load_or_create(&path).unwrap();
        assert_eq!(addr1, k2.address());
    }

    #[test]
    fn address_is_deterministic_from_key() {
        let bytes = [7u8; 32];
        let k = ValidatorKey::from_bytes(&bytes).unwrap();
        let k_again = ValidatorKey::from_bytes(&bytes).unwrap();
        assert_eq!(k.address(), k_again.address());
    }

    fn tempfile_dir() -> std::path::PathBuf {
        let mut p = std::env::temp_dir();
        p.push(format!("unicrium-keytest-{}", rand::random::<u64>()));
        std::fs::create_dir_all(&p).unwrap();
        p
    }
}
