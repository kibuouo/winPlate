use std::collections::{BTreeMap, HashMap};
use std::env;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::atomic::{atomic_write_bytes, serialize_path_write};
use crate::dpapi::{
    decrypt_from_base64, encrypt_to_base64, SecretProtector, WindowsDpapiProtector,
};
use crate::error::{DpapiError, SettingsError};
use crate::paths::{WinPlatePaths, SERVICE_SETTINGS_FILE_NAME};

/// Current `service-settings.json` schema version.
pub const SERVICE_SETTINGS_VERSION: u32 = 1;

pub const DEFAULT_QWEATHER_API_HOST: &str = "devapi.qweather.com";
pub const DEFAULT_DEEPSEEK_BASE_URL: &str = "https://api.deepseek.com";
pub const DEFAULT_QQ_MAIL_IMAP_HOST: &str = "imap.qq.com";
pub const DEFAULT_QQ_MAIL_IMAP_PORT: &str = "993";
pub const DEFAULT_QQ_MAIL_SMTP_HOST: &str = "smtp.qq.com";
pub const DEFAULT_QQ_MAIL_SMTP_PORT: &str = "465";

/// All 14 legacy/process environment variable names corresponding to service settings fields.
pub const SERVICE_ENVIRONMENT_NAMES: [&str; 14] = [
    "QWEATHER_API_KEY",
    "QWEATHER_API_HOST",
    "QWEATHER_PROJECT_ID",
    "QWEATHER_CREDENTIAL_ID",
    "QWEATHER_PRIVATE_KEY",
    "DEEPSEEK_API_KEY",
    "DEEPSEEK_BASE_URL",
    "GITHUB_TOKEN",
    "QQ_MAIL_ADDRESS",
    "QQ_MAIL_AUTH_CODE",
    "QQ_MAIL_IMAP_HOST",
    "QQ_MAIL_IMAP_PORT",
    "QQ_MAIL_SMTP_HOST",
    "QQ_MAIL_SMTP_PORT",
];

/// Enumeration of the 5 secret fields encrypted at rest via DPAPI in `service-settings.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SecretField {
    QWeatherApiKey,
    QWeatherPrivateKey,
    DeepSeekApiKey,
    GitHubToken,
    QqMailAuthCode,
}

impl SecretField {
    /// All secret fields in canonical order.
    pub const ALL: [Self; 5] = [
        Self::QWeatherApiKey,
        Self::QWeatherPrivateKey,
        Self::DeepSeekApiKey,
        Self::GitHubToken,
        Self::QqMailAuthCode,
    ];

    /// Key name inside `service-settings.json`'s `encrypted` object and JS camelCase structs.
    pub const fn json_key(self) -> &'static str {
        match self {
            Self::QWeatherApiKey => "qweatherApiKey",
            Self::QWeatherPrivateKey => "qweatherPrivateKey",
            Self::DeepSeekApiKey => "deepseekApiKey",
            Self::GitHubToken => "githubToken",
            Self::QqMailAuthCode => "qqMailAuthCode",
        }
    }

    /// Corresponding process / Windows `HKCU\Environment` variable name.
    pub const fn env_key(self) -> &'static str {
        match self {
            Self::QWeatherApiKey => "QWEATHER_API_KEY",
            Self::QWeatherPrivateKey => "QWEATHER_PRIVATE_KEY",
            Self::DeepSeekApiKey => "DEEPSEEK_API_KEY",
            Self::GitHubToken => "GITHUB_TOKEN",
            Self::QqMailAuthCode => "QQ_MAIL_AUTH_CODE",
        }
    }

    fn get(self, settings: &ServiceSettings) -> &str {
        match self {
            Self::QWeatherApiKey => &settings.qweather_api_key,
            Self::QWeatherPrivateKey => &settings.qweather_private_key,
            Self::DeepSeekApiKey => &settings.deepseek_api_key,
            Self::GitHubToken => &settings.github_token,
            Self::QqMailAuthCode => &settings.qq_mail_auth_code,
        }
    }

    fn set(self, settings: &mut ServiceSettings, value: String) {
        match self {
            Self::QWeatherApiKey => settings.qweather_api_key = value,
            Self::QWeatherPrivateKey => settings.qweather_private_key = value,
            Self::DeepSeekApiKey => settings.deepseek_api_key = value,
            Self::GitHubToken => settings.github_token = value,
            Self::QqMailAuthCode => settings.qq_mail_auth_code = value,
        }
    }

    fn patch_value(self, patch: &ServiceSettingsPatch) -> Option<&str> {
        match self {
            Self::QWeatherApiKey => patch.qweather_api_key.as_deref(),
            Self::QWeatherPrivateKey => patch.qweather_private_key.as_deref(),
            Self::DeepSeekApiKey => patch.deepseek_api_key.as_deref(),
            Self::GitHubToken => patch.github_token.as_deref(),
            Self::QqMailAuthCode => patch.qq_mail_auth_code.as_deref(),
        }
    }
}

/// Explicit opt-in flags for clearing previously persisted DPAPI secrets when saving settings.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ServiceSettingsSecretClear {
    pub qweather_api_key: bool,
    pub qweather_private_key: bool,
    pub deepseek_api_key: bool,
    pub github_token: bool,
    pub qq_mail_auth_code: bool,
}

impl ServiceSettingsSecretClear {
    /// Marks all QWeather credentials (`qweatherApiKey` and `qweatherPrivateKey`) to be cleared.
    pub const fn qweather_secrets() -> Self {
        Self {
            qweather_api_key: true,
            qweather_private_key: true,
            deepseek_api_key: false,
            github_token: false,
            qq_mail_auth_code: false,
        }
    }

    /// Marks the DeepSeek API key (`deepseekApiKey`) to be cleared.
    pub const fn deepseek_api_key() -> Self {
        Self {
            qweather_api_key: false,
            qweather_private_key: false,
            deepseek_api_key: true,
            github_token: false,
            qq_mail_auth_code: false,
        }
    }

    /// Returns `true` if `field` is marked for explicit clearing.
    pub const fn is_cleared(self, field: SecretField) -> bool {
        match field {
            SecretField::QWeatherApiKey => self.qweather_api_key,
            SecretField::QWeatherPrivateKey => self.qweather_private_key,
            SecretField::DeepSeekApiKey => self.deepseek_api_key,
            SecretField::GitHubToken => self.github_token,
            SecretField::QqMailAuthCode => self.qq_mail_auth_code,
        }
    }

    /// Returns `true` if any secret field is marked for clearing.
    pub const fn any(self) -> bool {
        self.qweather_api_key
            || self.qweather_private_key
            || self.deepseek_api_key
            || self.github_token
            || self.qq_mail_auth_code
    }

    fn set_field(&mut self, field: SecretField, cleared: bool) {
        match field {
            SecretField::QWeatherApiKey => self.qweather_api_key = cleared,
            SecretField::QWeatherPrivateKey => self.qweather_private_key = cleared,
            SecretField::DeepSeekApiKey => self.deepseek_api_key = cleared,
            SecretField::GitHubToken => self.github_token = cleared,
            SecretField::QqMailAuthCode => self.qq_mail_auth_code = cleared,
        }
    }
}

/// Complete resolved service configuration (secrets + non-secret endpoints).
///
/// `Debug` redacts all secret values so logs never expose credentials.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceSettings {
    #[serde(rename = "qweatherApiKey", default)]
    pub qweather_api_key: String,
    #[serde(rename = "qweatherApiHost", default = "default_qweather_api_host")]
    pub qweather_api_host: String,
    #[serde(rename = "qweatherProjectId", default)]
    pub qweather_project_id: String,
    #[serde(rename = "qweatherCredentialId", default)]
    pub qweather_credential_id: String,
    #[serde(rename = "qweatherPrivateKey", default)]
    pub qweather_private_key: String,
    #[serde(rename = "deepseekApiKey", default)]
    pub deepseek_api_key: String,
    #[serde(rename = "deepseekBaseUrl", default = "default_deepseek_base_url")]
    pub deepseek_base_url: String,
    #[serde(rename = "githubToken", default)]
    pub github_token: String,
    #[serde(rename = "qqMailAddress", default)]
    pub qq_mail_address: String,
    #[serde(rename = "qqMailAuthCode", default)]
    pub qq_mail_auth_code: String,
    #[serde(rename = "qqMailImapHost", default = "default_qq_mail_imap_host")]
    pub qq_mail_imap_host: String,
    #[serde(rename = "qqMailImapPort", default = "default_qq_mail_imap_port")]
    pub qq_mail_imap_port: String,
    #[serde(rename = "qqMailSmtpHost", default = "default_qq_mail_smtp_host")]
    pub qq_mail_smtp_host: String,
    #[serde(rename = "qqMailSmtpPort", default = "default_qq_mail_smtp_port")]
    pub qq_mail_smtp_port: String,
}

impl Default for ServiceSettings {
    fn default() -> Self {
        Self {
            qweather_api_key: String::new(),
            qweather_api_host: DEFAULT_QWEATHER_API_HOST.to_string(),
            qweather_project_id: String::new(),
            qweather_credential_id: String::new(),
            qweather_private_key: String::new(),
            deepseek_api_key: String::new(),
            deepseek_base_url: DEFAULT_DEEPSEEK_BASE_URL.to_string(),
            github_token: String::new(),
            qq_mail_address: String::new(),
            qq_mail_auth_code: String::new(),
            qq_mail_imap_host: DEFAULT_QQ_MAIL_IMAP_HOST.to_string(),
            qq_mail_imap_port: DEFAULT_QQ_MAIL_IMAP_PORT.to_string(),
            qq_mail_smtp_host: DEFAULT_QQ_MAIL_SMTP_HOST.to_string(),
            qq_mail_smtp_port: DEFAULT_QQ_MAIL_SMTP_PORT.to_string(),
        }
    }
}

