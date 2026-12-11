use std::collections::HashMap;
use std::env;
use std::sync::{Arc, OnceLock, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use regex::Regex;
use winplate_settings::app_settings::{
    is_valid_github_username, read_settings, DEFAULT_GITHUB_USERNAME,
};
use winplate_settings::{ServiceSettings, ServiceSettingsManager, WinPlatePaths};

static HTML_TAG_RE: OnceLock<Regex> = OnceLock::new();

fn html_tag_re() -> &'static Regex {
    HTML_TAG_RE.get_or_init(|| Regex::new(r"<[^>]+>").expect("html tag regex must compile"))
}

/// Clock source abstraction for deterministic unit testing.
pub trait Clock: Send + Sync {
    fn now_ms(&self) -> i64;
}

/// System UTC wall-clock implementation.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> i64 {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        i64::try_from(now.as_millis()).unwrap_or(i64::MAX)
    }
}

/// Runtime service configuration & environment lookup provider.
pub trait ConfigProvider: Send + Sync {
    fn effective_service_settings(&self) -> ServiceSettings;
    fn github_username(&self) -> String;
    fn qweather_location(&self) -> String;
    fn local_app_data(&self) -> Option<String>;
}

/// Production configuration provider backed by `winplate-settings` and process/HKCU env.
pub struct SettingsConfigProvider {
    paths: WinPlatePaths,
    service_settings: Arc<ServiceSettingsManager>,
    process_github_username: Option<String>,
    process_qweather_location: Option<String>,
    local_app_data: Option<String>,
}

impl SettingsConfigProvider {
    pub fn new(paths: WinPlatePaths, service_settings: Arc<ServiceSettingsManager>) -> Self {
        let process_github_username = read_non_empty_env("WINPLATE_GITHUB_USERNAME")
            .or_else(|| read_hkcu_env_var("WINPLATE_GITHUB_USERNAME"));
        let process_qweather_location = read_non_empty_env("QWEATHER_LOCATION")
            .or_else(|| read_hkcu_env_var("QWEATHER_LOCATION"));
        let local_app_data = read_non_empty_env("LOCALAPPDATA");
        Self {
            paths,
            service_settings,
            process_github_username,
            process_qweather_location,
            local_app_data,
        }
    }
}

impl ConfigProvider for SettingsConfigProvider {
    fn effective_service_settings(&self) -> ServiceSettings {
        self.service_settings.effective_settings()
    }

    fn github_username(&self) -> String {
        if let Some(raw) = read_non_empty_env("WINPLATE_GITHUB_USERNAME")
            .as_deref()
            .or(self.process_github_username.as_deref())
        {
            let trimmed = raw.trim();
            if is_valid_github_username(trimmed) {
                return trimmed.to_string();
            }
            return DEFAULT_GITHUB_USERNAME.to_string();
        }
        if let Ok(app_settings) = read_settings(self.paths.data_dir()) {
            let trimmed = app_settings.integrations.github.username.trim();
            if is_valid_github_username(trimmed) {
                return trimmed.to_string();
            }
        }
        DEFAULT_GITHUB_USERNAME.to_string()
    }

    fn qweather_location(&self) -> String {
        read_non_empty_env("QWEATHER_LOCATION")
            .or_else(|| self.process_qweather_location.clone())
            .unwrap_or_default()
    }

    fn local_app_data(&self) -> Option<String> {
        read_non_empty_env("LOCALAPPDATA").or_else(|| self.local_app_data.clone())
    }
}

fn read_non_empty_env(name: &str) -> Option<String> {
    env::var(name)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

#[cfg(windows)]
fn read_hkcu_env_var(name: &str) -> Option<String> {
    use windows::core::{w, HSTRING, PCWSTR};
    use windows::Win32::Foundation::ERROR_MORE_DATA;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ,
        REG_EXPAND_SZ, REG_SZ, REG_VALUE_TYPE,
    };

    struct RegKeyGuard(HKEY);
    impl Drop for RegKeyGuard {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                // SAFETY: `self.0` was opened with `RegOpenKeyExW` and is closed once here.
                unsafe {
                    let _ = RegCloseKey(self.0);
                }
            }
        }
    }

    let mut raw_hkey = HKEY::default();
    // SAFETY: Reading `HKEY_CURRENT_USER\Environment` with `KEY_READ`.
    let open_err = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            w!("Environment"),
            None,
            KEY_READ,
            &mut raw_hkey,
        )
    };
    if open_err.is_err() {
        return None;
    }
    let _guard = RegKeyGuard(raw_hkey);

    let wide_name = HSTRING::from(name);
    let mut value_type = REG_VALUE_TYPE::default();
    let mut byte_len: u32 = 0;

    // SAFETY: Querying size for `name` under `HKCU\Environment`.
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
    if size_err.is_err() && size_err != ERROR_MORE_DATA {
        return None;
    }
    if value_type != REG_SZ && value_type != REG_EXPAND_SZ {
        return None;
    }

    let u16_len = (byte_len as usize).div_ceil(2);
    let mut buffer = vec![0u16; u16_len.max(1)];
    let mut actual_bytes = u32::try_from(buffer.len() * 2).unwrap_or(u32::MAX);
    // SAFETY: `buffer` holds `actual_bytes` bytes of UTF-16 data.
    let read_err = unsafe {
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
        return None;
    }
    let words = (actual_bytes as usize) / 2;
    let slice = &buffer[..words.min(buffer.len())];
    let trimmed_slice = match slice.iter().position(|&ch| ch == 0) {
        Some(nul) => &slice[..nul],
        None => slice,
    };
    let value = String::from_utf16_lossy(trimmed_slice).trim().to_string();
    if value.is_empty() {
        None
    } else {
        Some(value)
    }
}

