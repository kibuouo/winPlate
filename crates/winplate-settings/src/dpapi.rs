use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine as _;

use crate::error::DpapiError;

/// Prefix used by Chromium/Electron OSCrypt (`safeStorage` on Windows) for AES-GCM payloads.
const ELECTRON_OSCRYPT_PREFIXES: [&[u8]; 3] = [b"v10", b"v11", b"v20"];

/// Trait abstracting credential encryption/decryption for production DPAPI and unit tests.
pub trait SecretProtector: Send + Sync {
    /// Returns `true` when credential encryption/decryption is available in the current environment.
    fn is_available(&self) -> bool {
        true
    }

    /// Encrypt a UTF-8 plaintext secret into raw ciphertext bytes.
    fn encrypt_string(&self, plaintext: &str) -> Result<Vec<u8>, DpapiError>;

    /// Decrypt raw ciphertext bytes back into a UTF-8 plaintext secret.
    fn decrypt_string(&self, ciphertext: &[u8]) -> Result<String, DpapiError>;
}

/// Windows DPAPI (`CryptProtectData` / `CryptUnprotectData`, current-user scope) protector.
///
/// On non-Windows targets this reports `is_available() == false` and returns
/// [`DpapiError::UnsupportedPlatform`] for cryptographic operations.
#[derive(Debug, Default, Clone, Copy)]
pub struct WindowsDpapiProtector;

impl SecretProtector for WindowsDpapiProtector {
    fn is_available(&self) -> bool {
        cfg!(windows)
    }

    fn encrypt_string(&self, plaintext: &str) -> Result<Vec<u8>, DpapiError> {
        protect_bytes(plaintext.as_bytes())
    }

    fn decrypt_string(&self, ciphertext: &[u8]) -> Result<String, DpapiError> {
        unprotect_string_bytes(ciphertext)
    }
}

/// Returns `true` if `bytes` carries a Chromium/Electron OSCrypt version header (`v10`, `v11`, `v20`).
pub fn is_legacy_electron_ciphertext(bytes: &[u8]) -> bool {
    ELECTRON_OSCRYPT_PREFIXES
        .iter()
        .any(|prefix| bytes.starts_with(prefix))
}

/// Decode a strict base64-encoded secret string (accepting an optional `"dpapi:"` prefix).
pub fn decode_encrypted_base64(encoded: &str) -> Result<Vec<u8>, DpapiError> {
    let payload = encoded.strip_prefix("dpapi:").unwrap_or(encoded);
    if payload.is_empty() {
        return Err(DpapiError::InvalidBase64);
    }
    BASE64_STANDARD
        .decode(payload)
        .map_err(|_| DpapiError::InvalidBase64)
}

/// Encode raw ciphertext bytes as standard base64.
pub fn encode_encrypted_base64(ciphertext: &[u8]) -> String {
    BASE64_STANDARD.encode(ciphertext)
}

/// Encrypt a UTF-8 string with the provided [`SecretProtector`] and return strict base64.
pub fn encrypt_to_base64(
    protector: &dyn SecretProtector,
    plaintext: &str,
) -> Result<String, DpapiError> {
    if !protector.is_available() {
        return Err(DpapiError::Unavailable);
    }
    let encrypted = protector.encrypt_string(plaintext)?;
    Ok(encode_encrypted_base64(&encrypted))
}

/// Decode strict base64 and decrypt using the provided [`SecretProtector`].
pub fn decrypt_from_base64(
    protector: &dyn SecretProtector,
    encoded: &str,
) -> Result<String, DpapiError> {
    if !protector.is_available() {
        return Err(DpapiError::Unavailable);
    }
    let bytes = decode_encrypted_base64(encoded)?;
    protector.decrypt_string(&bytes)
}

/// Encrypt a UTF-8 string using native Windows DPAPI (current-user scope) as base64.
pub fn protect_string_base64(plaintext: &str) -> Result<String, DpapiError> {
    encrypt_to_base64(&WindowsDpapiProtector, plaintext)
}

