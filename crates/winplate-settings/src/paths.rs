use std::env;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use crate::error::SettingsError;

/// Canonical SQLite database file name inside the WinPlate data directory.
pub const DB_FILE_NAME: &str = "winplate.db";
/// Canonical application settings JSON file name.
pub const SETTINGS_FILE_NAME: &str = "settings.json";
/// Legacy Electron appearance settings JSON file name migrated on first load.
pub const LEGACY_APPEARANCE_FILE_NAME: &str = "appearance.json";
/// Canonical service credentials & endpoint settings JSON file name.
pub const SERVICE_SETTINGS_FILE_NAME: &str = "service-settings.json";
/// Canonical health-sync pairing token JSON file name.
pub const HEALTH_SYNC_TOKEN_FILE_NAME: &str = "health-sync-token.json";
/// Canonical 7-day heart-rate history JSON file name.
pub const HEART_RATE_HISTORY_FILE_NAME: &str = "health-heart-rate-history.json";

const APP_DIR_NAME: &str = "WinPlate";

/// Resolved filesystem paths for WinPlate user data, settings, secrets, and database storage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WinPlatePaths {
    data_dir: PathBuf,
}

impl WinPlatePaths {
    /// Construct paths rooted at an explicit `data_dir` (useful in tests and custom setups).
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        Self {
            data_dir: data_dir.into(),
        }
    }

    /// Resolve WinPlate paths using the current process environment.
    ///
    /// Precedence:
    /// 1. `WINPLATE_DATA_DIR` (if set and non-empty after trimming)
    /// 2. Windows: `%APPDATA%\WinPlate` (falling back to `%USERPROFILE%\AppData\Roaming\WinPlate`)
    /// 3. Non-Windows fallback for CI/dev portability (`$HOME/Library/Application Support/WinPlate` on macOS,
    ///    `$XDG_DATA_HOME/WinPlate` or `$HOME/.local/share/WinPlate` on Linux/Unix)
    pub fn resolve() -> Result<Self, SettingsError> {
        Self::resolve_with(|key| env::var_os(key).map(os_string_to_lossy))
    }

    /// Resolve WinPlate paths using a custom environment lookup closure.
    ///
    /// Keeps unit tests isolated from process-wide environment mutations.
    pub fn resolve_with<F>(lookup: F) -> Result<Self, SettingsError>
    where
        F: Fn(&str) -> Option<String>,
    {
        let data_dir = resolve_data_dir_with(lookup)?;
        Ok(Self { data_dir })
    }

    /// Root user data directory.
    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    /// Ensure the root data directory exists on disk.
    pub fn ensure_data_dir(&self) -> Result<(), SettingsError> {
        fs::create_dir_all(&self.data_dir).map_err(|source| SettingsError::Io {
            context: "creating WinPlate data directory",
            source,
        })
    }

    /// Path to `winplate.db`.
    pub fn db_path(&self) -> PathBuf {
        self.data_dir.join(DB_FILE_NAME)
    }

    /// Path to `settings.json`.
    pub fn settings_path(&self) -> PathBuf {
        self.data_dir.join(SETTINGS_FILE_NAME)
    }

    /// Path to legacy `appearance.json`.
    pub fn legacy_appearance_path(&self) -> PathBuf {
        self.data_dir.join(LEGACY_APPEARANCE_FILE_NAME)
    }

    /// Path to `service-settings.json`.
    pub fn service_settings_path(&self) -> PathBuf {
        self.data_dir.join(SERVICE_SETTINGS_FILE_NAME)
    }

    /// Path to `health-sync-token.json`.
    pub fn health_sync_token_path(&self) -> PathBuf {
        self.data_dir.join(HEALTH_SYNC_TOKEN_FILE_NAME)
    }

    /// Path to `health-heart-rate-history.json`.
    pub fn health_heart_rate_history_path(&self) -> PathBuf {
        self.data_dir.join(HEART_RATE_HISTORY_FILE_NAME)
    }
}

/// Resolve the WinPlate data directory using the process environment.
pub fn resolve_data_dir() -> Result<PathBuf, SettingsError> {
    resolve_data_dir_with(|key| env::var_os(key).map(os_string_to_lossy))
}

/// Resolve the WinPlate data directory using a custom environment lookup function.
pub fn resolve_data_dir_with<F>(lookup: F) -> Result<PathBuf, SettingsError>
where
    F: Fn(&str) -> Option<String>,
{
    if let Some(explicit) = non_empty_env(&lookup, "WINPLATE_DATA_DIR") {
        return Ok(expand_tilde(&explicit, &lookup));
    }

    resolve_platform_default_dir(&lookup)
}

#[cfg(windows)]
fn resolve_platform_default_dir<F>(lookup: &F) -> Result<PathBuf, SettingsError>
where
    F: Fn(&str) -> Option<String>,
{
    if let Some(appdata) = non_empty_env(lookup, "APPDATA") {
        return Ok(PathBuf::from(appdata).join(APP_DIR_NAME));
    }
    if let Some(profile) = non_empty_env(lookup, "USERPROFILE") {
        return Ok(PathBuf::from(profile)
            .join("AppData")
            .join("Roaming")
            .join(APP_DIR_NAME));
    }
    Err(SettingsError::DataDirUnavailable)
}

