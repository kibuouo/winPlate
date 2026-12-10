use thiserror::Error;

/// Errors produced by `winplate-settings` operations.
///
/// Error messages intentionally omit secret values and raw credential payloads.
#[derive(Debug, Error)]
pub enum SettingsError {
    /// Failed to resolve the WinPlate user data directory from environment variables.
    #[error("unable to resolve WinPlate data directory from environment")]
    DataDirUnavailable,

    /// Filesystem I/O failure while reading or writing settings.
    #[error("I/O error during {context}: {source}")]
    Io {
        /// Short description of the operation being performed.
        context: &'static str,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// JSON serialization or deserialization failed.
    #[error("JSON error during {context}: {source}")]
    Json {
        /// Short description of the JSON payload.
        context: &'static str,
        /// Underlying serde_json error.
        #[source]
        source: serde_json::Error,
    },

    /// Persisted document had an unexpected top-level type (e.g., not an object).
    #[error("invalid {document} document")]
    InvalidDocument {
        /// Document name (e.g., `"service settings"`).
        document: &'static str,
    },

    /// Persisted settings file had an unsupported schema version.
    #[error("Unsupported {document} version: {version}")]
    UnsupportedVersion {
        /// Document name (e.g., `"service settings"`).
        document: &'static str,
        /// Unsupported version number found in the file.
        version: i64,
    },

    /// User-supplied settings patch failed input validation.
    #[error("{0}")]
    Validation(String),

    /// DPAPI / credential protection error.
    #[error(transparent)]
    Dpapi(#[from] DpapiError),

    /// Windows registry query failure during legacy environment migration.
    #[error("failed to query legacy Windows environment settings: {0}")]
    Registry(String),
}

/// Errors from DPAPI protection, unprotection, or ciphertext decoding.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum DpapiError {
    /// Credential protection backend reported unavailability.
    #[error("Secure credential storage is unavailable")]
    Unavailable,

    /// Native Windows DPAPI was invoked on a non-Windows target.
    #[error("DPAPI is only supported on Windows")]
    UnsupportedPlatform,

    /// Encrypted payload could not be decoded from strict base64.
    #[error("Invalid encrypted service setting")]
    InvalidBase64,

    /// Ciphertext appears to be legacy Chromium/Electron OSCrypt (`v10`/`v11`/`v20`)
    /// which requires Chromium's `Local State` key and cannot be directly decrypted by DPAPI.
    #[error("Legacy Electron safeStorage ciphertext cannot be decrypted via native DPAPI")]
    LegacyElectronCiphertext,

    /// Decrypted bytes were not valid UTF-8.
    #[error("Decrypted secret is not valid UTF-8")]
    InvalidUtf8,

    /// Input exceeded Win32 DPAPI buffer limits.
    #[error("Secret payload exceeds Win32 DPAPI size limit")]
    InputTooLarge,

    /// Underlying Win32 DPAPI call failed.
    #[error("DPAPI operation failed: {0}")]
    Platform(String),
}