impl fmt::Debug for ServiceSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServiceSettings")
            .field("qweather_api_key", &redacted_marker(&self.qweather_api_key))
            .field("qweather_api_host", &self.qweather_api_host)
            .field("qweather_project_id", &self.qweather_project_id)
            .field("qweather_credential_id", &self.qweather_credential_id)
            .field(
                "qweather_private_key",
                &redacted_marker(&self.qweather_private_key),
            )
            .field("deepseek_api_key", &redacted_marker(&self.deepseek_api_key))
            .field("deepseek_base_url", &self.deepseek_base_url)
            .field("github_token", &redacted_marker(&self.github_token))
            .field("qq_mail_address", &self.qq_mail_address)
            .field(
                "qq_mail_auth_code",
                &redacted_marker(&self.qq_mail_auth_code),
            )
            .field("qq_mail_imap_host", &self.qq_mail_imap_host)
            .field("qq_mail_imap_port", &self.qq_mail_imap_port)
            .field("qq_mail_smtp_host", &self.qq_mail_smtp_host)
            .field("qq_mail_smtp_port", &self.qq_mail_smtp_port)
            .finish()
    }
}

fn redacted_marker(secret: &str) -> &'static str {
    if secret.is_empty() {
        ""
    } else {
        "[REDACTED]"
    }
}

fn default_qweather_api_host() -> String {
    DEFAULT_QWEATHER_API_HOST.to_string()
}
fn default_deepseek_base_url() -> String {
    DEFAULT_DEEPSEEK_BASE_URL.to_string()
}
fn default_qq_mail_imap_host() -> String {
    DEFAULT_QQ_MAIL_IMAP_HOST.to_string()
}
fn default_qq_mail_imap_port() -> String {
    DEFAULT_QQ_MAIL_IMAP_PORT.to_string()
}
fn default_qq_mail_smtp_host() -> String {
    DEFAULT_QQ_MAIL_SMTP_HOST.to_string()
}
fn default_qq_mail_smtp_port() -> String {
    DEFAULT_QQ_MAIL_SMTP_PORT.to_string()
}

/// Partial update patch for [`ServiceSettings`]. `None` leaves the existing value untouched.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceSettingsPatch {
    #[serde(rename = "qweatherApiKey", default)]
    pub qweather_api_key: Option<String>,
    #[serde(rename = "qweatherApiHost", default)]
    pub qweather_api_host: Option<String>,
    #[serde(rename = "qweatherProjectId", default)]
    pub qweather_project_id: Option<String>,
    #[serde(rename = "qweatherCredentialId", default)]
    pub qweather_credential_id: Option<String>,
    #[serde(rename = "qweatherPrivateKey", default)]
    pub qweather_private_key: Option<String>,
    #[serde(rename = "deepseekApiKey", default)]
    pub deepseek_api_key: Option<String>,
    #[serde(rename = "deepseekBaseUrl", default)]
    pub deepseek_base_url: Option<String>,
    #[serde(rename = "githubToken", default)]
    pub github_token: Option<String>,
    #[serde(rename = "qqMailAddress", default)]
    pub qq_mail_address: Option<String>,
    #[serde(rename = "qqMailAuthCode", default)]
    pub qq_mail_auth_code: Option<String>,
    #[serde(rename = "qqMailImapHost", default)]
    pub qq_mail_imap_host: Option<String>,
    #[serde(rename = "qqMailImapPort", default)]
    pub qq_mail_imap_port: Option<String>,
    #[serde(rename = "qqMailSmtpHost", default)]
    pub qq_mail_smtp_host: Option<String>,
    #[serde(rename = "qqMailSmtpPort", default)]
    pub qq_mail_smtp_port: Option<String>,
}

impl ServiceSettingsPatch {
    /// Merge this patch onto `base` and normalize the resulting settings.
    pub fn apply_to(&self, base: &ServiceSettings) -> ServiceSettings {
        let mut merged = base.clone();
        if let Some(v) = &self.qweather_api_key {
            merged.qweather_api_key = v.clone();
        }
        if let Some(v) = &self.qweather_api_host {
            merged.qweather_api_host = v.clone();
        }
        if let Some(v) = &self.qweather_project_id {
            merged.qweather_project_id = v.clone();
        }
        if let Some(v) = &self.qweather_credential_id {
            merged.qweather_credential_id = v.clone();
        }
        if let Some(v) = &self.qweather_private_key {
            merged.qweather_private_key = v.clone();
        }
        if let Some(v) = &self.deepseek_api_key {
            merged.deepseek_api_key = v.clone();
        }
        if let Some(v) = &self.deepseek_base_url {
            merged.deepseek_base_url = v.clone();
        }
        if let Some(v) = &self.github_token {
            merged.github_token = v.clone();
        }
        if let Some(v) = &self.qq_mail_address {
            merged.qq_mail_address = v.clone();
        }
        if let Some(v) = &self.qq_mail_auth_code {
            merged.qq_mail_auth_code = v.clone();
        }
        if let Some(v) = &self.qq_mail_imap_host {
            merged.qq_mail_imap_host = v.clone();
        }
        if let Some(v) = &self.qq_mail_imap_port {
            merged.qq_mail_imap_port = v.clone();
        }
        if let Some(v) = &self.qq_mail_smtp_host {
            merged.qq_mail_smtp_host = v.clone();
        }
        if let Some(v) = &self.qq_mail_smtp_port {
            merged.qq_mail_smtp_port = v.clone();
        }
        merged.normalized()
    }
}

/// Redacted frontend-safe projection of [`ServiceSettings`].
///
/// Exact field names match `publicServiceSettings` in the Electron/WebView contract,
/// exposing `has*` booleans instead of plaintext secrets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicServiceSettings {
    #[serde(rename = "hasQWeatherApiKey")]
    pub has_qweather_api_key: bool,
    #[serde(rename = "qweatherApiHost")]
    pub qweather_api_host: String,
    #[serde(rename = "qweatherProjectId")]
    pub qweather_project_id: String,
    #[serde(rename = "qweatherCredentialId")]
    pub qweather_credential_id: String,
    #[serde(rename = "hasQWeatherPrivateKey")]
    pub has_qweather_private_key: bool,
    #[serde(rename = "hasDeepSeekApiKey")]
    pub has_deepseek_api_key: bool,
    #[serde(rename = "deepseekBaseUrl")]
    pub deepseek_base_url: String,
    #[serde(rename = "hasGitHubToken")]
    pub has_github_token: bool,
    #[serde(rename = "qqMailAddress")]
    pub qq_mail_address: String,
    #[serde(rename = "hasQqMailAuthCode")]
    pub has_qq_mail_auth_code: bool,
    #[serde(rename = "qqMailImapHost")]
    pub qq_mail_imap_host: String,
    #[serde(rename = "qqMailImapPort")]
    pub qq_mail_imap_port: String,
    #[serde(rename = "qqMailSmtpHost")]
    pub qq_mail_smtp_host: String,
    #[serde(rename = "qqMailSmtpPort")]
    pub qq_mail_smtp_port: String,
}

/// Reason why a persisted secret entry in `service-settings.json` could not be decrypted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecryptFailureReason {
    /// Entry was not valid strict base64.
    InvalidBase64,
    /// Entry used legacy Chromium/Electron OSCrypt (`v10`/`v11`/`v20`) rather than native DPAPI.
    LegacyElectronCiphertext,
    /// Native DPAPI decryption failed (e.g., corrupted blob or different Windows user).
    DpapiFailed,
}

/// Diagnostic record for an undecryptable secret entry (contains no secret data).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndecryptableSecret {
    /// JSON key inside `encrypted` (e.g. `"qweatherApiKey"`).
    pub field_key: &'static str,
    /// Corresponding environment variable name (e.g. `"QWEATHER_API_KEY"`).
    pub env_key: &'static str,
    /// Classification of the decryption failure.
    pub reason: DecryptFailureReason,
}

/// Result of reading `service-settings.json`, including any per-secret decryption diagnostics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceSettingsReadReport {
    pub settings: ServiceSettings,
    pub undecryptable_secrets: Vec<UndecryptableSecret>,
}

/// Result of startup loading & migration in [`ServiceSettingsManager`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceSettingsStartupReport {
    /// Effective resolved settings (`process env > persisted store > default`, with legacy
    /// `HKCU\Environment` fallback when migrating or when legacy Electron ciphertexts cannot decrypt).
    pub effective: ServiceSettings,
    /// Non-secret diagnostic errors/warnings suitable for structured logging.
    pub warnings: Vec<String>,
    /// Any persisted secret fields that could not be decrypted via DPAPI.
    pub undecryptable_secrets: Vec<UndecryptableSecret>,
}

impl ServiceSettings {
    /// Return a trimmed, default-filled copy matching `normalizeServiceSettings`.
    pub fn normalized(&self) -> Self {
        Self {
            qweather_api_key: trim_or_fallback(&self.qweather_api_key, ""),
            qweather_api_host: trim_or_fallback(&self.qweather_api_host, DEFAULT_QWEATHER_API_HOST),
            qweather_project_id: trim_or_fallback(&self.qweather_project_id, ""),
            qweather_credential_id: trim_or_fallback(&self.qweather_credential_id, ""),
            qweather_private_key: trim_or_fallback(&self.qweather_private_key, ""),
            deepseek_api_key: trim_or_fallback(&self.deepseek_api_key, ""),
            deepseek_base_url: trim_or_fallback(&self.deepseek_base_url, DEFAULT_DEEPSEEK_BASE_URL),
            github_token: trim_or_fallback(&self.github_token, ""),
            qq_mail_address: trim_or_fallback(&self.qq_mail_address, ""),
            qq_mail_auth_code: trim_or_fallback(&self.qq_mail_auth_code, ""),
            qq_mail_imap_host: trim_or_fallback(&self.qq_mail_imap_host, DEFAULT_QQ_MAIL_IMAP_HOST),
            qq_mail_imap_port: trim_or_fallback(&self.qq_mail_imap_port, DEFAULT_QQ_MAIL_IMAP_PORT),
            qq_mail_smtp_host: trim_or_fallback(&self.qq_mail_smtp_host, DEFAULT_QQ_MAIL_SMTP_HOST),
            qq_mail_smtp_port: trim_or_fallback(&self.qq_mail_smtp_port, DEFAULT_QQ_MAIL_SMTP_PORT),
        }
    }