/// Decrypt a base64-encoded native Windows DPAPI payload back into a UTF-8 string.
pub fn unprotect_string_base64(encoded: &str) -> Result<String, DpapiError> {
    decrypt_from_base64(&WindowsDpapiProtector, encoded)
}

/// Decrypt raw bytes with native Windows DPAPI and decode as UTF-8, handling legacy formats cleanly.
fn unprotect_string_bytes(ciphertext: &[u8]) -> Result<String, DpapiError> {
    let decrypted = match unprotect_bytes(ciphertext) {
        Ok(bytes) => bytes,
        Err(err) => {
            if let Some(stripped) = ciphertext.strip_prefix(b"DPAPI") {
                unprotect_bytes(stripped)?
            } else if is_legacy_electron_ciphertext(ciphertext) {
                return Err(DpapiError::LegacyElectronCiphertext);
            } else {
                return Err(err);
            }
        }
    };
    let utf8_result = String::from_utf8(decrypted);
    utf8_result.map_err(|err| {
        let mut raw = err.into_bytes();
        // SAFETY: `raw` owns `raw.len()` valid writable bytes.
        unsafe { volatile_zero_bytes(raw.as_mut_ptr(), raw.len()) };
        DpapiError::InvalidUtf8
    })
}

/// Overwrite `len` contiguous bytes starting at `ptr` with zeros using volatile writes so
/// the compiler cannot elide clearing sensitive plaintext buffers prior to deallocation.
///
/// # Safety
/// `ptr` must be valid for writes of `len` contiguous bytes (or `len == 0`).
unsafe fn volatile_zero_bytes(ptr: *mut u8, len: usize) {
    for offset in 0..len {
        // SAFETY: Caller guarantees `ptr..ptr + len` is valid for writes.
        unsafe {
            std::ptr::write_volatile(ptr.add(offset), 0u8);
        }
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

/// Protect raw bytes with Windows DPAPI (current user scope, UI forbidden).
#[cfg(windows)]
pub fn protect_bytes(plaintext: &[u8]) -> Result<Vec<u8>, DpapiError> {
    use windows::core::PCWSTR;
    use windows::Win32::Security::Cryptography::{
        CryptProtectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    let len = u32::try_from(plaintext.len()).map_err(|_| DpapiError::InputTooLarge)?;
    let input_blob = CRYPT_INTEGER_BLOB {
        cbData: len,
        pbData: if len == 0 {
            std::ptr::null_mut()
        } else {
            plaintext.as_ptr().cast_mut()
        },
    };
    let mut output_guard = DpapiBlobGuard::new(false);

    // SAFETY: `input_blob` points to valid memory for `plaintext` during this synchronous call,
    // and `output_guard` takes ownership of the `LocalAlloc`-allocated buffer on success.
    unsafe {
        CryptProtectData(
            &input_blob,
            PCWSTR::null(),
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output_guard.blob,
        )
        .map_err(|err| DpapiError::Platform(err.message()))?;
    }

    Ok(output_guard.as_slice().to_vec())
}

/// Unprotect raw bytes with Windows DPAPI (current user scope, UI forbidden).
#[cfg(windows)]
pub fn unprotect_bytes(ciphertext: &[u8]) -> Result<Vec<u8>, DpapiError> {
    use windows::Win32::Security::Cryptography::{
        CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    let len = u32::try_from(ciphertext.len()).map_err(|_| DpapiError::InputTooLarge)?;
    if len == 0 {
        return Err(DpapiError::Platform("empty DPAPI ciphertext".to_string()));
    }
    let input_blob = CRYPT_INTEGER_BLOB {
        cbData: len,
        pbData: ciphertext.as_ptr().cast_mut(),
    };
    let mut output_guard = DpapiBlobGuard::new(true);

    // SAFETY: `input_blob` points to valid memory for `ciphertext` during this synchronous call,
    // and `output_guard` takes ownership of the `LocalAlloc`-allocated plaintext buffer and
    // zeroizes + frees it with `LocalFree` on drop.
    unsafe {
        CryptUnprotectData(
            &input_blob,
            None,
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output_guard.blob,
        )
        .map_err(|err| DpapiError::Platform(err.message()))?;
    }

    Ok(output_guard.as_slice().to_vec())
}

#[cfg(not(windows))]
pub fn protect_bytes(_plaintext: &[u8]) -> Result<Vec<u8>, DpapiError> {
    Err(DpapiError::UnsupportedPlatform)
}

#[cfg(not(windows))]
pub fn unprotect_bytes(_ciphertext: &[u8]) -> Result<Vec<u8>, DpapiError> {
    Err(DpapiError::UnsupportedPlatform)
}

#[cfg(windows)]
struct DpapiBlobGuard {
    blob: windows::Win32::Security::Cryptography::CRYPT_INTEGER_BLOB,
    zeroize_on_drop: bool,
}

#[cfg(windows)]
impl DpapiBlobGuard {
    fn new(zeroize_on_drop: bool) -> Self {
        Self {
            blob: windows::Win32::Security::Cryptography::CRYPT_INTEGER_BLOB {
                cbData: 0,
                pbData: std::ptr::null_mut(),
            },
            zeroize_on_drop,
        }
    }

    fn as_slice(&self) -> &[u8] {
        if self.blob.pbData.is_null() || self.blob.cbData == 0 {
            &[]
        } else {
            // SAFETY: `CryptProtectData`/`CryptUnprotectData` allocated `cbData` valid bytes at `pbData`.
            unsafe { std::slice::from_raw_parts(self.blob.pbData, self.blob.cbData as usize) }
        }
    }
}

#[cfg(windows)]
impl Drop for DpapiBlobGuard {
    fn drop(&mut self) {
        if !self.blob.pbData.is_null() {
            // SAFETY: `pbData` was allocated by Windows DPAPI (`LocalAlloc`) and is freed exactly once here.
            unsafe {
                if self.zeroize_on_drop && self.blob.cbData > 0 {
                    volatile_zero_bytes(self.blob.pbData, self.blob.cbData as usize);
                }
                let _ = windows::Win32::Foundation::LocalFree(Some(
                    windows::Win32::Foundation::HLOCAL(self.blob.pbData.cast()),
                ));
            }
            self.blob.pbData = std::ptr::null_mut();
            self.blob.cbData = 0;
        }
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    pub struct MockProtector {
        pub available: bool,
        pub prefix: &'static str,
        pub encrypt_count: AtomicUsize,
        pub fail_decrypt_substring: Option<&'static str>,
    }

    impl MockProtector {
        pub fn available() -> Self {
            Self {
                available: true,
                prefix: "sealed:",
                encrypt_count: AtomicUsize::new(0),
                fail_decrypt_substring: None,
            }
        }

        pub fn unavailable() -> Self {
            Self {
                available: false,
                prefix: "sealed:",
                encrypt_count: AtomicUsize::new(0),
                fail_decrypt_substring: None,
            }
        }

        pub fn rotating() -> Self {
            Self {
                available: true,
                prefix: "rot:",
                encrypt_count: AtomicUsize::new(0),
                fail_decrypt_substring: None,
            }
        }

        pub fn encryptions(&self) -> usize {
            self.encrypt_count.load(Ordering::SeqCst)
        }
    }

    impl SecretProtector for MockProtector {
        fn is_available(&self) -> bool {
            self.available
        }

        fn encrypt_string(&self, plaintext: &str) -> Result<Vec<u8>, DpapiError> {
            if !self.available {
                return Err(DpapiError::Unavailable);
            }
            let count = self.encrypt_count.fetch_add(1, Ordering::SeqCst) + 1;
            if self.prefix == "rot:" {
                Ok(format!("sealed:{count}:{plaintext}").into_bytes())
            } else {
                Ok(format!("{}{}", self.prefix, plaintext).into_bytes())
            }
        }

        fn decrypt_string(&self, ciphertext: &[u8]) -> Result<String, DpapiError> {
            if !self.available {
                return Err(DpapiError::Unavailable);
            }
            if is_legacy_electron_ciphertext(ciphertext) {
                return Err(DpapiError::LegacyElectronCiphertext);
            }
            let text = std::str::from_utf8(ciphertext).map_err(|_| DpapiError::InvalidUtf8)?;
            let plaintext = if self.prefix == "rot:" {
                let rest = text
                    .strip_prefix("sealed:")
                    .ok_or_else(|| DpapiError::Platform("invalid mock ciphertext".to_string()))?;
                let (_n, payload) = rest
                    .split_once(':')
                    .ok_or_else(|| DpapiError::Platform("invalid mock ciphertext".to_string()))?;
                payload.to_string()
            } else {
                text.strip_prefix(self.prefix)
                    .ok_or_else(|| DpapiError::Platform("invalid mock ciphertext".to_string()))?
                    .to_string()
            };
            if let Some(needle) = self.fail_decrypt_substring {
                if plaintext == needle {
                    return Err(DpapiError::Platform(
                        "transient decrypt failure".to_string(),
                    ));
                }
            }
            Ok(plaintext)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_legacy_electron_oscrypt_prefixes() {
        assert!(is_legacy_electron_ciphertext(b"v10\x01\x02\x03"));
        assert!(is_legacy_electron_ciphertext(b"v11payload"));
        assert!(is_legacy_electron_ciphertext(b"v20payload"));
        assert!(!is_legacy_electron_ciphertext(b"\x01\x00\x00\x00dpapi"));
    }

    #[test]
    fn strict_base64_rejects_empty_and_malformed_inputs() {
        assert_eq!(decode_encrypted_base64(""), Err(DpapiError::InvalidBase64));
        assert_eq!(
            decode_encrypted_base64("not base64!?"),
            Err(DpapiError::InvalidBase64)
        );
        assert_eq!(decode_encrypted_base64("dpapi:YWJj").unwrap(), b"abc");
    }

    #[test]
    fn volatile_zero_bytes_overwrites_entire_buffer() {
        let mut buf = b"dpapi-plaintext-secret-0123456789".to_vec();
        // SAFETY: `buf.as_mut_ptr()` is valid for `buf.len()` writable bytes.
        unsafe { volatile_zero_bytes(buf.as_mut_ptr(), buf.len()) };
        assert!(buf.iter().all(|&b| b == 0));

        let mut empty: [u8; 0] = [];
        // SAFETY: zero-length write does not dereference pointer.
        unsafe { volatile_zero_bytes(empty.as_mut_ptr(), 0) };
    }

    #[cfg(windows)]
    #[test]
    fn windows_dpapi_roundtrip_and_legacy_electron_handling() {
        let secret = "qweather-secret-测试-🔐";
        let encrypted = protect_string_base64(secret).expect("DPAPI encrypt should succeed");
        assert!(!encrypted.contains(secret));

        let decrypted = unprotect_string_base64(&encrypted).expect("DPAPI decrypt should succeed");
        assert_eq!(decrypted, secret);

        // Simulate a legacy Electron `safeStorage` v10 ciphertext blob.
        let legacy_b64 = BASE64_STANDARD.encode(b"v10\xde\xad\xbe\xef\x00\x01\x02\x03");
        assert_eq!(
            unprotect_string_base64(&legacy_b64),
            Err(DpapiError::LegacyElectronCiphertext)
        );

        // Simulate DPAPI-prefixed ciphertext as seen in some older Chromium blobs.
        let raw_dpapi = protect_bytes(secret.as_bytes()).expect("protect_bytes should succeed");
        let mut dpapi_prefixed = b"DPAPI".to_vec();
        dpapi_prefixed.extend_from_slice(&raw_dpapi);
        let dpapi_prefixed_b64 = encode_encrypted_base64(&dpapi_prefixed);
        assert_eq!(
            unprotect_string_base64(&dpapi_prefixed_b64)
                .expect("DPAPI-prefixed decrypt should succeed"),
            secret
        );

        // Random corrupted bytes should fail cleanly without panicking.
        let garbage_b64 = BASE64_STANDARD.encode(b"corrupted-payload");
        assert!(matches!(
            unprotect_string_base64(&garbage_b64),
            Err(DpapiError::Platform(_))
        ));
    }
}
