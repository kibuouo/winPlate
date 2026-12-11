use std::fs;
use std::path::{Path, PathBuf};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use rand::TryRng;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::atomic::{atomic_write_bytes, serialize_path_write};
use crate::dpapi::{
    decrypt_from_base64, encrypt_to_base64, SecretProtector, WindowsDpapiProtector,
};
use crate::error::{DpapiError, SettingsError};
use crate::paths::HEALTH_SYNC_TOKEN_FILE_NAME;

/// Legacy plaintext token schema version.
pub const HEALTH_SYNC_TOKEN_V1: u32 = 1;
/// DPAPI-encrypted token schema version.
pub const HEALTH_SYNC_TOKEN_V2: u32 = 2;
/// Minimum acceptable health-sync token character length.
pub const MIN_HEALTH_SYNC_TOKEN_LEN: usize = 16;
/// Number of cryptographically random bytes in a generated health-sync token.
pub const HEALTH_SYNC_TOKEN_BYTES: usize = 24;

#[derive(Debug, Serialize, Deserialize)]
struct PersistedHealthTokenV2 {
    version: u32,
    token: String,
}

/// Return the path to `health-sync-token.json` inside `data_dir`.
pub fn health_sync_token_path(data_dir: &Path) -> PathBuf {
    data_dir.join(HEALTH_SYNC_TOKEN_FILE_NAME)
}

/// Returns `true` when `value` meets the minimum health-sync token validity criteria.
pub fn is_usable_token(value: &str) -> bool {
    !value.trim().is_empty() && value.len() >= MIN_HEALTH_SYNC_TOKEN_LEN
}

/// Generate a fresh 24-byte random base64url token (32 chars, no padding).
pub fn generate_health_sync_token() -> String {
    let mut bytes = [0u8; HEALTH_SYNC_TOKEN_BYTES];
    rand::rngs::SysRng
        .try_fill_bytes(&mut bytes)
        .expect("OS CSPRNG unavailable");
    URL_SAFE_NO_PAD.encode(bytes)
}

/// Load the persisted health-sync token using native Windows DPAPI, migrating v1 plaintext
/// tokens to v2 encrypted storage or generating a fresh v2 token when absent/unreadable.
pub fn load_or_create_health_sync_token(data_dir: &Path) -> Result<String, SettingsError> {
    load_or_create_health_sync_token_with(data_dir, &WindowsDpapiProtector)
}

/// Load or create `health-sync-token.json` using the supplied [`SecretProtector`].
pub fn load_or_create_health_sync_token_with(
    data_dir: &Path,
    protector: &dyn SecretProtector,
) -> Result<String, SettingsError> {
    let target = health_sync_token_path(data_dir);
    serialize_path_write(&target, || {
        if let Ok(contents) = fs::read_to_string(&target) {
            if let Ok(stored) = serde_json::from_str::<Value>(&contents) {
                let version = stored.get("version").and_then(Value::as_u64);
                if let Some(raw_token) = stored.get("token").and_then(Value::as_str) {
                    if let Ok(decrypted) = decrypt_from_base64(protector, raw_token) {
                        if is_usable_token(&decrypted) {
                            return Ok(decrypted);
                        }
                    }
                    if version == Some(u64::from(HEALTH_SYNC_TOKEN_V1))
                        && is_usable_token(raw_token)
                    {
                        write_v2_token(&target, raw_token, protector)?;
                        return Ok(raw_token.to_string());
                    }
                }
            }
        }

        let token = generate_health_sync_token();
        write_v2_token(&target, &token, protector)?;
        Ok(token)
    })
}