    /// Resolve effective settings using `process env > self (persisted) > default`.
    pub fn resolve_with_process_env(&self) -> Self {
        self.resolve_with_env(|key| env::var(key).ok())
    }

    /// Resolve effective settings using `env_lookup > self (persisted) > default`.
    ///
    /// Only non-empty trimmed environment strings override stored values.
    pub fn resolve_with_env<F>(&self, env_lookup: F) -> Self
    where
        F: Fn(&str) -> Option<String>,
    {
        let mut resolved = self.normalized();
        apply_env_override(
            &mut resolved.qweather_api_key,
            env_lookup("QWEATHER_API_KEY"),
        );
        apply_env_override(
            &mut resolved.qweather_api_host,
            env_lookup("QWEATHER_API_HOST"),
        );
        apply_env_override(
            &mut resolved.qweather_project_id,
            env_lookup("QWEATHER_PROJECT_ID"),
        );
        apply_env_override(
            &mut resolved.qweather_credential_id,
            env_lookup("QWEATHER_CREDENTIAL_ID"),
        );
        apply_env_override(
            &mut resolved.qweather_private_key,
            env_lookup("QWEATHER_PRIVATE_KEY"),
        );
        apply_env_override(
            &mut resolved.deepseek_api_key,
            env_lookup("DEEPSEEK_API_KEY"),
        );
        apply_env_override(
            &mut resolved.deepseek_base_url,
            env_lookup("DEEPSEEK_BASE_URL"),
        );
        apply_env_override(&mut resolved.github_token, env_lookup("GITHUB_TOKEN"));
        apply_env_override(&mut resolved.qq_mail_address, env_lookup("QQ_MAIL_ADDRESS"));
        apply_env_override(
            &mut resolved.qq_mail_auth_code,
            env_lookup("QQ_MAIL_AUTH_CODE"),
        );
        apply_env_override(
            &mut resolved.qq_mail_imap_host,
            env_lookup("QQ_MAIL_IMAP_HOST"),
        );
        apply_env_override(
            &mut resolved.qq_mail_imap_port,
            env_lookup("QQ_MAIL_IMAP_PORT"),
        );
        apply_env_override(
            &mut resolved.qq_mail_smtp_host,
            env_lookup("QQ_MAIL_SMTP_HOST"),
        );
        apply_env_override(
            &mut resolved.qq_mail_smtp_port,
            env_lookup("QQ_MAIL_SMTP_PORT"),
        );
        resolved
    }

    /// Project a frontend-safe masked view (secret values replaced with `has*` booleans).
    pub fn to_public(&self) -> PublicServiceSettings {
        let s = self.normalized();
        PublicServiceSettings {
            has_qweather_api_key: !s.qweather_api_key.is_empty(),
            qweather_api_host: s.qweather_api_host,
            qweather_project_id: s.qweather_project_id,
            qweather_credential_id: s.qweather_credential_id,
            has_qweather_private_key: !s.qweather_private_key.is_empty(),
            has_deepseek_api_key: !s.deepseek_api_key.is_empty(),
            deepseek_base_url: s.deepseek_base_url,
            has_github_token: !s.github_token.is_empty(),
            qq_mail_address: s.qq_mail_address,
            has_qq_mail_auth_code: !s.qq_mail_auth_code.is_empty(),
            qq_mail_imap_host: s.qq_mail_imap_host,
            qq_mail_imap_port: s.qq_mail_imap_port,
            qq_mail_smtp_host: s.qq_mail_smtp_host,
            qq_mail_smtp_port: s.qq_mail_smtp_port,
        }
    }

    /// Map normalized settings to the canonical 14 environment variable key/value pairs.
    pub fn to_environment(&self) -> BTreeMap<&'static str, String> {
        let s = self.normalized();
        BTreeMap::from([
            ("QWEATHER_API_KEY", s.qweather_api_key),
            ("QWEATHER_API_HOST", s.qweather_api_host),
            ("QWEATHER_PROJECT_ID", s.qweather_project_id),
            ("QWEATHER_CREDENTIAL_ID", s.qweather_credential_id),
            ("QWEATHER_PRIVATE_KEY", s.qweather_private_key),
            ("DEEPSEEK_API_KEY", s.deepseek_api_key),
            ("DEEPSEEK_BASE_URL", s.deepseek_base_url),
            ("GITHUB_TOKEN", s.github_token),
            ("QQ_MAIL_ADDRESS", s.qq_mail_address),
            ("QQ_MAIL_AUTH_CODE", s.qq_mail_auth_code),
            ("QQ_MAIL_IMAP_HOST", s.qq_mail_imap_host),
            ("QQ_MAIL_IMAP_PORT", s.qq_mail_imap_port),
            ("QQ_MAIL_SMTP_HOST", s.qq_mail_smtp_host),
            ("QQ_MAIL_SMTP_PORT", s.qq_mail_smtp_port),
        ])
    }

    fn has_any_secret(&self) -> bool {
        SecretField::ALL
            .iter()
            .any(|field| !field.get(self).is_empty())
    }

    /// Clears any secret fields selected by `clear` in place.
    pub fn clear_secrets(&mut self, clear: ServiceSettingsSecretClear) {
        for field in SecretField::ALL {
            if clear.is_cleared(field) {
                field.set(self, String::new());
            }
        }
    }
}

fn trim_or_fallback(value: &str, fallback: &str) -> String {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        fallback.to_string()
    } else {
        trimmed.to_string()
    }
}

fn apply_env_override(target: &mut String, candidate: Option<String>) {
    if let Some(value) = candidate {
        let trimmed = value.trim();
        if !trimmed.is_empty() {
            *target = trimmed.to_string();
        }
    }
}

/// Normalize an untyped JSON object into [`ServiceSettings`], discarding unknown fields and
/// applying defaults for missing/non-string/whitespace-only entries.
pub fn normalize_service_settings_value(value: &Value) -> ServiceSettings {
    let Some(obj) = value.as_object() else {
        return ServiceSettings::default();
    };
    let field_str = |key: &str, fallback: &str| -> String {
        obj.get(key)
            .and_then(Value::as_str)
            .map(|s| trim_or_fallback(s, fallback))
            .unwrap_or_else(|| fallback.to_string())
    };
    ServiceSettings {
        qweather_api_key: field_str("qweatherApiKey", ""),
        qweather_api_host: field_str("qweatherApiHost", DEFAULT_QWEATHER_API_HOST),
        qweather_project_id: field_str("qweatherProjectId", ""),
        qweather_credential_id: field_str("qweatherCredentialId", ""),
        qweather_private_key: field_str("qweatherPrivateKey", ""),
        deepseek_api_key: field_str("deepseekApiKey", ""),
        deepseek_base_url: field_str("deepseekBaseUrl", DEFAULT_DEEPSEEK_BASE_URL),
        github_token: field_str("githubToken", ""),
        qq_mail_address: field_str("qqMailAddress", ""),
        qq_mail_auth_code: field_str("qqMailAuthCode", ""),
        qq_mail_imap_host: field_str("qqMailImapHost", DEFAULT_QQ_MAIL_IMAP_HOST),
        qq_mail_imap_port: field_str("qqMailImapPort", DEFAULT_QQ_MAIL_IMAP_PORT),
        qq_mail_smtp_host: field_str("qqMailSmtpHost", DEFAULT_QQ_MAIL_SMTP_HOST),
        qq_mail_smtp_port: field_str("qqMailSmtpPort", DEFAULT_QQ_MAIL_SMTP_PORT),
    }
}

/// Return the path to `service-settings.json` inside `data_dir`.
pub fn service_settings_path(data_dir: &Path) -> PathBuf {
    data_dir.join(SERVICE_SETTINGS_FILE_NAME)
}

/// Check whether `service-settings.json` exists in `data_dir`.
///
/// Propagates non-`NotFound` filesystem errors.
pub fn service_settings_file_exists(data_dir: &Path) -> Result<bool, SettingsError> {
    let target = service_settings_path(data_dir);
    match fs::metadata(&target) {
        Ok(_) => Ok(true),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(SettingsError::Io {
            context: "inspecting service-settings.json",
            source,
        }),
    }
}

/// Read `service-settings.json` using native Windows DPAPI.
pub fn read_service_settings(data_dir: &Path) -> Result<ServiceSettings, SettingsError> {
    Ok(read_service_settings_with_report(data_dir, &WindowsDpapiProtector)?.settings)
}