#[cfg(not(windows))]
fn read_hkcu_env_var(_name: &str) -> Option<String> {
    None
}

/// Mutable in-memory config provider for isolated tests.
#[derive(Debug, Default)]
pub struct MemoryConfigProvider {
    inner: RwLock<MemoryConfigState>,
}

#[derive(Debug, Clone)]
struct MemoryConfigState {
    service: ServiceSettings,
    github_username: String,
    qweather_location: String,
    local_app_data: Option<String>,
    env: HashMap<String, String>,
}

impl Default for MemoryConfigState {
    fn default() -> Self {
        Self {
            service: ServiceSettings::default(),
            github_username: DEFAULT_GITHUB_USERNAME.to_string(),
            qweather_location: String::new(),
            local_app_data: None,
            env: HashMap::new(),
        }
    }
}

impl MemoryConfigProvider {
    pub fn new(service: ServiceSettings) -> Self {
        Self {
            inner: RwLock::new(MemoryConfigState {
                service,
                ..Default::default()
            }),
        }
    }

    pub fn set_service_settings(&self, service: ServiceSettings) {
        if let Ok(mut guard) = self.inner.write() {
            guard.service = service;
        }
    }

    pub fn set_github_username(&self, username: impl Into<String>) {
        if let Ok(mut guard) = self.inner.write() {
            let raw = username.into();
            let trimmed = raw.trim();
            guard.github_username = if is_valid_github_username(trimmed) {
                trimmed.to_string()
            } else {
                DEFAULT_GITHUB_USERNAME.to_string()
            };
        }
    }

    pub fn set_qweather_location(&self, location: impl Into<String>) {
        if let Ok(mut guard) = self.inner.write() {
            guard.qweather_location = location.into().trim().to_string();
        }
    }

    pub fn set_local_app_data(&self, path: Option<String>) {
        if let Ok(mut guard) = self.inner.write() {
            guard.local_app_data = path;
        }
    }

    pub fn env_map(&self) -> HashMap<String, String> {
        self.inner.read().map(|g| g.env.clone()).unwrap_or_default()
    }
}

impl ConfigProvider for MemoryConfigProvider {
    fn effective_service_settings(&self) -> ServiceSettings {
        self.inner
            .read()
            .map(|g| g.service.normalized())
            .unwrap_or_default()
    }

    fn github_username(&self) -> String {
        self.inner
            .read()
            .map(|g| g.github_username.clone())
            .unwrap_or_else(|_| DEFAULT_GITHUB_USERNAME.to_string())
    }

    fn qweather_location(&self) -> String {
        self.inner
            .read()
            .map(|g| g.qweather_location.clone())
            .unwrap_or_default()
    }

    fn local_app_data(&self) -> Option<String> {
        self.inner
            .read()
            .ok()
            .and_then(|g| g.local_app_data.clone())
    }
}

/// Truncate a string to at most `limit` Unicode scalar values.
pub fn truncate_chars(value: &str, limit: usize) -> String {
    value.chars().take(limit).collect()
}

/// Decode nested HTML entities up to two passes (e.g. `&amp;nbsp;` -> NBSP).
pub fn decode_mail_entities(value: &str) -> String {
    let mut text = value.to_string();
    for _ in 0..2 {
        let decoded = html_escape::decode_html_entities(&text).into_owned();
        if decoded == text {
            break;
        }
        text = decoded;
    }
    text
}

/// Decode nested HTML entities, strip HTML tags, collapse whitespace, and truncate to `limit` chars.
pub fn clean_mail_text(value: &str, limit: usize) -> String {
    let unescaped = decode_mail_entities(value);
    let no_tags = html_tag_re().replace_all(&unescaped, " ");
    let collapsed = no_tags.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate_chars(&collapsed, limit).trim_end().to_string()
}

/// Collapse whitespace, unescape HTML entities once, trim, and truncate to `limit` chars.
pub fn clean_mail_header_text(value: &str, limit: usize) -> String {
    let collapsed = value.split_whitespace().collect::<Vec<_>>().join(" ");
    let unescaped = html_escape::decode_html_entities(&collapsed);
    let trimmed = unescaped.trim();
    truncate_chars(trimmed, limit).trim_end().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_mail_text_decodes_double_entities_and_strips_tags() {
        assert_eq!(
            clean_mail_text("亲爱的用户：&amp;nbsp;服务已过期。", 220),
            "亲爱的用户： 服务已过期。"
        );
        assert_eq!(
            clean_mail_text("<p>Please <b>confirm</b>\n  the checklist.</p>", 220),
            "Please confirm the checklist."
        );
        assert_eq!(clean_mail_text("你好世界测试", 3), "你好世");
    }

    #[test]
    fn clean_mail_header_text_collapses_and_unescapes() {
        assert_eq!(
            clean_mail_header_text("  Kiko &amp; Team  ", 160),
            "Kiko & Team"
        );
    }
}
