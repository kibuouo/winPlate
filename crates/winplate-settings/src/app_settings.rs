use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use winplate_core::modules::{
    clamp_refresh_seconds, default_module_order, normalize_module_order, MODULES,
};

use crate::atomic::{atomic_write_bytes, serialize_path_write};
use crate::error::SettingsError;
use crate::paths::{LEGACY_APPEARANCE_FILE_NAME, SETTINGS_FILE_NAME};

/// Current `settings.json` schema version.
pub const SETTINGS_VERSION: u32 = 1;
/// Default GitHub integration username.
pub const DEFAULT_GITHUB_USERNAME: &str = "kibuouo";

/// Allowed window opacity range.
pub const MIN_OPACITY: f64 = 0.65;
pub const MAX_OPACITY: f64 = 1.0;
pub const DEFAULT_OPACITY: f64 = 0.94;

/// Allowed theme preference strings.
pub const VALID_THEMES: [&str; 3] = ["system", "dark", "light"];
/// Allowed accent palette names.
pub const VALID_ACCENTS: [&str; 5] = ["green", "blue", "purple", "rose", "orange"];
/// Allowed layout density names.
pub const VALID_DENSITIES: [&str; 2] = ["comfortable", "compact"];

/// Legacy `appearance.json` mail refresh bounds (`apps/Windows/src/main/appearanceSettings.js`).
pub const DEFAULT_MAIL_AUTO_REFRESH_SECONDS: u32 = 30;
pub const MIN_MAIL_AUTO_REFRESH_SECONDS: u32 = 15;
pub const MAX_MAIL_AUTO_REFRESH_SECONDS: u32 = 30 * 60;

/// Versioned application settings persisted in `settings.json`.
///
/// Mirrors `apps/Windows/src/main/settingsStore.js` and excludes all secret tokens.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppSettings {
    pub version: u32,
    pub appearance: AppearanceConfig,
    pub modules: ModulesConfig,
    pub integrations: IntegrationsConfig,
}

impl Default for AppSettings {
    fn default() -> Self {
        default_settings()
    }
}

/// Visual appearance preferences.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppearanceConfig {
    pub theme: String,
    pub accent: String,
    pub opacity: f64,
    pub density: String,
}

/// Per-module enablement, display order, and polling intervals.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModulesConfig {
    pub enabled: BTreeMap<String, bool>,
    pub order: Vec<String>,
    pub refresh_seconds: BTreeMap<String, u32>,
}

/// Public integration preferences (never includes credentials).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IntegrationsConfig {
    pub github: GitHubIntegrationConfig,
}

/// Public GitHub integration preferences.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitHubIntegrationConfig {
    pub username: String,
}

/// Compact appearance settings shape used by `appearance:get-settings` / `appearance:save-settings`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppearanceSummary {
    pub theme: String,
    pub accent: String,
    pub mail_auto_refresh_seconds: u32,
}

/// Legacy `appearance.json` payload (`apps/Windows/src/main/appearanceSettings.js`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LegacyAppearanceSettings {
    pub theme: String,
    pub mail_auto_refresh_seconds: u32,
}

impl Default for LegacyAppearanceSettings {
    fn default() -> Self {
        Self {
            theme: "system".to_string(),
            mail_auto_refresh_seconds: DEFAULT_MAIL_AUTO_REFRESH_SECONDS,
        }
    }
}

/// Build canonical default [`AppSettings`] matching `settingsStore.defaultSettings()`.
pub fn default_settings() -> AppSettings {
    let mut enabled = BTreeMap::new();
    let mut refresh_seconds = BTreeMap::new();
    for module in &MODULES {
        enabled.insert(module.id.to_string(), module.default_enabled);
        refresh_seconds.insert(module.id.to_string(), module.default_refresh_seconds);
    }

    AppSettings {
        version: SETTINGS_VERSION,
        appearance: AppearanceConfig {
            theme: "system".to_string(),
            accent: "green".to_string(),
            opacity: DEFAULT_OPACITY,
            density: "comfortable".to_string(),
        },
        modules: ModulesConfig {
            enabled,
            order: default_module_order()
                .into_iter()
                .map(str::to_string)
                .collect(),
            refresh_seconds,
        },
        integrations: IntegrationsConfig {
            github: GitHubIntegrationConfig {
                username: DEFAULT_GITHUB_USERNAME.to_string(),
            },
        },
    }
}