/// Read `service-settings.json` using `protector`, returning settings and non-fatal per-secret
/// decryption diagnostics.
pub fn read_service_settings_with_report(
    data_dir: &Path,
    protector: &dyn SecretProtector,
) -> Result<ServiceSettingsReadReport, SettingsError> {
    let target = service_settings_path(data_dir);
    let contents = match fs::read_to_string(&target) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ServiceSettingsReadReport {
                settings: ServiceSettings::default(),
                undecryptable_secrets: Vec::new(),
            });
        }
        Err(source) => {
            return Err(SettingsError::Io {
                context: "reading service-settings.json",
                source,
            });
        }
    };

    let persisted: Value = match serde_json::from_str(&contents) {
        Ok(val) => val,
        Err(_) => {
            return Ok(ServiceSettingsReadReport {
                settings: ServiceSettings::default(),
                undecryptable_secrets: Vec::new(),
            });
        }
    };

    let Some(obj) = persisted.as_object() else {
        return Ok(ServiceSettingsReadReport {
            settings: ServiceSettings::default(),
            undecryptable_secrets: Vec::new(),
        });
    };

    validate_persisted_version(obj)?;

    let encrypted_obj = obj.get("encrypted").and_then(Value::as_object);
    let has_encrypted_secrets = encrypted_obj.is_some_and(|enc| {
        SecretField::ALL.iter().any(|field| {
            enc.get(field.json_key())
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty())
        })
    });

    if has_encrypted_secrets && !protector.is_available() {
        return Err(DpapiError::Unavailable.into());
    }

    let mut settings = normalize_service_settings_value(&persisted);
    let mut undecryptable_secrets = Vec::new();

    for field in SecretField::ALL {
        let Some(cipher_b64) = encrypted_obj
            .and_then(|enc| enc.get(field.json_key()))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            field.set(&mut settings, String::new());
            continue;
        };

        match decrypt_from_base64(protector, cipher_b64) {
            Ok(plaintext) => field.set(&mut settings, plaintext),
            Err(DpapiError::Unavailable) => return Err(DpapiError::Unavailable.into()),
            Err(err) => {
                field.set(&mut settings, String::new());
                let reason = match err {
                    DpapiError::InvalidBase64 => DecryptFailureReason::InvalidBase64,
                    DpapiError::LegacyElectronCiphertext => {
                        DecryptFailureReason::LegacyElectronCiphertext
                    }
                    _ => DecryptFailureReason::DpapiFailed,
                };
                undecryptable_secrets.push(UndecryptableSecret {
                    field_key: field.json_key(),
                    env_key: field.env_key(),
                    reason,
                });
            }
        }
    }

    Ok(ServiceSettingsReadReport {
        settings: settings.normalized(),
        undecryptable_secrets,
    })
}

/// Persist `service-settings.json` using native Windows DPAPI.
pub fn write_service_settings(
    data_dir: &Path,
    value: &ServiceSettings,
) -> Result<ServiceSettings, SettingsError> {
    write_service_settings_with_options(
        data_dir,
        value,
        ServiceSettingsSecretClear::default(),
        &WindowsDpapiProtector,
    )
}

/// Persist `service-settings.json` using native Windows DPAPI while explicitly clearing any
/// secret fields selected in `clear`.
pub fn write_service_settings_clearing(
    data_dir: &Path,
    value: &ServiceSettings,
    clear: ServiceSettingsSecretClear,
) -> Result<ServiceSettings, SettingsError> {
    write_service_settings_with_options(data_dir, value, clear, &WindowsDpapiProtector)
}

/// Persist `service-settings.json` atomically using `protector`.
///
/// Preserves existing recoverable encrypted ciphertexts when the incoming normalized secret is
/// empty, avoids rotating ciphertexts whose decrypted plaintext matches the incoming value,
/// and rejects corrupt or unsupported-version existing files without overwriting them.
pub fn write_service_settings_with(
    data_dir: &Path,
    value: &ServiceSettings,
    protector: &dyn SecretProtector,
) -> Result<ServiceSettings, SettingsError> {
    write_service_settings_with_options(
        data_dir,
        value,
        ServiceSettingsSecretClear::default(),
        protector,
    )
}

/// Persist `service-settings.json` atomically using `protector`, wiping any persisted
/// ciphertext for secret fields marked in `clear`.
pub fn write_service_settings_with_options(
    data_dir: &Path,
    value: &ServiceSettings,
    clear: ServiceSettingsSecretClear,
    protector: &dyn SecretProtector,
) -> Result<ServiceSettings, SettingsError> {
    let target = service_settings_path(data_dir);
    serialize_path_write(&target, || {
        let preserved = encrypted_secrets_to_preserve(&target)?;
        let mut settings = value.normalized();
        settings.clear_secrets(clear);

        if settings.has_any_secret() && !protector.is_available() {
            return Err(DpapiError::Unavailable.into());
        }

        let mut encrypted_map = Map::new();
        for field in SecretField::ALL {
            if clear.is_cleared(field) {
                continue;
            }
            let key = field.json_key();
            let plaintext = field.get(&settings);
            if !plaintext.is_empty() {
                let cipher_b64 = match preserved.get(key) {
                    Some(existing)
                        if existing_ciphertext_matches(existing, plaintext, protector) =>
                    {
                        existing.clone()
                    }
                    _ => encrypt_to_base64(protector, plaintext)?,
                };
                encrypted_map.insert(key.to_string(), Value::String(cipher_b64));
            } else if let Some(existing) = preserved.get(key) {
                encrypted_map.insert(key.to_string(), Value::String(existing.clone()));
            }
        }

        let persisted = PersistedServiceSettingsV1 {
            version: SERVICE_SETTINGS_VERSION,
            qweather_api_host: &settings.qweather_api_host,
            qweather_project_id: &settings.qweather_project_id,
            qweather_credential_id: &settings.qweather_credential_id,
            deepseek_base_url: &settings.deepseek_base_url,
            qq_mail_address: &settings.qq_mail_address,
            qq_mail_imap_host: &settings.qq_mail_imap_host,
            qq_mail_imap_port: &settings.qq_mail_imap_port,
            qq_mail_smtp_host: &settings.qq_mail_smtp_host,
            qq_mail_smtp_port: &settings.qq_mail_smtp_port,
            encrypted: Value::Object(encrypted_map),
        };

        let mut json =
            serde_json::to_string_pretty(&persisted).map_err(|source| SettingsError::Json {
                context: "serializing service-settings.json",
                source,
            })?;
        json.push('\n');

        atomic_write_bytes(&target, json.as_bytes(), "writing service-settings.json")?;
        Ok(settings)
    })
}

#[derive(Serialize)]
struct PersistedServiceSettingsV1<'a> {
    version: u32,
    #[serde(rename = "qweatherApiHost")]
    qweather_api_host: &'a str,
    #[serde(rename = "qweatherProjectId")]
    qweather_project_id: &'a str,
    #[serde(rename = "qweatherCredentialId")]
    qweather_credential_id: &'a str,
    #[serde(rename = "deepseekBaseUrl")]
    deepseek_base_url: &'a str,
    #[serde(rename = "qqMailAddress")]
    qq_mail_address: &'a str,
    #[serde(rename = "qqMailImapHost")]
    qq_mail_imap_host: &'a str,
    #[serde(rename = "qqMailImapPort")]
    qq_mail_imap_port: &'a str,
    #[serde(rename = "qqMailSmtpHost")]
    qq_mail_smtp_host: &'a str,
    #[serde(rename = "qqMailSmtpPort")]
    qq_mail_smtp_port: &'a str,
    encrypted: Value,
}

fn validate_persisted_version(obj: &Map<String, Value>) -> Result<(), SettingsError> {
    if let Some(version_val) = obj.get("version") {
        let Some(version) = version_val.as_i64() else {
            return Err(SettingsError::InvalidDocument {
                document: "service settings",
            });
        };
        if version != i64::from(SERVICE_SETTINGS_VERSION) {
            return Err(SettingsError::UnsupportedVersion {
                document: "service settings",
                version,
            });
        }
    }
    Ok(())
}

fn encrypted_secrets_to_preserve(target: &Path) -> Result<HashMap<String, String>, SettingsError> {
    let contents = match fs::read_to_string(target) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(HashMap::new()),
        Err(source) => {
            return Err(SettingsError::Io {
                context: "reading existing service-settings.json",
                source,
            });
        }
    };

    let persisted: Value =
        serde_json::from_str(&contents).map_err(|source| SettingsError::Json {
            context: "parsing existing service-settings.json",
            source,
        })?;

    let Some(obj) = persisted.as_object() else {
        return Err(SettingsError::InvalidDocument {
            document: "service settings",
        });
    };

    validate_persisted_version(obj)?;

    let mut preserved = HashMap::new();
    if let Some(encrypted) = obj.get("encrypted").and_then(Value::as_object) {
        for field in SecretField::ALL {
            let key = field.json_key();
            if let Some(cipher) = encrypted
                .get(key)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                preserved.insert(key.to_string(), cipher.to_string());
            }
        }
    }
    Ok(preserved)
}

fn existing_ciphertext_matches(
    ciphertext_b64: &str,
    plaintext: &str,
    protector: &dyn SecretProtector,
) -> bool {
    if ciphertext_b64.is_empty() || !protector.is_available() {
        return false;
    }
    matches!(decrypt_from_base64(protector, ciphertext_b64), Ok(existing) if existing == plaintext)
}

/// Parse one value from `reg.exe query HKCU\Environment /v <name>` stdout.
pub fn parse_reg_query_value(stdout: &str, expected_name: &str) -> String {
    for raw_line in stdout.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.splitn(3, char::is_whitespace);
        let Some(name) = parts.next() else {
            continue;
        };
        let rest = parts.collect::<Vec<_>>().join(" ");
        let rest_trimmed = rest.trim_start();
        let Some((reg_type, value)) = split_whitespace_once(rest_trimmed) else {
            continue;
        };
        if name == expected_name && reg_type.starts_with("REG_") {
            return value.trim().to_string();
        }
    }
    String::new()
}

fn split_whitespace_once(input: &str) -> Option<(&str, &str)> {
    let idx = input.find(char::is_whitespace)?;
    let (head, tail) = input.split_at(idx);
    Some((head, tail.trim_start()))
}