#[cfg(target_os = "macos")]
fn resolve_platform_default_dir<F>(lookup: &F) -> Result<PathBuf, SettingsError>
where
    F: Fn(&str) -> Option<String>,
{
    let home = non_empty_env(lookup, "HOME").ok_or(SettingsError::DataDirUnavailable)?;
    Ok(PathBuf::from(home)
        .join("Library")
        .join("Application Support")
        .join(APP_DIR_NAME))
}

#[cfg(all(not(windows), not(target_os = "macos")))]
fn resolve_platform_default_dir<F>(lookup: &F) -> Result<PathBuf, SettingsError>
where
    F: Fn(&str) -> Option<String>,
{
    if let Some(xdg) = non_empty_env(lookup, "XDG_DATA_HOME") {
        return Ok(PathBuf::from(xdg).join(APP_DIR_NAME));
    }
    let home = non_empty_env(lookup, "HOME").ok_or(SettingsError::DataDirUnavailable)?;
    Ok(PathBuf::from(home)
        .join(".local")
        .join("share")
        .join(APP_DIR_NAME))
}

fn non_empty_env<F>(lookup: &F, key: &str) -> Option<String>
where
    F: Fn(&str) -> Option<String>,
{
    lookup(key)
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn expand_tilde<F>(raw: &str, lookup: &F) -> PathBuf
where
    F: Fn(&str) -> Option<String>,
{
    let home = non_empty_env(lookup, "USERPROFILE").or_else(|| non_empty_env(lookup, "HOME"));
    let Some(home_dir) = home else {
        return PathBuf::from(raw);
    };

    if raw == "~" {
        return PathBuf::from(home_dir);
    }
    if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")) {
        return PathBuf::from(home_dir).join(rest);
    }
    PathBuf::from(raw)
}

fn os_string_to_lossy(value: OsString) -> String {
    value.to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn lookup_from<'a>(entries: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        let map: HashMap<&str, &str> = entries.iter().copied().collect();
        move |key: &str| map.get(key).map(|v| (*v).to_string())
    }

    #[test]
    fn explicit_winplate_data_dir_takes_precedence_and_trims() {
        let paths = WinPlatePaths::resolve_with(lookup_from(&[
            ("WINPLATE_DATA_DIR", "  C:\\Custom\\WinPlateData  "),
            ("APPDATA", "C:\\Users\\kiko\\AppData\\Roaming"),
        ]))
        .expect("paths should resolve");

        assert_eq!(paths.data_dir(), Path::new("C:\\Custom\\WinPlateData"));
        assert_eq!(
            paths.db_path(),
            Path::new("C:\\Custom\\WinPlateData").join("winplate.db")
        );
        assert_eq!(
            paths.settings_path(),
            Path::new("C:\\Custom\\WinPlateData").join("settings.json")
        );
        assert_eq!(
            paths.service_settings_path(),
            Path::new("C:\\Custom\\WinPlateData").join("service-settings.json")
        );
        assert_eq!(
            paths.health_sync_token_path(),
            Path::new("C:\\Custom\\WinPlateData").join("health-sync-token.json")
        );
        assert_eq!(
            paths.health_heart_rate_history_path(),
            Path::new("C:\\Custom\\WinPlateData").join("health-heart-rate-history.json")
        );
    }

    #[test]
    fn blank_winplate_data_dir_falls_back_to_platform_default() {
        #[cfg(windows)]
        let env = [
            ("WINPLATE_DATA_DIR", "   "),
            ("APPDATA", "C:\\Users\\kiko\\AppData\\Roaming"),
        ];
        #[cfg(not(windows))]
        let env = [("WINPLATE_DATA_DIR", "   "), ("HOME", "/home/kiko")];

        let paths = WinPlatePaths::resolve_with(lookup_from(&env)).expect("paths should resolve");

        #[cfg(windows)]
        assert_eq!(
            paths.data_dir(),
            Path::new("C:\\Users\\kiko\\AppData\\Roaming").join("WinPlate")
        );
        #[cfg(target_os = "macos")]
        assert_eq!(
            paths.data_dir(),
            Path::new("/home/kiko/Library/Application Support/WinPlate")
        );
        #[cfg(all(not(windows), not(target_os = "macos")))]
        assert_eq!(
            paths.data_dir(),
            Path::new("/home/kiko/.local/share/WinPlate")
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_falls_back_to_userprofile_when_appdata_missing() {
        let paths = WinPlatePaths::resolve_with(lookup_from(&[("USERPROFILE", "C:\\Users\\kiko")]))
            .expect("should fall back to USERPROFILE");
        assert_eq!(
            paths.data_dir(),
            Path::new("C:\\Users\\kiko\\AppData\\Roaming\\WinPlate")
        );
    }

    #[test]
    fn expands_tilde_in_winplate_data_dir() {
        let paths = WinPlatePaths::resolve_with(lookup_from(&[
            ("WINPLATE_DATA_DIR", "~/winplate-dev"),
            ("USERPROFILE", "C:\\Users\\kiko"),
            ("HOME", "/home/kiko"),
        ]))
        .expect("tilde should expand");

        assert_eq!(
            paths.data_dir(),
            Path::new(if cfg!(windows) {
                "C:\\Users\\kiko"
            } else {
                "/home/kiko"
            })
            .join("winplate-dev")
        );
    }

    #[test]
    fn missing_all_dir_env_vars_returns_error() {
        let err = WinPlatePaths::resolve_with(lookup_from(&[])).unwrap_err();
        assert!(matches!(err, SettingsError::DataDirUnavailable));
    }
}
