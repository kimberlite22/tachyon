//! Windows compatibility for unwrapping Tachyon's local Chromium `Local State` key
//! and decrypting legacy `v10`/`v11` blobs (logins, card numbers, CVCs) during one-time
//! autofill migration. CSV password imports do not use this module.

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::Engine;
use std::path::Path;

use super::Unprotect;

pub type Key = [u8; 32];

/// Reads and unwraps the AES key from Tachyon's own Chromium `Local State` file.
pub fn key_from_local_state(local_state: &Path, unprotect: Unprotect) -> Option<Key> {
    let text = std::fs::read_to_string(local_state).ok()?;
    let json: serde_json::Value = serde_json::from_str(&text).ok()?;
    let encoded = json.get("os_crypt")?.get("encrypted_key")?.as_str()?;
    let blob = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .ok()?;
    let blob = blob.strip_prefix(b"DPAPI")?;
    unprotect(blob)?.try_into().ok()
}

/// Encodes a password the way Chromium expects (`v10` + nonce + AES-GCM) so it autofills.
#[cfg(test)]
pub fn encrypt_v10(key: &Key, plaintext: &[u8]) -> Option<Vec<u8>> {
    let mut nonce = [0u8; 12];
    getrandom::getrandom(&mut nonce).ok()?;
    let ciphertext = Aes256Gcm::new(key.into())
        .encrypt(Nonce::from_slice(&nonce), plaintext)
        .ok()?;
    let mut out = b"v10".to_vec();
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&ciphertext);
    Some(out)
}

/// Decodes a Chromium password value; `None` when it is not `v10`/`v11` or the key does not fit.
pub fn decrypt_v10(key: &Key, value: &[u8]) -> Option<Vec<u8>> {
    let rest = value
        .strip_prefix(b"v10")
        .or_else(|| value.strip_prefix(b"v11"))?;
    if rest.len() < 12 + 16 {
        return None;
    }
    let (nonce, ciphertext) = rest.split_at(12);
    Aes256Gcm::new(key.into())
        .decrypt(Nonce::from_slice(nonce), ciphertext)
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v10_roundtrip_into_own_store() {
        let key = [3u8; 32];
        let enc = encrypt_v10(&key, b"hunter2").unwrap();
        assert!(enc.starts_with(b"v10"));
        assert_eq!(
            decrypt_v10(&key, &enc).as_deref(),
            Some(b"hunter2".as_slice())
        );
        assert_eq!(decrypt_v10(&[4u8; 32], &enc), None);
    }

    #[test]
    fn decrypts_independent_v10_and_v11_vectors_and_rejects_truncated() {
        // Independent AES-256-GCM vectors generated outside this crate:
        // v10: key=[3;32], nonce=[0x11;12], plaintext="hunter2"
        const V10: &[u8] = &[
            118, 49, 48, 17, 17, 17, 17, 17, 17, 17, 17, 17, 17, 17, 17, 191, 182, 23, 82, 149,
            154, 137, 181, 0, 183, 233, 245, 178, 144, 37, 26, 9, 19, 114, 182, 31, 230, 110,
        ];
        // v11: key=[5;32], nonce=[0x22;12], plaintext="card-4242"
        const V11: &[u8] = &[
            118, 49, 49, 34, 34, 34, 34, 34, 34, 34, 34, 34, 34, 34, 34, 10, 82, 69, 196, 170, 3,
            220, 31, 88, 40, 102, 55, 180, 81, 184, 130, 59, 34, 60, 125, 102, 48, 185, 57, 218,
        ];

        assert_eq!(
            decrypt_v10(&[3u8; 32], V10).as_deref(),
            Some(b"hunter2".as_slice())
        );
        assert_eq!(decrypt_v10(&[4u8; 32], V10), None);
        assert_eq!(
            decrypt_v10(&[5u8; 32], V11).as_deref(),
            Some(b"card-4242".as_slice())
        );
        assert_eq!(decrypt_v10(&[6u8; 32], V11), None);

        // Fewer than 12-byte nonce + 16-byte tag after the prefix.
        assert_eq!(decrypt_v10(&[3u8; 32], &V10[..3 + 12 + 15]), None);
        assert_eq!(decrypt_v10(&[5u8; 32], b"v11"), None);

        // Full-length blob with unsupported prefix fails prefix check independently of length.
        let mut wrong_prefix = V10.to_vec();
        wrong_prefix[..3].copy_from_slice(b"v12");
        assert_eq!(decrypt_v10(&[3u8; 32], &wrong_prefix), None);
    }

    #[test]
    fn reads_own_chromium_key() {
        let dir = super::super::test_dir("localstate");
        let path = dir.join("Local State");
        let mut blob = b"DPAPI".to_vec();
        blob.extend([9u8; 32]);
        let encoded = base64::engine::general_purpose::STANDARD.encode(&blob);
        std::fs::write(
            &path,
            format!(r#"{{"os_crypt":{{"encrypted_key":"{encoded}"}}}}"#),
        )
        .unwrap();
        let identity = |b: &[u8]| Some(b.to_vec());
        assert_eq!(key_from_local_state(&path, &identity), Some([9u8; 32]));
        let none = |_: &[u8]| None;
        assert_eq!(key_from_local_state(&path, &none), None);
    }
}