/// Read legacy WinPlate service configuration values from `HKCU\Environment`.
///
/// On Windows, uses the native Win32 Registry API (`RegOpenKeyExW` / `RegQueryValueExW`).
/// On non-Windows platforms, returns an empty map without querying any registry.
#[cfg(windows)]
pub fn read_windows_service_environment() -> Result<BTreeMap<String, String>, SettingsError> {
    use windows::core::{w, HSTRING, PCWSTR};
    use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, WIN32_ERROR};
    use windows::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ,
        REG_EXPAND_SZ, REG_SZ, REG_VALUE_TYPE,
    };

    struct RegKeyGuard(HKEY);
    impl Drop for RegKeyGuard {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                // SAFETY: `self.0` was opened via `RegOpenKeyExW` and is closed once on drop.
                unsafe {
                    let _ = RegCloseKey(self.0);
                }
            }
        }
    }

    let mut result = BTreeMap::new();
    for name in SERVICE_ENVIRONMENT_NAMES {
        result.insert(name.to_string(), String::new());
    }

    let mut raw_hkey = HKEY::default();
    // SAFETY: Reading `HKEY_CURRENT_USER\Environment` with `KEY_READ` access.
    let open_err = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            w!("Environment"),
            None,
            KEY_READ,
            &mut raw_hkey,
        )
    };
    if open_err == ERROR_FILE_NOT_FOUND {
        return Ok(result);
    }
    if open_err.is_err() {
        return read_windows_service_environment_via_reg_exe().map_err(|fallback_err| {
            SettingsError::Registry(format!("{open_err:?}; fallback: {fallback_err}"))
        });
    }
    let _guard = RegKeyGuard(raw_hkey);

    for name in SERVICE_ENVIRONMENT_NAMES {
        let wide_name = HSTRING::from(name);
        let mut value_type = REG_VALUE_TYPE::default();
        let mut byte_len: u32 = 0;

        // SAFETY: Query required buffer size for `name` under the open `HKCU\Environment` key.
        let size_err = unsafe {
            RegQueryValueExW(
                raw_hkey,
                PCWSTR(wide_name.as_ptr()),
                None,
                Some(&mut value_type),
                None,
                Some(&mut byte_len),
            )
        };
        if size_err == ERROR_FILE_NOT_FOUND {
            continue;
        }
        if size_err.is_err() && size_err != ERROR_MORE_DATA {
            continue;
        }
        if value_type != REG_SZ && value_type != REG_EXPAND_SZ {
            continue;
        }

        let u16_len = (byte_len as usize).div_ceil(2);
        let mut buffer = vec![0u16; u16_len.max(1)];
        let mut actual_bytes = u32::try_from(buffer.len() * 2).unwrap_or(u32::MAX);

        // SAFETY: `buffer` is sized for `actual_bytes` UTF-16 bytes.
        let read_err: WIN32_ERROR = unsafe {
            RegQueryValueExW(
                raw_hkey,
                PCWSTR(wide_name.as_ptr()),
                None,
                Some(&mut value_type),
                Some(buffer.as_mut_ptr().cast()),
                Some(&mut actual_bytes),
            )
        };
        if read_err.is_err() {
            continue;
        }
        let words = (actual_bytes as usize) / 2;
        let slice = &buffer[..words.min(buffer.len())];
        let trimmed_slice = match slice.iter().position(|&ch| ch == 0) {
            Some(nul) => &slice[..nul],
            None => slice,
        };
        let value = String::from_utf16_lossy(trimmed_slice).trim().to_string();
        result.insert(name.to_string(), value);
    }

    Ok(result)
}

#[cfg(windows)]
fn read_windows_service_environment_via_reg_exe() -> Result<BTreeMap<String, String>, String> {
    use std::os::windows::process::CommandExt;
    use std::process::Command;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let mut result = BTreeMap::new();
    for name in SERVICE_ENVIRONMENT_NAMES {
        let output = Command::new("reg.exe")
            .args(["query", "HKCU\\Environment", "/v", name])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
        let parsed = match output {
            Ok(out) if out.status.success() => {
                parse_reg_query_value(&String::from_utf8_lossy(&out.stdout), name)
            }
            _ => String::new(),
        };
        result.insert(name.to_string(), parsed);
    }
    Ok(result)
}

#[cfg(not(windows))]
pub fn read_windows_service_environment() -> Result<BTreeMap<String, String>, SettingsError> {
    Ok(BTreeMap::new())
}

type LegacyEnvReader =
    Arc<dyn Fn() -> Result<BTreeMap<String, String>, SettingsError> + Send + Sync>;

/// Thread-safe lifecycle & migration manager for service settings.
///
/// Mirrors Electron's `serviceSettingsMigration` + `serviceSettingsLifecycle` while adding
/// non-crashing recovery when legacy Electron `safeStorage` (`v10`) blobs are encountered.
pub struct ServiceSettingsManager {
    paths: WinPlatePaths,
    protector: Arc<dyn SecretProtector>,
    process_env: HashMap<String, String>,
    legacy_env_reader: LegacyEnvReader,
    is_windows_platform: bool,
    state: Mutex<ManagerState>,
    op_lock: Mutex<()>,
}

struct ManagerState {
    stored: ServiceSettings,
    startup_load_failed: bool,
    migration_pending: bool,
    legacy_fallback_overrides: HashMap<&'static str, String>,
    last_undecryptable: Vec<UndecryptableSecret>,
}

impl ServiceSettingsManager {
    /// Construct a manager using native DPAPI, current process env, and Win32 `HKCU\Environment`.
    pub fn new(paths: WinPlatePaths) -> Self {
        let process_env = capture_process_service_env();
        Self::with_dependencies(
            paths,
            Arc::new(WindowsDpapiProtector),
            process_env,
            Arc::new(read_windows_service_environment),
            cfg!(windows),
        )
    }

    /// Construct a manager with injected dependencies (for deterministic unit tests).
    pub fn with_dependencies(
        paths: WinPlatePaths,
        protector: Arc<dyn SecretProtector>,
        process_env: HashMap<String, String>,
        legacy_env_reader: LegacyEnvReader,
        is_windows_platform: bool,
    ) -> Self {
        Self {
            paths,
            protector,
            process_env,
            legacy_env_reader,
            is_windows_platform,
            state: Mutex::new(ManagerState {
                stored: ServiceSettings::default(),
                startup_load_failed: false,
                migration_pending: false,
                legacy_fallback_overrides: HashMap::new(),
                last_undecryptable: Vec::new(),
            }),
            op_lock: Mutex::new(()),
        }
    }

    /// Load persisted settings at startup, migrating from `HKCU\Environment` when needed.
    ///
    /// Never panics on missing/corrupt files, unavailable DPAPI, or legacy Electron `v10` blobs;
    /// errors are sanitized and returned in `warnings` while process env & defaults remain active.
    pub fn load_for_startup(&self) -> ServiceSettingsStartupReport {
        let _guard = self
            .op_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut warnings = Vec::new();
        let mut undecryptable_secrets = Vec::new();

        let file_exists = match service_settings_file_exists(self.paths.data_dir()) {
            Ok(exists) => exists,
            Err(err) => {
                warnings.push(err.to_string());
                true // Skip migration when existence check fails (matches JS behavior).
            }
        };

        let migration_pending = self.is_windows_platform && !file_exists;
        let mut legacy_env = None;
        if migration_pending {
            match (self.legacy_env_reader)() {
                Ok(map) => legacy_env = Some(map),
                Err(err) => warnings.push(err.to_string()),
            }
        }

        let mut startup_load_failed = false;
        let mut still_pending = migration_pending;
        let mut legacy_fallback_overrides = HashMap::new();
        let mut stored = ServiceSettings::default();

        match read_service_settings_with_report(self.paths.data_dir(), self.protector.as_ref()) {
            Ok(report) => {
                stored = report.settings;
                undecryptable_secrets = report.undecryptable_secrets;

                if migration_pending {
                    if let Some(ref legacy) = legacy_env {
                        let migrated = stored.resolve_with_env(|k| legacy.get(k).cloned());
                        match write_service_settings_with(
                            self.paths.data_dir(),
                            &migrated,
                            self.protector.as_ref(),
                        ) {
                            Ok(written) => {
                                stored = written;
                                still_pending = false;
                            }
                            Err(err) => {
                                warnings.push(err.to_string());
                                stored = migrated;
                            }
                        }
                    }
                } else if !undecryptable_secrets.is_empty() {
                    let has_legacy_electron = undecryptable_secrets
                        .iter()
                        .any(|u| u.reason == DecryptFailureReason::LegacyElectronCiphertext);
                    for item in &undecryptable_secrets {
                        warnings.push(format!(
                            "Credential {} could not be decrypted ({:?}); falling back to env/registry or re-entry",
                            item.field_key, item.reason
                        ));
                    }
                    if has_legacy_electron && self.is_windows_platform {
                        match (self.legacy_env_reader)() {
                            Ok(legacy_map) => {
                                for item in &undecryptable_secrets {
                                    if item.reason == DecryptFailureReason::LegacyElectronCiphertext
                                    {
                                        if let Some(val) = legacy_map
                                            .get(item.env_key)
                                            .map(|v| v.trim())
                                            .filter(|v| !v.is_empty())
                                        {
                                            legacy_fallback_overrides
                                                .insert(item.env_key, val.to_string());
                                        }
                                    }
                                }
                            }
                            Err(err) => warnings.push(err.to_string()),
                        }
                    }
                }
            }
            Err(err) => {
                startup_load_failed = true;
                warnings.push(err.to_string());
            }
        }

        let effective = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.stored = stored;
            state.startup_load_failed = startup_load_failed;
            state.migration_pending = still_pending;
            state.legacy_fallback_overrides = legacy_fallback_overrides;
            state.last_undecryptable = undecryptable_secrets.clone();
            self.compute_effective_locked(&state)
        };