/// Validate a GitHub username against `/^[A-Za-z0-9](?:[A-Za-z0-9-]{0,37}[A-Za-z0-9])?$/`.
pub fn is_valid_github_username(username: &str) -> bool {
    let bytes = username.as_bytes();
    if bytes.is_empty() || bytes.len() > 39 {
        return false;
    }
    if !bytes[0].is_ascii_alphanumeric() || !bytes[bytes.len() - 1].is_ascii_alphanumeric() {
        return false;
    }
    bytes
        .iter()
        .all(|&b| b.is_ascii_alphanumeric() || b == b'-')
}

fn clamp_f64(value: Option<f64>, fallback: f64, minimum: f64, maximum: f64) -> f64 {
    match value {
        Some(v) if v.is_finite() => v.clamp(minimum, maximum),
        _ => fallback,
    }
}

fn pick_allowlisted(candidate: Option<&str>, allowlist: &[&str], fallback: &str) -> String {
    match candidate {
        Some(val) if allowlist.contains(&val) => val.to_string(),
        _ => fallback.to_string(),
    }
}

/// Normalize an untyped JSON settings payload against `fallback`.
///
/// Enforces allowlists for `theme`/`accent`/`density`, clamps `opacity` (`0.65..=1.0`) and
/// per-module `refreshSeconds`, deduplicates/completes `modules.order` across all 7 canonical
/// modules, validates GitHub usernames, and drops unknown/secret fields (e.g. `notificationDigest`,
/// `integrations.github.token`).
pub fn normalize_settings(value: &Value, fallback: &AppSettings) -> AppSettings {
    let source = value.as_object();
    let appearance_obj = source
        .and_then(|o| o.get("appearance"))
        .and_then(Value::as_object);
    let modules_obj = source
        .and_then(|o| o.get("modules"))
        .and_then(Value::as_object);
    let enabled_obj = modules_obj
        .and_then(|m| m.get("enabled"))
        .and_then(Value::as_object);
    let intervals_obj = modules_obj
        .and_then(|m| m.get("refreshSeconds"))
        .and_then(Value::as_object);
    let github_obj = source
        .and_then(|o| o.get("integrations"))
        .and_then(Value::as_object)
        .and_then(|i| i.get("github"))
        .and_then(Value::as_object);

    let theme = pick_allowlisted(
        appearance_obj
            .and_then(|a| a.get("theme"))
            .and_then(Value::as_str),
        &VALID_THEMES,
        &fallback.appearance.theme,
    );
    let accent = pick_allowlisted(
        appearance_obj
            .and_then(|a| a.get("accent"))
            .and_then(Value::as_str),
        &VALID_ACCENTS,
        &fallback.appearance.accent,
    );
    let opacity = clamp_f64(
        appearance_obj
            .and_then(|a| a.get("opacity"))
            .and_then(Value::as_f64),
        fallback.appearance.opacity,
        MIN_OPACITY,
        MAX_OPACITY,
    );
    let density = pick_allowlisted(
        appearance_obj
            .and_then(|a| a.get("density"))
            .and_then(Value::as_str),
        &VALID_DENSITIES,
        &fallback.appearance.density,
    );

    let mut enabled = BTreeMap::new();
    let mut refresh_seconds = BTreeMap::new();
    for module in &MODULES {
        let fb_enabled = fallback
            .modules
            .enabled
            .get(module.id)
            .copied()
            .unwrap_or(module.default_enabled);
        let is_enabled = enabled_obj
            .and_then(|e| e.get(module.id))
            .and_then(Value::as_bool)
            .unwrap_or(fb_enabled);
        enabled.insert(module.id.to_string(), is_enabled);

        let fb_refresh = fallback
            .modules
            .refresh_seconds
            .get(module.id)
            .copied()
            .unwrap_or(module.default_refresh_seconds);
        let candidate_refresh = intervals_obj
            .and_then(|i| i.get(module.id))
            .and_then(Value::as_f64);
        let clamped_refresh = clamp_refresh_seconds(module, candidate_refresh, fb_refresh);
        refresh_seconds.insert(module.id.to_string(), clamped_refresh);
    }

    let order = match modules_obj
        .and_then(|m| m.get("order"))
        .and_then(Value::as_array)
    {
        Some(arr) => {
            let requested: Vec<&str> = arr.iter().filter_map(Value::as_str).collect();
            normalize_module_order(&requested)
        }
        None => normalize_module_order(&fallback.modules.order),
    };

    let raw_username = github_obj
        .and_then(|g| g.get("username"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback.integrations.github.username.as_str());
    let username = if is_valid_github_username(raw_username) {
        raw_username.to_string()
    } else if is_valid_github_username(&fallback.integrations.github.username) {
        fallback.integrations.github.username.clone()
    } else {
        DEFAULT_GITHUB_USERNAME.to_string()
    };

    AppSettings {
        version: SETTINGS_VERSION,
        appearance: AppearanceConfig {
            theme,
            accent,
            opacity,
            density,
        },
        modules: ModulesConfig {
            enabled,
            order,
            refresh_seconds,
        },
        integrations: IntegrationsConfig {
            github: GitHubIntegrationConfig { username },
        },
    }
}

impl AppSettings {
    /// Normalize a typed `AppSettings` instance against defaults.
    pub fn normalized(&self) -> Self {
        let val = serde_json::to_value(self).unwrap_or(Value::Null);
        normalize_settings(&val, &default_settings())
    }

    /// Project the compact appearance settings response expected by `appearance:get-settings`.
    pub fn appearance_summary(&self) -> AppearanceSummary {
        let mail_seconds = self
            .modules
            .refresh_seconds
            .get("mail")
            .copied()
            .unwrap_or(DEFAULT_MAIL_AUTO_REFRESH_SECONDS);
        AppearanceSummary {
            theme: self.appearance.theme.clone(),
            accent: self.appearance.accent.clone(),
            mail_auto_refresh_seconds: mail_seconds,
        }
    }
}

/// Strictly validate user-submitted settings updates (mirrors `main.js` `validateSettingsInput`).
pub fn validate_settings_input(value: &Value) -> Result<(), SettingsError> {
    let Some(obj) = value.as_object() else {
        return Ok(());
    };

    if let Some(username) = obj
        .get("integrations")
        .and_then(Value::as_object)
        .and_then(|i| i.get("github"))
        .and_then(Value::as_object)
        .and_then(|g| g.get("username"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if !is_valid_github_username(username) {
            return Err(SettingsError::Validation(
                "GitHub 用户名格式无效".to_string(),
            ));
        }
    }

    if let Some(appearance) = obj.get("appearance").and_then(Value::as_object) {
        if let Some(theme_val) = appearance.get("theme") {
            let valid = theme_val
                .as_str()
                .is_some_and(|s| VALID_THEMES.contains(&s));
            if !valid {
                return Err(SettingsError::Validation("主题设置无效".to_string()));
            }
        }
        if let Some(accent_val) = appearance.get("accent") {
            let valid = accent_val
                .as_str()
                .is_some_and(|s| VALID_ACCENTS.contains(&s));
            if !valid {
                return Err(SettingsError::Validation("强调色设置无效".to_string()));
            }
        }
        if let Some(opacity_val) = appearance.get("opacity") {
            let valid = opacity_val
                .as_f64()
                .is_some_and(|v| v.is_finite() && (MIN_OPACITY..=MAX_OPACITY).contains(&v));
            if !valid {
                return Err(SettingsError::Validation(format!(
                    "透明度必须介于 {MIN_OPACITY} 和 1 之间"
                )));
            }
        }
        if let Some(density_val) = appearance.get("density") {
            let valid = density_val
                .as_str()
                .is_some_and(|s| VALID_DENSITIES.contains(&s));
            if !valid {
                return Err(SettingsError::Validation("界面密度无效".to_string()));
            }
        }
    }

    if let Some(refresh_obj) = obj
        .get("modules")
        .and_then(Value::as_object)
        .and_then(|m| m.get("refreshSeconds"))
        .and_then(Value::as_object)
    {
        for module in &MODULES {
            if let Some(val) = refresh_obj.get(module.id) {
                let valid = val.as_f64().is_some_and(|s| {
                    s.is_finite()
                        && s >= module.min_refresh_seconds as f64
                        && s <= module.max_refresh_seconds as f64
                });
                if !valid {
                    return Err(SettingsError::Validation(format!(
                        "{} 刷新周期必须介于 {} 和 {} 秒之间",
                        module.title, module.min_refresh_seconds, module.max_refresh_seconds
                    )));
                }
            }
        }
    }

    Ok(())
}

/// Return the path to `settings.json` inside `data_dir`.
pub fn settings_path(data_dir: &Path) -> PathBuf {
    data_dir.join(SETTINGS_FILE_NAME)
}

/// Return the path to legacy `appearance.json` inside `data_dir`.
pub fn appearance_settings_path(data_dir: &Path) -> PathBuf {
    data_dir.join(LEGACY_APPEARANCE_FILE_NAME)
}

/// Normalize a legacy `appearance.json` value (`appearanceSettings.js`).
pub fn normalize_legacy_appearance(value: &Value) -> LegacyAppearanceSettings {
    let obj = value.as_object();
    let theme = pick_allowlisted(
        obj.and_then(|o| o.get("theme")).and_then(Value::as_str),
        &VALID_THEMES,
        "system",
    );
    let raw_seconds = obj
        .and_then(|o| o.get("mailAutoRefreshSeconds"))
        .and_then(Value::as_f64);
    let mail_auto_refresh_seconds = match raw_seconds {
        Some(v) if v.is_finite() => (v.round() as i64).clamp(
            i64::from(MIN_MAIL_AUTO_REFRESH_SECONDS),
            i64::from(MAX_MAIL_AUTO_REFRESH_SECONDS),
        ) as u32,
        _ => DEFAULT_MAIL_AUTO_REFRESH_SECONDS,
    };
    LegacyAppearanceSettings {
        theme,
        mail_auto_refresh_seconds,
    }
}

/// Read legacy `appearance.json`, falling back safely when missing or invalid JSON.
pub fn read_legacy_appearance(data_dir: &Path) -> Result<LegacyAppearanceSettings, SettingsError> {
    let target = appearance_settings_path(data_dir);
    let contents = match fs::read_to_string(&target) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(LegacyAppearanceSettings::default());
        }
        Err(source) => {
            return Err(SettingsError::Io {
                context: "reading appearance.json",
                source,
            });
        }
    };
    let Ok(parsed) = serde_json::from_str::<Value>(&contents) else {
        return Ok(LegacyAppearanceSettings::default());
    };
    Ok(normalize_legacy_appearance(&parsed))
}

