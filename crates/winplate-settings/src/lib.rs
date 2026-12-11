//! WinPlate Windows application settings, DPAPI secret storage, and legacy migrations.

pub mod app_settings;
mod atomic;
pub mod dpapi;
pub mod error;
pub mod health_token;
pub mod paths;
pub mod service_settings;

pub use app_settings::{
    default_settings, normalize_settings, read_legacy_appearance, read_settings,
    validate_settings_input, write_settings, write_settings_value, AppSettings, AppearanceConfig,
    AppearanceSummary, GitHubIntegrationConfig, IntegrationsConfig, LegacyAppearanceSettings,
    ModulesConfig, SETTINGS_VERSION,
};
pub use dpapi::{
    protect_bytes, protect_string_base64, unprotect_bytes, unprotect_string_base64,
    SecretProtector, WindowsDpapiProtector,
};
pub use error::{DpapiError, SettingsError};
pub use health_token::{
    generate_health_sync_token, load_or_create_health_sync_token,
    load_or_create_health_sync_token_with,
};
pub use paths::{
    resolve_data_dir, WinPlatePaths, DB_FILE_NAME, HEALTH_SYNC_TOKEN_FILE_NAME,
    HEART_RATE_HISTORY_FILE_NAME, LEGACY_APPEARANCE_FILE_NAME, SERVICE_SETTINGS_FILE_NAME,
    SETTINGS_FILE_NAME,
};
pub use service_settings::{
    capture_process_service_env, read_service_settings, read_service_settings_with_report,
    read_windows_service_environment, service_settings_file_exists, write_service_settings,
    write_service_settings_clearing, write_service_settings_with,
    write_service_settings_with_options, DecryptFailureReason, PublicServiceSettings, SecretField,
    ServiceSettings, ServiceSettingsManager, ServiceSettingsPatch, ServiceSettingsReadReport,
    ServiceSettingsSecretClear, ServiceSettingsStartupReport, UndecryptableSecret,
    SERVICE_ENVIRONMENT_NAMES, SERVICE_SETTINGS_VERSION,
};