        ServiceSettingsStartupReport {
            effective,
            warnings,
            undecryptable_secrets,
        }
    }

    /// Return current effective settings (`process env > persisted store > legacy fallback > default`).
    pub fn effective_settings(&self) -> ServiceSettings {
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.compute_effective_locked(&state)
    }

    /// Return current redacted frontend-safe settings.
    pub fn public_settings(&self) -> PublicServiceSettings {
        self.effective_settings().to_public()
    }

    /// Return diagnostics from the most recent load for any undecryptable secrets.
    pub fn undecryptable_secrets(&self) -> Vec<UndecryptableSecret> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .last_undecryptable
            .clone()
    }

    /// Merge `patch` onto stored settings, persist via DPAPI, and return the redacted projection.
    ///
    /// If the initial startup load failed, attempts a fresh reload first so existing recoverable
    /// secrets on disk are never accidentally overwritten.
    pub fn persist_patch(
        &self,
        patch: &ServiceSettingsPatch,
    ) -> Result<PublicServiceSettings, SettingsError> {
        self.persist_patch_with_clear(patch, ServiceSettingsSecretClear::default())
    }

    /// Merge `patch` onto stored settings while explicitly wiping any secrets marked in `clear`
    /// that are not replaced by a non-empty value in `patch`.
    pub fn persist_patch_with_clear(
        &self,
        patch: &ServiceSettingsPatch,
        clear: ServiceSettingsSecretClear,
    ) -> Result<PublicServiceSettings, SettingsError> {
        let _guard = self
            .op_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        let (base_stored, should_reload) = {
            let state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            (state.stored.clone(), state.startup_load_failed)
        };

        let mut current_stored = if should_reload {
            let reloaded =
                read_service_settings_with_report(self.paths.data_dir(), self.protector.as_ref())?;
            reloaded.settings
        } else {
            base_stored
        };

        let mut effective_clear = clear;
        for field in SecretField::ALL {
            if field
                .patch_value(patch)
                .is_some_and(|v| !v.trim().is_empty())
            {
                effective_clear.set_field(field, false);
            }
        }

        current_stored.clear_secrets(effective_clear);
        let merged = patch.apply_to(&current_stored);
        let written = write_service_settings_with_options(
            self.paths.data_dir(),
            &merged,
            effective_clear,
            self.protector.as_ref(),
        )?;

        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.stored = written;
        state.startup_load_failed = false;
        state.migration_pending = false;
        clear_resolved_fallbacks(&mut state, patch, effective_clear);
        Ok(self.compute_effective_locked(&state).to_public())
    }

    /// Explicitly wipe the selected persisted secret fields from both memory and disk.
    pub fn clear_secrets(
        &self,
        clear: ServiceSettingsSecretClear,
    ) -> Result<PublicServiceSettings, SettingsError> {
        self.persist_patch_with_clear(&ServiceSettingsPatch::default(), clear)
    }

    /// Explicitly wipe stored QWeather credentials (`qweatherApiKey` and `qweatherPrivateKey`).
    pub fn clear_qweather_secrets(&self) -> Result<PublicServiceSettings, SettingsError> {
        self.clear_secrets(ServiceSettingsSecretClear::qweather_secrets())
    }

    /// Explicitly wipe the stored DeepSeek API key (`deepseekApiKey`).
    pub fn clear_deepseek_api_key(&self) -> Result<PublicServiceSettings, SettingsError> {
        self.clear_secrets(ServiceSettingsSecretClear::deepseek_api_key())
    }

    fn compute_effective_locked(&self, state: &ManagerState) -> ServiceSettings {
        state.stored.resolve_with_env(|key| {
            if let Some(val) = self
                .process_env
                .get(key)
                .map(|v| v.trim())
                .filter(|v| !v.is_empty())
            {
                return Some(val.to_string());
            }
            state.legacy_fallback_overrides.get(key).cloned()
        })
    }
}

fn clear_resolved_fallbacks(
    state: &mut ManagerState,
    patch: &ServiceSettingsPatch,
    cleared: ServiceSettingsSecretClear,
) {
    for field in SecretField::ALL {
        let replaced = field
            .patch_value(patch)
            .is_some_and(|v| !v.trim().is_empty());
        if replaced || cleared.is_cleared(field) {
            state.legacy_fallback_overrides.remove(field.env_key());
            state
                .last_undecryptable
                .retain(|u| u.field_key != field.json_key());
        }
    }
}