fn write_v2_token(
    target: &Path,
    token: &str,
    protector: &dyn SecretProtector,
) -> Result<(), SettingsError> {
    if !protector.is_available() {
        return Err(DpapiError::Unavailable.into());
    }
    let encrypted = encrypt_to_base64(protector, token)?;
    let payload = PersistedHealthTokenV2 {
        version: HEALTH_SYNC_TOKEN_V2,
        token: encrypted,
    };
    let json = serde_json::to_string(&payload).map_err(|source| SettingsError::Json {
        context: "serializing health-sync-token.json",
        source,
    })?;
    atomic_write_bytes(target, json.as_bytes(), "writing health-sync-token.json")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::atomic::test_support::TestTempDir;
    use crate::dpapi::test_support::MockProtector;
    use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;

    #[test]
    fn generates_24_byte_base64url_tokens_of_expected_length() {
        let first = generate_health_sync_token();
        let second = generate_health_sync_token();
        assert_eq!(first.len(), 32);
        assert!(is_usable_token(&first));
        assert_ne!(first, second);
        assert!(!first.contains('='));
        assert!(!first.contains('+'));
        assert!(!first.contains('/'));
    }

    #[test]
    fn creates_encrypts_and_reloads_v2_token() {
        let dir = TestTempDir::new("health-token-v2");
        let protector = MockProtector::available();

        let created = load_or_create_health_sync_token_with(dir.path(), &protector).unwrap();
        assert!(is_usable_token(&created));

        let raw = fs::read_to_string(health_sync_token_path(dir.path())).unwrap();
        let stored: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(stored["version"], 2);
        assert_ne!(stored["token"].as_str().unwrap(), created);
        assert!(!raw.contains(&created));

        let reloaded = load_or_create_health_sync_token_with(dir.path(), &protector).unwrap();
        assert_eq!(reloaded, created);
    }

    #[test]
    fn migrates_v1_plaintext_token_to_v2_encrypted_storage() {
        let dir = TestTempDir::new("health-token-v1");
        let protector = MockProtector::available();
        let path = health_sync_token_path(dir.path());
        fs::write(
            &path,
            serde_json::json!({
                "version": 1,
                "token": "legacy-health-sync-token"
            })
            .to_string(),
        )
        .unwrap();

        let token = load_or_create_health_sync_token_with(dir.path(), &protector).unwrap();
        assert_eq!(token, "legacy-health-sync-token");

        let stored: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(stored["version"], 2);
        assert_ne!(stored["token"].as_str().unwrap(), token);
        assert_eq!(
            load_or_create_health_sync_token_with(dir.path(), &protector).unwrap(),
            token
        );
    }

    #[test]
    fn recreates_token_when_v2_ciphertext_is_unreadable_legacy_electron_blob() {
        let dir = TestTempDir::new("health-token-corrupt");
        let protector = MockProtector::available();
        let path = health_sync_token_path(dir.path());
        fs::write(
            &path,
            serde_json::json!({
                "version": 2,
                "token": BASE64_STANDARD.encode(b"v10\x01\x02\x03\x04")
            })
            .to_string(),
        )
        .unwrap();

        let regenerated = load_or_create_health_sync_token_with(dir.path(), &protector).unwrap();
        assert!(is_usable_token(&regenerated));
        assert_eq!(
            load_or_create_health_sync_token_with(dir.path(), &protector).unwrap(),
            regenerated
        );
    }

    #[test]
    fn fails_cleanly_when_secure_storage_is_unavailable() {
        let dir = TestTempDir::new("health-token-unavail");
        let protector = MockProtector::unavailable();

        let err = load_or_create_health_sync_token_with(dir.path(), &protector).unwrap_err();
        assert!(matches!(err, SettingsError::Dpapi(DpapiError::Unavailable)));
    }

    #[cfg(windows)]
    #[test]
    fn windows_dpapi_roundtrips_health_sync_token() {
        let dir = TestTempDir::new("health-token-win");
        let first = load_or_create_health_sync_token(dir.path()).unwrap();
        assert!(is_usable_token(&first));

        let stored: Value =
            serde_json::from_str(&fs::read_to_string(health_sync_token_path(dir.path())).unwrap())
                .unwrap();
        assert_eq!(stored["version"], 2);
        assert_ne!(stored["token"].as_str().unwrap(), first);

        let second = load_or_create_health_sync_token(dir.path()).unwrap();
        assert_eq!(second, first);
    }
}