fn try_read_legacy_appearance_object(data_dir: &Path) -> Option<Map<String, Value>> {
    let contents = fs::read_to_string(appearance_settings_path(data_dir)).ok()?;
    let Value::Object(map) = serde_json::from_str(&contents).ok()? else {
        return None;
    };
    Some(map)
}

fn persist_normalized_settings(
    data_dir: &Path,
    normalized: &AppSettings,
) -> Result<AppSettings, SettingsError> {
    let target = settings_path(data_dir);
    let mut json =
        serde_json::to_string_pretty(normalized).map_err(|source| SettingsError::Json {
            context: "serializing settings.json",
            source,
        })?;
    json.push('\n');
    atomic_write_bytes(&target, json.as_bytes(), "writing settings.json")?;
    Ok(normalized.clone())
}

fn read_settings_inner(data_dir: &Path) -> Result<AppSettings, SettingsError> {
    let defaults = default_settings();
    let target = settings_path(data_dir);

    match fs::read_to_string(&target) {
        Ok(contents) => {
            if let Ok(parsed) = serde_json::from_str::<Value>(&contents) {
                return Ok(normalize_settings(&parsed, &defaults));
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(source) => {
            return Err(SettingsError::Io {
                context: "reading settings.json",
                source,
            });
        }
    }

    if let Some(legacy) = try_read_legacy_appearance_object(data_dir) {
        let mut patch = Map::new();
        if let Some(theme) = legacy.get("theme").cloned() {
            let mut app = Map::new();
            app.insert("theme".to_string(), theme);
            patch.insert("appearance".to_string(), Value::Object(app));
        }
        if let Some(mail_refresh) = legacy.get("mailAutoRefreshSeconds").cloned() {
            let mut refresh = Map::new();
            refresh.insert("mail".to_string(), mail_refresh);
            let mut modules = Map::new();
            modules.insert("refreshSeconds".to_string(), Value::Object(refresh));
            patch.insert("modules".to_string(), Value::Object(modules));
        }
        let migrated = normalize_settings(&Value::Object(patch), &defaults);
        return persist_normalized_settings(data_dir, &migrated);
    }

    Ok(defaults)
}

/// Read `settings.json`, migrating legacy `appearance.json` if `settings.json` is absent or unreadable.
pub fn read_settings(data_dir: &Path) -> Result<AppSettings, SettingsError> {
    let target = settings_path(data_dir);
    serialize_path_write(&target, || read_settings_inner(data_dir))
}

/// Normalize `patch_or_settings` against the current persisted settings and write `settings.json` atomically.
pub fn write_settings_value(
    data_dir: &Path,
    patch_or_settings: &Value,
) -> Result<AppSettings, SettingsError> {
    let target = settings_path(data_dir);
    serialize_path_write(&target, || {
        let current = read_settings_inner(data_dir)?;
        let normalized = normalize_settings(patch_or_settings, &current);
        persist_normalized_settings(data_dir, &normalized)
    })
}

/// Persist a typed [`AppSettings`] update atomically to `settings.json`.
pub fn write_settings(
    data_dir: &Path,
    settings: &AppSettings,
) -> Result<AppSettings, SettingsError> {
    let val = serde_json::to_value(settings).map_err(|source| SettingsError::Json {
        context: "serializing AppSettings input",
        source,
    })?;
    write_settings_value(data_dir, &val)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::atomic::test_support::TestTempDir;

    #[test]
    fn normalizes_ranges_allowlists_module_order_and_github_username() {
        let input = serde_json::json!({
            "appearance": { "theme": "dark", "accent": "purple", "opacity": 2, "density": "compact" },
            "modules": {
                "enabled": { "github": false },
                "order": ["network", "network", "unknown"],
                "refreshSeconds": { "network": 0, "mail": 99999 }
            },
            "integrations": { "github": { "username": "bad username" } }
        });

        let defaults = default_settings();
        let value = normalize_settings(&input, &defaults);

        assert_eq!(value.appearance.theme, "dark");
        assert_eq!(value.appearance.accent, "purple");
        assert_eq!(value.appearance.opacity, 1.0);
        assert_eq!(value.appearance.density, "compact");
        assert_eq!(value.modules.enabled.get("github"), Some(&false));
        assert_eq!(value.modules.order[0], "network");
        assert_eq!(value.modules.order.len(), defaults.modules.order.len());
        assert_eq!(value.modules.refresh_seconds.get("network"), Some(&1));
        assert_eq!(value.modules.refresh_seconds.get("mail"), Some(&1800));
        assert_eq!(value.integrations.github.username, "kibuouo");

        // Opacity lower bound
        let low_opacity = normalize_settings(
            &serde_json::json!({ "appearance": { "opacity": 0.1 } }),
            &defaults,
        );
        assert_eq!(low_opacity.appearance.opacity, 0.65);

        // Explicit accent allowlist
        assert_eq!(
            normalize_settings(
                &serde_json::json!({ "appearance": { "accent": "blue" } }),
                &defaults
            )
            .appearance
            .accent,
            "blue"
        );
        assert_eq!(
            normalize_settings(
                &serde_json::json!({ "appearance": { "accent": "#ff00ff" } }),
                &defaults
            )
            .appearance
            .accent,
            "green"
        );
    }

    #[test]
    fn github_username_validation_matches_regex_rules() {
        assert!(is_valid_github_username("a"));
        assert!(is_valid_github_username("kibuouo"));
        assert!(is_valid_github_username("open-ai-1"));
        assert!(!is_valid_github_username(""));
        assert!(!is_valid_github_username("-leading"));
        assert!(!is_valid_github_username("trailing-"));
        assert!(!is_valid_github_username("bad username"));
        assert!(!is_valid_github_username(&"a".repeat(40)));
    }

    #[test]
    fn drops_removed_ai_summary_and_never_persists_secret_tokens() {
        let dir = TestTempDir::new("app-settings-drop");
        let input = serde_json::json!({
            "notificationDigest": { "enabled": true, "privacyMode": "local-only" },
            "integrations": { "github": { "username": "openai", "token": "ghp_supersecret" } }
        });

        let saved = write_settings_value(dir.path(), &input).unwrap();
        assert_eq!(saved.integrations.github.username, "openai");

        let raw = fs::read_to_string(settings_path(dir.path())).unwrap();
        assert!(!raw.contains("notificationDigest"));
        assert!(!raw.contains("ghp_supersecret"));
        assert_eq!(read_settings(dir.path()).unwrap().version, 1);
    }

    #[test]
    fn migrates_legacy_appearance_json_into_settings_json() {
        let dir = TestTempDir::new("app-settings-migrate");
        fs::write(
            appearance_settings_path(dir.path()),
            r#"{"theme":"light","mailAutoRefreshSeconds":45}"#,
        )
        .unwrap();

        let loaded = read_settings(dir.path()).unwrap();
        assert_eq!(loaded.appearance.theme, "light");
        assert_eq!(loaded.modules.refresh_seconds.get("mail"), Some(&45));
        assert!(settings_path(dir.path()).exists());
        let on_disk: Value =
            serde_json::from_str(&fs::read_to_string(settings_path(dir.path())).unwrap()).unwrap();
        assert_eq!(on_disk["version"], 1);
    }

    #[test]
    fn validates_strict_user_inputs() {
        assert!(validate_settings_input(&serde_json::json!({
            "appearance": { "opacity": 0.8, "density": "comfortable" },
            "modules": { "refreshSeconds": { "network": 2, "mail": 30 } },
            "integrations": { "github": { "username": "kibuouo" } }
        }))
        .is_ok());

        assert!(validate_settings_input(&serde_json::json!({
            "appearance": { "opacity": 0.5 }
        }))
        .is_err());

        assert!(validate_settings_input(&serde_json::json!({
            "integrations": { "github": { "username": "bad username" } }
        }))
        .is_err());

        assert!(validate_settings_input(&serde_json::json!({
            "modules": { "refreshSeconds": { "mail": 5 } }
        }))
        .is_err());
    }

    #[test]
    fn legacy_appearance_reader_clamps_and_falls_back_safely() {
        let dir = TestTempDir::new("app-settings-legacy-appearance");
        assert_eq!(
            read_legacy_appearance(dir.path()).unwrap(),
            LegacyAppearanceSettings {
                theme: "system".to_string(),
                mail_auto_refresh_seconds: 30,
            }
        );

        fs::write(
            appearance_settings_path(dir.path()),
            r#"{"theme":"sepia","mailAutoRefreshSeconds":3}"#,
        )
        .unwrap();
        assert_eq!(
            read_legacy_appearance(dir.path()).unwrap(),
            LegacyAppearanceSettings {
                theme: "system".to_string(),
                mail_auto_refresh_seconds: 15,
            }
        );

        let summary = default_settings().appearance_summary();
        assert_eq!(summary.theme, "system");
        assert_eq!(summary.accent, "green");
        assert_eq!(summary.mail_auto_refresh_seconds, 30);
    }
}