/// Snapshot the 14 service environment variables from the current process environment.
pub fn capture_process_service_env() -> HashMap<String, String> {
    let mut map = HashMap::new();
    for name in SERVICE_ENVIRONMENT_NAMES {
        if let Ok(value) = env::var(name) {
            if !value.trim().is_empty() {
                map.insert(name.to_string(), value);
            }
        }
    }
    map
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::atomic::test_support::TestTempDir;
    use crate::dpapi::test_support::MockProtector;
    use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
    use base64::Engine as _;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn complete_settings(suffix: &str) -> ServiceSettings {
        ServiceSettings {
            qweather_api_key: format!("weather-secret-{suffix}"),
            qweather_api_host: format!("weather-{suffix}.example.com"),
            qweather_project_id: format!("project-{suffix}"),
            qweather_credential_id: format!("credential-{suffix}"),
            qweather_private_key: format!("private-secret-{suffix}"),
            deepseek_api_key: format!("deepseek-secret-{suffix}"),
            deepseek_base_url: format!("https://deepseek-{suffix}.example.com"),
            github_token: format!("github-secret-{suffix}"),
            qq_mail_address: format!("user-{suffix}@qq.com"),
            qq_mail_auth_code: format!("mail-auth-{suffix}"),
            qq_mail_imap_host: format!("imap-{suffix}.qq.com"),
            qq_mail_imap_port: format!("{}", 900 + suffix.len()),
            qq_mail_smtp_host: format!("smtp-{suffix}.qq.com"),
            qq_mail_smtp_port: format!("{}", 400 + suffix.len()),
        }
    }

    #[test]
    fn defaults_and_normalization_trim_and_discard_unknown_fields() {
        let defaults = ServiceSettings::default();
        assert_eq!(defaults.qweather_api_host, "devapi.qweather.com");
        assert_eq!(defaults.deepseek_base_url, "https://api.deepseek.com");
        assert_eq!(defaults.qq_mail_imap_host, "imap.qq.com");
        assert_eq!(defaults.qq_mail_imap_port, "993");
        assert_eq!(defaults.qq_mail_smtp_host, "smtp.qq.com");
        assert_eq!(defaults.qq_mail_smtp_port, "465");

        let val = serde_json::json!({
            "qweatherApiKey": "  weather-key  ",
            "qweatherApiHost": "  ",
            "qweatherProjectId": null,
            "qweatherCredentialId": false,
            "deepseekBaseUrl": 42,
            "qqMailAddress": "  user@qq.com  ",
            "unknown": "discard me"
        });
        let normalized = normalize_service_settings_value(&val);
        assert_eq!(normalized.qweather_api_key, "weather-key");
        assert_eq!(normalized.qweather_api_host, "devapi.qweather.com");
        assert_eq!(normalized.qweather_project_id, "");
        assert_eq!(normalized.deepseek_base_url, "https://api.deepseek.com");
        assert_eq!(normalized.qq_mail_address, "user@qq.com");
    }

    #[test]
    fn roundtrips_encrypted_file_without_plaintext_secrets() {
        let dir = TestTempDir::new("service-settings");
        let protector = MockProtector::available();
        let requested = complete_settings("one");

        let written = write_service_settings_with(dir.path(), &requested, &protector).unwrap();
        assert_eq!(written, requested);
        assert!(service_settings_file_exists(dir.path()).unwrap());

        let raw = fs::read_to_string(service_settings_path(dir.path())).unwrap();
        for secret in [
            &requested.qweather_api_key,
            &requested.qweather_private_key,
            &requested.deepseek_api_key,
            &requested.github_token,
            &requested.qq_mail_auth_code,
        ] {
            assert!(!raw.contains(secret));
        }

        let report = read_service_settings_with_report(dir.path(), &protector).unwrap();
        assert_eq!(report.settings, requested);
        assert!(report.undecryptable_secrets.is_empty());

        // Debug representation must also redact secrets.
        let debug_str = format!("{requested:?}");
        assert!(!debug_str.contains(&requested.qweather_api_key));
        assert!(debug_str.contains("[REDACTED]"));
    }

    #[test]
    fn handles_legacy_electron_ciphertext_gracefully_and_preserves_recoverable_entries() {
        let dir = TestTempDir::new("service-settings");
        let protector = MockProtector::rotating();
        let requested = complete_settings("one");
        write_service_settings_with(dir.path(), &requested, &protector).unwrap();

        let target = service_settings_path(dir.path());
        let mut persisted: Value =
            serde_json::from_str(&fs::read_to_string(&target).unwrap()).unwrap();
        // Inject a legacy Electron v10 ciphertext for qweatherApiKey and corrupt base64 for qqMailAuthCode.
        persisted["encrypted"]["qweatherApiKey"] =
            Value::String(BASE64_STANDARD.encode(b"v10\x01\x02\x03\x04"));
        persisted["encrypted"]["qqMailAuthCode"] = Value::String("not base64!?".to_string());
        fs::write(&target, serde_json::to_string_pretty(&persisted).unwrap()).unwrap();

        let report = read_service_settings_with_report(dir.path(), &protector).unwrap();
        assert_eq!(report.settings.qweather_api_key, "");
        assert_eq!(report.settings.qq_mail_auth_code, "");
        assert_eq!(report.settings.deepseek_api_key, requested.deepseek_api_key);
        assert_eq!(report.undecryptable_secrets.len(), 2);
        assert_eq!(
            report.undecryptable_secrets[0].reason,
            DecryptFailureReason::LegacyElectronCiphertext
        );
        assert_eq!(
            report.undecryptable_secrets[1].reason,
            DecryptFailureReason::InvalidBase64
        );

        // Public-only write preserves existing encrypted ciphertexts without rotating unchanged secrets.
        let before_count = protector.encryptions();
        let mut updated = report.settings.clone();
        updated.qweather_api_host = "updated.weather.example".to_string();
        write_service_settings_with(dir.path(), &updated, &protector).unwrap();
        assert_eq!(protector.encryptions(), before_count);
    }

    #[test]
    fn rejects_unsupported_versions_and_unavailable_storage_without_mutating() {
        let dir = TestTempDir::new("service-settings");
        let available = MockProtector::available();
        let requested = complete_settings("one");
        write_service_settings_with(dir.path(), &requested, &available).unwrap();

        let target = service_settings_path(dir.path());
        let mut persisted: Value =
            serde_json::from_str(&fs::read_to_string(&target).unwrap()).unwrap();
        persisted["version"] = serde_json::json!(2);
        let original = serde_json::to_string(&persisted).unwrap();
        fs::write(&target, &original).unwrap();

        let err = read_service_settings_with_report(dir.path(), &available).unwrap_err();
        assert!(matches!(
            err,
            SettingsError::UnsupportedVersion { version: 2, .. }
        ));
        assert_eq!(fs::read_to_string(&target).unwrap(), original);

        let write_err =
            write_service_settings_with(dir.path(), &ServiceSettings::default(), &available)
                .unwrap_err();
        assert!(matches!(
            write_err,
            SettingsError::UnsupportedVersion { version: 2, .. }
        ));
        assert_eq!(fs::read_to_string(&target).unwrap(), original);

        // Unavailable storage rejects writes with secrets before creating dir.
        let missing_dir = dir.path().join("not-created");
        let unavailable = MockProtector::unavailable();
        let unavail_err =
            write_service_settings_with(&missing_dir, &requested, &unavailable).unwrap_err();
        assert!(matches!(
            unavail_err,
            SettingsError::Dpapi(DpapiError::Unavailable)
        ));
        assert!(!missing_dir.exists());
    }

    #[test]
    fn public_projection_masks_all_secrets_with_exact_camel_case_keys() {
        let requested = complete_settings("one");
        let public = requested.to_public();
        let json = serde_json::to_value(&public).unwrap();
        let serialized = serde_json::to_string(&public).unwrap();

        assert!(!serialized.contains("weather-secret-one"));
        assert!(!serialized.contains("private-secret-one"));
        assert!(!serialized.contains("deepseek-secret-one"));
        assert!(!serialized.contains("github-secret-one"));
        assert!(!serialized.contains("mail-auth-one"));

        let obj = json.as_object().unwrap();
        let expected_keys = [
            "hasQWeatherApiKey",
            "qweatherApiHost",
            "qweatherProjectId",
            "qweatherCredentialId",
            "hasQWeatherPrivateKey",
            "hasDeepSeekApiKey",
            "deepseekBaseUrl",
            "hasGitHubToken",
            "qqMailAddress",
            "hasQqMailAuthCode",
            "qqMailImapHost",
            "qqMailImapPort",
            "qqMailSmtpHost",
            "qqMailSmtpPort",
        ];
        assert_eq!(obj.len(), expected_keys.len());
        for key in expected_keys {
            assert!(obj.contains_key(key), "missing key {key}");
        }
        assert_eq!(obj["hasQWeatherApiKey"], true);
        assert_eq!(obj["hasQqMailAuthCode"], true);
    }

    #[test]
    fn env_precedence_overrides_stored_only_with_nonblank_values() {
        let stored = complete_settings("stored");
        let env_map = HashMap::from([
            (
                "QWEATHER_API_KEY".to_string(),
                "  weather-env  ".to_string(),
            ),
            ("GITHUB_TOKEN".to_string(), "   ".to_string()),
            ("DEEPSEEK_BASE_URL".to_string(), "\t".to_string()),
        ]);

        let resolved = stored.resolve_with_env(|k| env_map.get(k).cloned());
        assert_eq!(resolved.qweather_api_key, "weather-env");
        assert_eq!(resolved.github_token, stored.github_token);
        assert_eq!(resolved.deepseek_base_url, stored.deepseek_base_url);
    }

    #[test]
    fn parses_reg_exe_query_stdout_correctly() {
        let stdout = "\r\nHKEY_CURRENT_USER\\Environment\r\n    QWEATHER_API_KEY    REG_SZ    secret-123  \r\n";
        assert_eq!(
            parse_reg_query_value(stdout, "QWEATHER_API_KEY"),
            "secret-123"
        );
        assert_eq!(parse_reg_query_value(stdout, "OTHER"), "");
    }

    #[test]
    fn manager_migrates_from_legacy_hkcu_on_first_run_and_falls_back_for_v10_secrets() {
        let dir = TestTempDir::new("service-settings");
        let paths = WinPlatePaths::new(dir.path());
        let protector = Arc::new(MockProtector::available());
        let legacy_calls = Arc::new(AtomicUsize::new(0));
        let legacy_calls_clone = Arc::clone(&legacy_calls);

        let process_env = HashMap::from([(
            "QWEATHER_API_KEY".to_string(),
            "process-weather".to_string(),
        )]);
        let legacy_reader: LegacyEnvReader = Arc::new(move || {
            legacy_calls_clone.fetch_add(1, Ordering::SeqCst);
            Ok(BTreeMap::from([
                ("QWEATHER_API_KEY".to_string(), "legacy-weather".to_string()),
                (
                    "DEEPSEEK_API_KEY".to_string(),
                    "legacy-deepseek".to_string(),
                ),
                ("GITHUB_TOKEN".to_string(), "legacy-github".to_string()),
            ]))
        });

        let manager = ServiceSettingsManager::with_dependencies(
            paths.clone(),
            protector.clone(),
            process_env.clone(),
            legacy_reader.clone(),
            true,
        );

        let report = manager.load_for_startup();
        assert!(report.warnings.is_empty());
        assert_eq!(report.effective.qweather_api_key, "process-weather");
        assert_eq!(report.effective.deepseek_api_key, "legacy-deepseek");
        assert_eq!(report.effective.github_token, "legacy-github");
        assert_eq!(legacy_calls.load(Ordering::SeqCst), 1);
        assert!(service_settings_file_exists(dir.path()).unwrap());

        // Simulated restart with existing file ignores HKCU\Environment completely.
        let manager2 = ServiceSettingsManager::with_dependencies(
            paths.clone(),
            protector.clone(),
            HashMap::new(),
            legacy_reader.clone(),
            true,
        );
        let report2 = manager2.load_for_startup();
        assert_eq!(legacy_calls.load(Ordering::SeqCst), 1);
        assert_eq!(report2.effective.qweather_api_key, "legacy-weather");
        assert_eq!(report2.effective.deepseek_api_key, "legacy-deepseek");

        // Now simulate a legacy Electron `v10` ciphertext left in service-settings.json:
        // startup must NOT panic, must report undecryptable secret, and must fall back cleanly.
        let target = service_settings_path(dir.path());
        let mut persisted: Value =
            serde_json::from_str(&fs::read_to_string(&target).unwrap()).unwrap();
        persisted["encrypted"]["deepseekApiKey"] =
            Value::String(BASE64_STANDARD.encode(b"v10\xaa\xbb\xcc"));
        fs::write(&target, serde_json::to_string_pretty(&persisted).unwrap()).unwrap();

        let manager3 = ServiceSettingsManager::with_dependencies(
            paths,
            protector,
            HashMap::new(),
            legacy_reader,
            true,
        );
        let report3 = manager3.load_for_startup();
        assert_eq!(report3.undecryptable_secrets.len(), 1);
        assert_eq!(report3.undecryptable_secrets[0].field_key, "deepseekApiKey");
        assert_eq!(report3.effective.deepseek_api_key, "legacy-deepseek");
        assert!(!report3.warnings.is_empty());

        // Re-entry via persist_patch replaces the legacy blob cleanly.
        let updated_public = manager3
            .persist_patch(&ServiceSettingsPatch {
                deepseek_api_key: Some("fresh-deepseek-key".to_string()),
                ..Default::default()
            })
            .unwrap();
        assert!(updated_public.has_deepseek_api_key);
        assert_eq!(
            manager3.effective_settings().deepseek_api_key,
            "fresh-deepseek-key"
        );
        assert!(manager3.undecryptable_secrets().is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn windows_dpapi_roundtrips_service_settings() {
        let dir = TestTempDir::new("service-settings");
        let requested = complete_settings("win-dpapi");

        write_service_settings(dir.path(), &requested).unwrap();
        let loaded = read_service_settings(dir.path()).unwrap();
        assert_eq!(loaded, requested);
    }

    #[test]
    fn changing_one_secret_rotates_only_that_ciphertext_and_maps_env() {
        let dir = TestTempDir::new("service-settings");
        let protector = MockProtector::rotating();
        let requested = complete_settings("one");
        write_service_settings_with(dir.path(), &requested, &protector).unwrap();
        let target = service_settings_path(dir.path());
        let before: Value = serde_json::from_str(&fs::read_to_string(&target).unwrap()).unwrap();

        let mut updated = read_service_settings_with_report(dir.path(), &protector)
            .unwrap()
            .settings;
        updated.deepseek_api_key = "changed-deepseek-secret".to_string();
        write_service_settings_with(dir.path(), &updated, &protector).unwrap();

        let after: Value = serde_json::from_str(&fs::read_to_string(&target).unwrap()).unwrap();
        assert_eq!(
            after["encrypted"]["qweatherApiKey"],
            before["encrypted"]["qweatherApiKey"]
        );
        assert_eq!(
            after["encrypted"]["qweatherPrivateKey"],
            before["encrypted"]["qweatherPrivateKey"]
        );
        assert_ne!(
            after["encrypted"]["deepseekApiKey"],
            before["encrypted"]["deepseekApiKey"]
        );
        assert_eq!(protector.encryptions(), 6);

        let env_map = updated.to_environment();
        assert_eq!(env_map.len(), SERVICE_ENVIRONMENT_NAMES.len());
        assert_eq!(
            env_map.get("DEEPSEEK_API_KEY").map(String::as_str),
            Some("changed-deepseek-secret")
        );
    }

    #[test]
    fn concurrent_writes_never_fail_and_leave_one_complete_payload() {
        let dir = TestTempDir::new("service-settings");
        let protector = Arc::new(MockProtector::available());
        let first = complete_settings("one");
        let second = complete_settings("two");

        std::thread::scope(|scope| {
            for idx in 0..16 {
                let dir_path = dir.path();
                let prot = Arc::clone(&protector);
                let payload = if idx % 2 == 0 { &first } else { &second };
                scope.spawn(move || {
                    write_service_settings_with(dir_path, payload, prot.as_ref()).unwrap();
                });
            }
        });

        let loaded = read_service_settings_with_report(dir.path(), protector.as_ref())
            .unwrap()
            .settings;
        assert!(loaded == first || loaded == second);
        let entries: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec![SERVICE_SETTINGS_FILE_NAME]);
    }

    #[test]
    fn manager_blocks_save_after_startup_failure_until_reload_and_skips_registry_on_non_windows() {
        let dir = TestTempDir::new("service-settings");
        let paths = WinPlatePaths::new(dir.path());
        let initial_protector = MockProtector::available();
        let initial = complete_settings("preserved");
        write_service_settings_with(dir.path(), &initial, &initial_protector).unwrap();

        struct ToggleProtector(std::sync::atomic::AtomicBool, MockProtector);
        impl SecretProtector for ToggleProtector {
            fn is_available(&self) -> bool {
                self.0.load(Ordering::SeqCst)
            }
            fn encrypt_string(&self, plaintext: &str) -> Result<Vec<u8>, DpapiError> {
                if !self.is_available() {
                    return Err(DpapiError::Unavailable);
                }
                self.1.encrypt_string(plaintext)
            }
            fn decrypt_string(&self, ciphertext: &[u8]) -> Result<String, DpapiError> {
                if !self.is_available() {
                    return Err(DpapiError::Unavailable);
                }
                self.1.decrypt_string(ciphertext)
            }
        }

        let toggle = Arc::new(ToggleProtector(
            std::sync::atomic::AtomicBool::new(false),
            MockProtector::available(),
        ));
        let legacy_calls = Arc::new(AtomicUsize::new(0));
        let legacy_calls_clone = Arc::clone(&legacy_calls);
        let legacy_reader: LegacyEnvReader = Arc::new(move || {
            legacy_calls_clone.fetch_add(1, Ordering::SeqCst);
            Ok(BTreeMap::new())
        });

        // Non-Windows skips HKCU registry even if file doesn't exist, and startup failure
        // prevents persist_patch from clobbering disk secrets until storage recovers.
        let manager = ServiceSettingsManager::with_dependencies(
            paths,
            toggle.clone(),
            HashMap::from([("QWEATHER_API_KEY".to_string(), "env-key".to_string())]),
            legacy_reader,
            false,
        );

        let startup = manager.load_for_startup();
        assert!(!startup.warnings.is_empty());
        assert_eq!(startup.effective.qweather_api_key, "env-key");
        assert_eq!(legacy_calls.load(Ordering::SeqCst), 0);

        let rejected = manager.persist_patch(&ServiceSettingsPatch {
            deepseek_base_url: Some("https://blocked.example".to_string()),
            ..Default::default()
        });
        assert!(rejected.is_err());
        assert_eq!(
            read_service_settings_with_report(dir.path(), &initial_protector)
                .unwrap()
                .settings
                .deepseek_base_url,
            initial.deepseek_base_url
        );

        toggle.0.store(true, Ordering::SeqCst);
        let recovered = manager
            .persist_patch(&ServiceSettingsPatch {
                deepseek_base_url: Some("https://recovered.example".to_string()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(recovered.deepseek_base_url, "https://recovered.example");
        assert!(recovered.has_deepseek_api_key);
        assert_eq!(
            manager.effective_settings().deepseek_api_key,
            initial.deepseek_api_key
        );
    }

    #[test]
    fn explicit_secret_clearing_wipes_target_secrets_while_preserving_others() {
        let dir = TestTempDir::new("service-settings-clear");
        let paths = WinPlatePaths::new(dir.path());
        let protector = Arc::new(MockProtector::available());
        let legacy_reader: LegacyEnvReader = Arc::new(|| Ok(BTreeMap::new()));
        let manager = ServiceSettingsManager::with_dependencies(
            paths,
            protector.clone(),
            HashMap::new(),
            legacy_reader,
            false,
        );

        let initial = complete_settings("initial");
        write_service_settings_with(dir.path(), &initial, protector.as_ref()).unwrap();
        manager.load_for_startup();

        // Changing QWeather host without new secrets clears old QWeather secrets only.
        let after_weather_clear = manager
            .persist_patch_with_clear(
                &ServiceSettingsPatch {
                    qweather_api_host: Some("custom.qweather.example".to_string()),
                    ..Default::default()
                },
                ServiceSettingsSecretClear::qweather_secrets(),
            )
            .unwrap();
        assert!(!after_weather_clear.has_qweather_api_key);
        assert!(!after_weather_clear.has_qweather_private_key);
        assert_eq!(
            after_weather_clear.qweather_api_host,
            "custom.qweather.example"
        );
        assert!(after_weather_clear.has_deepseek_api_key);
        assert!(after_weather_clear.has_github_token);
        assert!(after_weather_clear.has_qq_mail_auth_code);

        // Reloading from disk confirms ciphertexts were actually removed.
        let reloaded = read_service_settings_with_report(dir.path(), protector.as_ref())
            .unwrap()
            .settings;
        assert_eq!(reloaded.qweather_api_key, "");
        assert_eq!(reloaded.qweather_private_key, "");
        assert_eq!(reloaded.deepseek_api_key, initial.deepseek_api_key);
        assert_eq!(reloaded.github_token, initial.github_token);
        assert_eq!(reloaded.qq_mail_auth_code, initial.qq_mail_auth_code);

        // Supplying one new secret alongside clear preserves the newly supplied secret while
        // wiping the omitted one, and clear_deepseek_api_key wipes DeepSeek cleanly.
        let replaced_one = manager
            .persist_patch_with_clear(
                &ServiceSettingsPatch {
                    qweather_api_key: Some("brand-new-api-key".to_string()),
                    ..Default::default()
                },
                ServiceSettingsSecretClear::qweather_secrets(),
            )
            .unwrap();
        assert!(replaced_one.has_qweather_api_key);
        assert!(!replaced_one.has_qweather_private_key);
        assert_eq!(
            manager.effective_settings().qweather_api_key,
            "brand-new-api-key"
        );

        let cleared_deepseek = manager.clear_deepseek_api_key().unwrap();
        assert!(!cleared_deepseek.has_deepseek_api_key);
        assert_eq!(manager.effective_settings().deepseek_api_key, "");
        assert!(manager.clear_qweather_secrets().unwrap().has_github_token);
        assert_eq!(manager.effective_settings().qweather_api_key, "");
    }

    #[test]
    fn explicit_clear_removes_legacy_fallback_and_undecryptable_entries() {
        let dir = TestTempDir::new("service-settings-clear-legacy");
        let paths = WinPlatePaths::new(dir.path());
        let protector = Arc::new(MockProtector::available());
        let initial = complete_settings("legacy");
        write_service_settings_with(dir.path(), &initial, protector.as_ref()).unwrap();

        let target = service_settings_path(dir.path());
        let mut persisted: Value =
            serde_json::from_str(&fs::read_to_string(&target).unwrap()).unwrap();
        persisted["encrypted"]["deepseekApiKey"] =
            Value::String(BASE64_STANDARD.encode(b"v10\x01\x02\x03"));
        fs::write(&target, serde_json::to_string_pretty(&persisted).unwrap()).unwrap();

        let legacy_reader: LegacyEnvReader = Arc::new(|| {
            Ok(BTreeMap::from([(
                "DEEPSEEK_API_KEY".to_string(),
                "stale-legacy-deepseek-key".to_string(),
            )]))
        });
        let manager = ServiceSettingsManager::with_dependencies(
            paths,
            protector.clone(),
            HashMap::new(),
            legacy_reader,
            true,
        );

        let startup = manager.load_for_startup();
        assert_eq!(
            startup.effective.deepseek_api_key,
            "stale-legacy-deepseek-key"
        );
        assert_eq!(manager.undecryptable_secrets().len(), 1);

        let cleared = manager
            .persist_patch_with_clear(
                &ServiceSettingsPatch {
                    deepseek_base_url: Some("https://new.deepseek.example".to_string()),
                    ..Default::default()
                },
                ServiceSettingsSecretClear::deepseek_api_key(),
            )
            .unwrap();
        assert!(!cleared.has_deepseek_api_key);
        assert_eq!(manager.effective_settings().deepseek_api_key, "");
        assert!(manager.undecryptable_secrets().is_empty());

        let persisted_after: Value =
            serde_json::from_str(&fs::read_to_string(&target).unwrap()).unwrap();
        assert!(persisted_after["encrypted"].get("deepseekApiKey").is_none());
    }
}
