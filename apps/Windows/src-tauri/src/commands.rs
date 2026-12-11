use std::collections::HashSet;
use std::sync::OnceLock;

use regex::Regex;
use serde_json::{json, Map, Value};
use tauri::{AppHandle, Emitter, State, WebviewWindow};
use tauri_plugin_shell::ShellExt;
use url::Url;
use winplate_local_api::mail::{
    MailEndpointSettings, MailSettingsResponse, MAIL_QUERY, MAIL_WINDOW_DAYS, QQ_IMAP_PORT,
    QQ_IMAP_SECURE, QQ_SMTP_PORT, QQ_SMTP_SECURE,
};
use winplate_local_api::notifications::NotificationPayload;
use winplate_local_api::weather::{ManualWeatherLocationInput, WeatherLocationInput};
use winplate_monitors::deepseek::{
    normalize_base_url as normalize_deepseek_base_url, DeepSeekConfig,
};
use winplate_monitors::DEEPSEEK_DEFAULT_BASE_URL;
use winplate_settings::app_settings::{validate_settings_input, write_settings_value};
use winplate_settings::service_settings::{
    DEFAULT_QQ_MAIL_IMAP_HOST, DEFAULT_QQ_MAIL_IMAP_PORT, DEFAULT_QQ_MAIL_SMTP_HOST,
    DEFAULT_QQ_MAIL_SMTP_PORT,
};
use winplate_settings::{ServiceSettingsPatch, ServiceSettingsSecretClear};

use crate::state::{
    local_api_err, AppState, MAIL_CACHE_TTL, NOTIFICATION_CACHE_TTL, STATUS_CACHE_TTL,
    WEATHER_ALERT_CACHE_TTL, WEATHER_SEARCH_CACHE_TTL, WEATHER_USAGE_CACHE_TTL,
};
use crate::windows::{
    self as app_windows, FLOATING_WINDOW_LABEL, MAIN_WINDOW_LABEL, TOOLTIP_WINDOW_LABEL,
};

static DATE_RE: OnceLock<Regex> = OnceLock::new();
static MONTH_RE: OnceLock<Regex> = OnceLock::new();
static QQ_EMAIL_RE: OnceLock<Regex> = OnceLock::new();

fn date_re() -> &'static Regex {
    DATE_RE.get_or_init(|| Regex::new(r"^\d{4}-\d{2}-\d{2}$").expect("date regex"))
}

fn month_re() -> &'static Regex {
    MONTH_RE.get_or_init(|| Regex::new(r"^\d{4}-\d{2}$").expect("month regex"))
}

fn qq_email_re() -> &'static Regex {
    QQ_EMAIL_RE.get_or_init(|| Regex::new(r"(?i)^[^@\s]+@qq\.com$").expect("qq email regex"))
}

// ---- Window-Label Authorization Guards ----

pub fn authorize_main_window(label: &str) -> Result<(), String> {
    if label == MAIN_WINDOW_LABEL {
        Ok(())
    } else {
        Err("Unauthorized settings sender".to_string())
    }
}

pub fn authorize_floating_window(label: &str) -> Result<(), String> {
    if label == FLOATING_WINDOW_LABEL {
        Ok(())
    } else {
        Err("Unauthorized floating sender".to_string())
    }
}

pub fn authorize_usage_window(label: &str) -> Result<(), String> {
    if label == MAIN_WINDOW_LABEL || label == FLOATING_WINDOW_LABEL {
        Ok(())
    } else {
        Err("Unauthorized usage sender".to_string())
    }
}

pub fn authorize_any_app_window(label: &str) -> Result<(), String> {
    if matches!(
        label,
        MAIN_WINDOW_LABEL | FLOATING_WINDOW_LABEL | TOOLTIP_WINDOW_LABEL
    ) {
        Ok(())
    } else {
        Err("Unauthorized window sender".to_string())
    }
}

// ---- Strict Input & URL Validators ----

fn is_safe_github_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment != "."
        && segment != ".."
        && segment
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

pub fn validate_github_profile_url(raw: &str) -> Option<Url> {
    let target = Url::parse(raw).ok()?;
    if target.scheme() != "https"
        || target.host_str() != Some("github.com")
        || target.port().is_some()
        || !target.username().is_empty()
        || target.password().is_some()
        || target.query().is_some()
        || target.fragment().is_some()
    {
        return None;
    }

    let segments: Vec<&str> = target.path_segments()?.filter(|s| !s.is_empty()).collect();
    let is_profile = segments.len() == 1 && is_safe_github_segment(segments[0]);
    let is_repository = segments.len() == 2
        && is_safe_github_segment(segments[0])
        && is_safe_github_segment(segments[1]);
    let is_commit = segments.len() == 4
        && is_safe_github_segment(segments[0])
        && is_safe_github_segment(segments[1])
        && segments[2] == "commit"
        && (7..=64).contains(&segments[3].len())
        && segments[3].bytes().all(|b| b.is_ascii_hexdigit());

    if is_profile || is_repository || is_commit {
        Some(target)
    } else {
        None
    }
}

pub fn validate_github_contribution_range(
    range: &Value,
) -> Result<(Option<String>, Option<String>), String> {
    let Some(obj) = range.as_object() else {
        return Err("Invalid GitHub contribution range".to_string());
    };
    if obj.len() != 1 {
        return Err("Invalid GitHub contribution range".to_string());
    }
    let Some((key, val)) = obj.iter().next() else {
        return Err("Invalid GitHub contribution range".to_string());
    };
    let Some(val_str) = val.as_str() else {
        return Err("Invalid GitHub contribution range".to_string());
    };
    if key == "date" && date_re().is_match(val_str) {
        return Ok((Some(val_str.to_string()), None));
    }
    if key == "month" && month_re().is_match(val_str) {
        return Ok((None, Some(val_str.to_string())));
    }
    Err("Invalid GitHub contribution range".to_string())
}

fn parse_coord_number(val: Option<&Value>) -> Option<f64> {
    match val? {
        Value::Number(n) => n.as_f64().filter(|f| f.is_finite()),
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                trimmed.parse::<f64>().ok().filter(|f| f.is_finite())
            }
        }
        _ => None,
    }
}

pub fn normalize_weather_coordinates(location: &Value) -> Result<(f64, f64), String> {
    let obj = location
        .as_object()
        .ok_or_else(|| "Invalid weather coordinates".to_string())?;
    let lat = parse_coord_number(obj.get("latitude"))
        .ok_or_else(|| "Invalid weather coordinates".to_string())?;
    let lon = parse_coord_number(obj.get("longitude"))
        .ok_or_else(|| "Invalid weather coordinates".to_string())?;
    if !(-90.0..=90.0).contains(&lat) || !(-180.0..=180.0).contains(&lon) {
        return Err("Invalid weather coordinates".to_string());
    }
    Ok((lat, lon))
}

pub fn validate_weather_api_host(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 253
        || trimmed.starts_with('.')
        || trimmed.ends_with('.')
        || trimmed.contains("..")
    {
        return Err("API Host 格式无效".to_string());
    }
    let labels: Vec<&str> = trimmed.split('.').collect();
    let valid_labels = labels.len() >= 2
        && labels.iter().all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
                && !label.starts_with('-')
                && !label.ends_with('-')
        })
        && labels
            .last()
            .is_some_and(|tld| tld.bytes().any(|b| b.is_ascii_alphabetic()));
    if !valid_labels {
        return Err("API Host 格式无效".to_string());
    }
    Ok(trimmed.to_string())
}

pub fn validate_qq_mail_settings_input(
    address: &str,
    new_auth_code: &str,
    existing_auth_code: &str,
) -> Result<(String, String), String> {
    let safe_addr = address.trim();
    if safe_addr.is_empty() || !qq_email_re().is_match(safe_addr) {
        return Err("QQ 邮箱地址格式无效".to_string());
    }
    let candidate_code = new_auth_code.trim();
    let effective_code = if candidate_code.is_empty() {
        existing_auth_code.trim()
    } else {
        candidate_code
    };
    if effective_code.is_empty() {
        return Err("QQ 邮箱授权码不能为空".to_string());
    }
    Ok((safe_addr.to_string(), effective_code.to_string()))
}

pub fn validate_deepseek_base_url(requested: &str) -> Result<String, String> {
    let candidate = requested.trim();
    let base_url = normalize_deepseek_base_url(if candidate.is_empty() {
        DEEPSEEK_DEFAULT_BASE_URL
    } else {
        candidate
    });
    let parsed = Url::parse(&base_url).map_err(|_| "DeepSeek Base URL 格式无效".to_string())?;
    if parsed.scheme() != "https" || !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("DeepSeek Base URL 必须是 HTTPS 地址".to_string());
    }
    Ok(base_url)
}

pub fn validate_notification_ids(ids: &Value) -> Result<Vec<String>, String> {
    let Some(arr) = ids.as_array() else {
        return Err("Notification ids are required".to_string());
    };
    if arr.is_empty() {
        return Err("Notification ids are required".to_string());
    }
    let mut out = Vec::with_capacity(arr.len());
    let mut seen = HashSet::with_capacity(arr.len());
    for item in arr {
        let s = match item {
            Value::String(text) => text.trim().to_string(),
            Value::Number(num) => num.to_string(),
            _ => String::new(),
        };
        if s.is_empty() || !seen.insert(s.clone()) {
            return Err("Notification ids are required".to_string());
        }
        out.push(s);
    }
    Ok(out)
}

fn extract_force(options: &Option<Value>) -> bool {
    options
        .as_ref()
        .and_then(|v| v.get("force"))
        .map(json_truthy)
        .unwrap_or(false)
}

fn extract_skip_source_sync(options: &Option<Value>) -> bool {
    options
        .as_ref()
        .and_then(|v| v.get("skipSourceSync"))
        .map(json_truthy)
        .unwrap_or(false)
}

fn json_truthy(val: &Value) -> bool {
    match val {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

fn extract_id_or_uid(val: &Value) -> String {
    match val {
        Value::String(s) => s.trim().to_string(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

pub fn deepseek_endpoint_changed(current_raw: &str, next_normalized: &str) -> bool {
    let current_norm = normalize_deepseek_base_url(current_raw);
    match (Url::parse(&current_norm), Url::parse(next_normalized)) {
        (Ok(a), Ok(b)) => a != b,
        _ => !current_norm.eq_ignore_ascii_case(next_normalized),
    }
}

pub fn extract_mail_unread_summary(outline_val: &Value) -> Value {
    let availability = outline_val
        .get("availability")
        .and_then(Value::as_str)
        .unwrap_or("unavailable");
    let explicit_unread = outline_val.get("unreadCount").and_then(Value::as_u64);
    let item_unread = outline_val
        .get("items")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter(|item| {
                    item.get("unread").and_then(Value::as_bool).unwrap_or(false)
                        || item
                            .get("labels")
                            .and_then(Value::as_array)
                            .is_some_and(|labels| {
                                labels.iter().any(|l| l.as_str() == Some("UNREAD"))
                            })
                })
                .count() as u64
        })
        .unwrap_or(0);
    json!({
        "unreadCount": explicit_unread.unwrap_or(item_unread),
        "availability": availability,
    })
}

fn weather_settings_response(state: &AppState) -> Value {
    let pub_settings = state.service_settings.public_settings();
    json!({
        "hasApiKey": pub_settings.has_qweather_api_key,
        "apiHost": pub_settings.qweather_api_host,
        "projectId": pub_settings.qweather_project_id,
        "credentialId": pub_settings.qweather_credential_id,
        "hasPrivateKey": pub_settings.has_qweather_private_key,
    })
}

fn deepseek_settings_response(state: &AppState) -> Value {
    let pub_settings = state.service_settings.public_settings();
    json!({
        "hasApiKey": pub_settings.has_deepseek_api_key,
        "baseUrl": pub_settings.deepseek_base_url,
    })
}

#[cfg(windows)]
fn write_hkcu_environment_var(name: &str, value: &str) -> Result<(), String> {
    use windows::core::{w, HSTRING, PCWSTR};
    use windows::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE,
        REG_OPTION_NON_VOLATILE, REG_SZ,
    };

    struct RegKeyGuard(HKEY);
    impl Drop for RegKeyGuard {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                // SAFETY: Key was opened/created via `RegCreateKeyExW`.
                unsafe {
                    let _ = RegCloseKey(self.0);
                }
            }
        }
    }

    let mut raw_key = HKEY::default();
    // SAFETY: Opening/creating `HKCU\Environment` with `KEY_SET_VALUE`.
    let open = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            w!("Environment"),
            None,
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut raw_key,
            None,
        )
    };
    if open.is_err() {
        return Err(format!("Failed to open HKCU\\Environment: {open:?}"));
    }
    let _guard = RegKeyGuard(raw_key);

    let wide_name = HSTRING::from(name);
    let mut wide_value: Vec<u16> = value.encode_utf16().collect();
    wide_value.push(0);
    let bytes = unsafe {
        std::slice::from_raw_parts(
            wide_value.as_ptr().cast::<u8>(),
            wide_value.len() * std::mem::size_of::<u16>(),
        )
    };
    // SAFETY: Writing REG_SZ UTF-16 null-terminated value.
    let set = unsafe {
        RegSetValueExW(
            raw_key,
            PCWSTR(wide_name.as_ptr()),
            None,
            REG_SZ,
            Some(bytes),
        )
    };
    if set.is_err() {
        return Err(format!(
            "Failed to write HKCU\\Environment\\{name}: {set:?}"
        ));
    }
    Ok(())
}

#[cfg(not(windows))]
fn write_hkcu_environment_var(_name: &str, _value: &str) -> Result<(), String> {
    Ok(())
}

#[cfg(windows)]
fn copy_text_to_clipboard(text: &str) -> Result<(), String> {
    use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL};
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
    };
    use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};

    const CF_UNICODETEXT_U32: u32 = 13;

    struct ClipboardGuard;
    impl Drop for ClipboardGuard {
        fn drop(&mut self) {
            // SAFETY: Clipboard was opened by `OpenClipboard`.
            unsafe {
                let _ = CloseClipboard();
            }
        }
    }

    let mut utf16: Vec<u16> = text.encode_utf16().collect();
    utf16.push(0);
    let byte_len = utf16.len() * std::mem::size_of::<u16>();

    // SAFETY: Allocating movable global memory and copying null-terminated UTF-16 string.
    unsafe {
        let hmem: HGLOBAL = GlobalAlloc(GMEM_MOVEABLE, byte_len)
            .map_err(|e| format!("Clipboard GlobalAlloc failed: {e}"))?;
        let ptr = GlobalLock(hmem);
        if ptr.is_null() {
            let _ = GlobalFree(Some(hmem));
            return Err("Clipboard GlobalLock failed".to_string());
        }
        std::ptr::copy_nonoverlapping(utf16.as_ptr(), ptr.cast::<u16>(), utf16.len());
        let _ = GlobalUnlock(hmem);

        if OpenClipboard(None).is_err() {
            let _ = GlobalFree(Some(hmem));
            return Err("Failed to open Windows clipboard".to_string());
        }
        let _guard = ClipboardGuard;
        if EmptyClipboard().is_err() {
            let _ = GlobalFree(Some(hmem));
            return Err("Failed to empty Windows clipboard".to_string());
        }
        if SetClipboardData(CF_UNICODETEXT_U32, Some(HANDLE(hmem.0))).is_err() {
            let _ = GlobalFree(Some(hmem));
            return Err("Failed to set clipboard data".to_string());
        }
    }
    Ok(())
}

#[cfg(not(windows))]
fn copy_text_to_clipboard(_text: &str) -> Result<(), String> {
    Err("Clipboard is only implemented on Windows".to_string())
}

async fn get_cached_weather_alerts(state: &AppState) -> Result<Value, String> {
    let api = state.local_api.clone();
    state
        .caches
        .get_or_fetch(
            "QWeather alerts",
            WEATHER_ALERT_CACHE_TTL,
            move || async move { api.get_weather_alerts().await.map_err(local_api_err) },
        )
        .await
}

async fn sync_weather_alerts_into_notifications(state: &AppState) {
    if get_cached_weather_alerts(state).await.is_ok() {
        state.caches.invalidate("Notifications");
    }
}

async fn load_normalized_notifications(
    state: &AppState,
    force: bool,
    skip_source_sync: bool,
) -> Result<Value, String> {
    if !skip_source_sync {
        sync_weather_alerts_into_notifications(state).await;
    }
    if force {
        state.caches.invalidate("Notifications");
    }
    let ttl = if force {
        std::time::Duration::ZERO
    } else {
        NOTIFICATION_CACHE_TTL
    };
    let api = state.local_api.clone();
    let raw_val = state
        .caches
        .get_or_fetch("Notifications", ttl, move || async move {
            let summary = api.notification_summary(50).await.map_err(local_api_err)?;
            serde_json::to_value(summary).map_err(|e| e.to_string())
        })
        .await?;
    let parsed: winplate_local_api::NotificationApiSummary =
        serde_json::from_value(raw_val).map_err(|e| e.to_string())?;
    let normalized = state.normalize_api_notifications(parsed);
    serde_json::to_value(normalized).map_err(|e| e.to_string())
}

// =====================================================================
// All 59 #[tauri::command] Handlers (Exact names & params from #20)
// =====================================================================

#[tauri::command]
pub fn window_show_main(
    app: AppHandle,
    window: WebviewWindow,
    section: Option<Value>,
) -> Result<(), String> {
    authorize_usage_window(window.label())?;
    app_windows::show_main_window(&app, section);
    Ok(())
}

#[tauri::command]
pub fn app_window_ready(app: AppHandle, window: WebviewWindow) -> Result<(), String> {
    let label = window.label();
    authorize_any_app_window(label)?;
    app_windows::handle_window_ready(&app, label);
    Ok(())
}

#[tauri::command]
pub fn settings_get(window: WebviewWindow, state: State<'_, AppState>) -> Result<Value, String> {
    authorize_usage_window(window.label())?;
    Ok(state.public_settings_payload())
}

#[tauri::command]
pub async fn settings_save(
    app: AppHandle,
    window: WebviewWindow,
    state: State<'_, AppState>,
    settings: Value,
) -> Result<Value, String> {
    authorize_main_window(window.label())?;
    validate_settings_input(&settings).map_err(|e| e.to_string())?;

    let github_obj = settings
        .get("integrations")
        .and_then(Value::as_object)
        .and_then(|i| i.get("github"))
        .and_then(Value::as_object);
    let username = github_obj
        .and_then(|g| g.get("username"))
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_string();
    let token = github_obj
        .and_then(|g| g.get("token"))
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_string();

    if !username.is_empty() {
        let _ = write_hkcu_environment_var("WINPLATE_GITHUB_USERNAME", &username);
        if let Ok(mut guard) = state.github_username_override.write() {
            *guard = Some(username);
        }
        state.local_api.github.clear_cache();
    }
    if !token.is_empty() {
        state
            .service_settings
            .persist_patch(&ServiceSettingsPatch {
                github_token: Some(token),
                ..Default::default()
            })
            .map_err(|e| e.to_string())?;
        state.local_api.github.clear_cache();
    }

    let written =
        write_settings_value(state.paths.data_dir(), &settings).map_err(|e| e.to_string())?;
    {
        let mut guard = state
            .app_settings
            .write()
            .unwrap_or_else(|p| p.into_inner());
        *guard = written;
    }

    app_windows::set_app_window_opacity(&app, 1.0);
    state.caches.invalidate("Status");
    let payload = state.public_settings_payload();
    let _ = app.emit("settings:updated", &payload);
    Ok(payload)
}

#[tauri::command]
pub fn appearance_get_settings(
    window: WebviewWindow,
    state: State<'_, AppState>,
) -> Result<Value, String> {
    authorize_any_app_window(window.label())?;
    let guard = state.app_settings.read().unwrap_or_else(|p| p.into_inner());
    Ok(serde_json::to_value(guard.appearance_summary()).unwrap_or_else(|_| json!({})))
}

#[tauri::command]
pub async fn appearance_save_settings(
    app: AppHandle,
    window: WebviewWindow,
    state: State<'_, AppState>,
    settings: Value,
) -> Result<Value, String> {
    authorize_main_window(window.label())?;

    let mut patch = Map::new();
    let input = settings.as_object();
    if let Some(obj) = input {
        let mut appearance = Map::new();
        if let Some(theme) = obj.get("theme") {
            appearance.insert("theme".to_string(), theme.clone());
        }
        if let Some(accent) = obj.get("accent") {
            appearance.insert("accent".to_string(), accent.clone());
        }
        if !appearance.is_empty() {
            patch.insert("appearance".to_string(), Value::Object(appearance));
        }
        if let Some(mail_refresh) = obj.get("mailAutoRefreshSeconds") {
            let mut refresh = Map::new();
            refresh.insert("mail".to_string(), mail_refresh.clone());
            let mut modules = Map::new();
            modules.insert("refreshSeconds".to_string(), Value::Object(refresh));
            patch.insert("modules".to_string(), Value::Object(modules));
        }
    }
    let patch_value = Value::Object(patch);
    validate_settings_input(&patch_value).map_err(|e| e.to_string())?;

    let written =
        write_settings_value(state.paths.data_dir(), &patch_value).map_err(|e| e.to_string())?;
    let summary = written.appearance_summary();
    {
        let mut guard = state
            .app_settings
            .write()
            .unwrap_or_else(|p| p.into_inner());
        *guard = written;
    }

    let public_payload = state.public_settings_payload();
    let _ = app.emit("settings:updated", &public_payload);
    serde_json::to_value(summary).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn github_open_profile(
    app: AppHandle,
    window: WebviewWindow,
    url: Value,
) -> Result<(), String> {
    authorize_main_window(window.label())?;
    let raw_url = url
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "GitHub 链接无效".to_string())?;
    let valid_url =
        validate_github_profile_url(raw_url).ok_or_else(|| "GitHub 链接无效".to_string())?;
    #[allow(deprecated)]
    app.shell()
        .open(valid_url.as_str(), None)
        .map_err(|e| format!("无法打开 GitHub 链接：{e}"))?;
    Ok(())
}

#[tauri::command]
pub async fn github_refresh(
    window: WebviewWindow,
    state: State<'_, AppState>,
) -> Result<Value, String> {
    authorize_usage_window(window.label())?;
    let github = state
        .local_api
        .refresh_github()
        .await
        .map_err(local_api_err)?;
    state.caches.invalidate("Status");
    Ok(github)
}

#[tauri::command]
pub async fn github_get_contributions(
    window: WebviewWindow,
    state: State<'_, AppState>,
    range: Value,
) -> Result<Value, String> {
    authorize_main_window(window.label())?;
    let (date, month) = validate_github_contribution_range(&range)?;
    state
        .local_api
        .github_contributions(date.as_deref(), month.as_deref())
        .await
        .map_err(local_api_err)
}

#[tauri::command]
pub async fn status_get(
    window: WebviewWindow,
    state: State<'_, AppState>,
    options: Option<Value>,
) -> Result<Value, String> {
    authorize_usage_window(window.label())?;
    let force = extract_force(&options);
    if force {
        state.caches.invalidate("Status");
    }
    let ttl = if force {
        std::time::Duration::ZERO
    } else {
        STATUS_CACHE_TTL
    };
    let api = state.local_api.clone();
    state
        .caches
        .get_or_fetch("Status", ttl, move || async move {
            api.status(force).await.map_err(local_api_err)
        })
        .await
}

#[tauri::command]
pub fn health_sync_get_status(
    window: WebviewWindow,
    state: State<'_, AppState>,
) -> Result<Value, String> {
    authorize_usage_window(window.label())?;
    let include_pairing_token = window.label() == MAIN_WINDOW_LABEL;
    let server_opt = state
        .health_sync
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();

    Ok(match server_opt {
        Some(server) => {
            let mut status = server.get_status(include_pairing_token);
            if !include_pairing_token {
                status.connection_urls.clear();
            }
            serde_json::to_value(status).unwrap_or_else(|_| json!({}))
        }
        None => json!({
            "schemaVersion": 2,
            "state": "error",
            "error": "Windows 健康接收服务未启动",
            "snapshot": null,
            "desktopStatus": null,
            "lastReceivedAt": null,
            "heartRateHistory": [],
            "connectionUrls": [],
        }),
    })
}

#[tauri::command]
pub fn health_sync_publish_desktop_status(
    window: WebviewWindow,
    state: State<'_, AppState>,
    payload: Value,
) -> Result<Value, String> {
    authorize_main_window(window.label())?;
    let server = state
        .health_sync
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone()
        .ok_or_else(|| "Windows 健康接收服务未启动".to_string())?;
    let merged = server
        .set_desktop_status_snapshot(&payload)
        .map_err(|e| e.to_string())?;
    serde_json::to_value(merged).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn network_speed(
    window: WebviewWindow,
    state: State<'_, AppState>,
) -> Result<Value, String> {
    authorize_usage_window(window.label())?;
    let snapshot = state.network_speed.read_speed().await;
    Ok(serde_json::to_value(snapshot).unwrap_or_else(|_| json!({})))
}

#[tauri::command]
pub async fn weather_set_location(
    app: AppHandle,
    window: WebviewWindow,
    state: State<'_, AppState>,
    location: Value,
) -> Result<Value, String> {
    authorize_main_window(window.label())?;
    let (latitude, longitude) = normalize_weather_coordinates(&location)?;
    let api = state.local_api.clone();
    state
        .weather_ops
        .run(&app, move || async move {
            api.refresh_weather(Some(WeatherLocationInput {
                latitude,
                longitude,
            }))
            .await
            .map_err(|e| format!("Weather refresh failed: {}", e.message()))
        })
        .await
}

#[tauri::command]
pub async fn weather_search_locations(
    window: WebviewWindow,
    state: State<'_, AppState>,
    query: Option<Value>,
) -> Result<Value, String> {
    authorize_main_window(window.label())?;
    let trimmed = query
        .as_ref()
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_string();
    if trimmed.is_empty() {
        return Ok(json!({ "locations": [] }));
    }
    let cache_key = format!("QWeather location search:{trimmed}");
    let api = state.local_api.clone();
    state
        .caches
        .get_or_fetch(&cache_key, WEATHER_SEARCH_CACHE_TTL, move || async move {
            api.search_weather_locations(&trimmed)
                .await
                .map_err(local_api_err)
        })
        .await
}

#[tauri::command]
pub async fn weather_set_manual_location(
    app: AppHandle,
    window: WebviewWindow,
    state: State<'_, AppState>,
    location: Value,
) -> Result<Value, String> {
    authorize_main_window(window.label())?;
    let parsed: ManualWeatherLocationInput =
        serde_json::from_value(location).map_err(|e| format!("Weather location failed: {e}"))?;
    let api = state.local_api.clone();
    state
        .weather_ops
        .run(&app, move || async move {
            api.set_manual_weather_location(parsed)
                .await
                .map_err(|e| format!("Weather location failed: {}", e.message()))
        })
        .await
}

#[tauri::command]
pub async fn weather_refresh(
    app: AppHandle,
    window: WebviewWindow,
    state: State<'_, AppState>,
) -> Result<Value, String> {
    authorize_usage_window(window.label())?;
    let api = state.local_api.clone();
    state
        .weather_ops
        .run(&app, move || async move {
            api.refresh_weather(None)
                .await
                .map_err(|e| format!("Weather refresh failed: {}", e.message()))
        })
        .await
}

#[tauri::command]
pub fn weather_get_settings(
    window: WebviewWindow,
    state: State<'_, AppState>,
) -> Result<Value, String> {
    authorize_main_window(window.label())?;
    Ok(weather_settings_response(&state))
}

#[tauri::command]
pub fn weather_save_settings(
    window: WebviewWindow,
    state: State<'_, AppState>,
    settings: Value,
) -> Result<Value, String> {
    authorize_main_window(window.label())?;
    let obj = settings.as_object();
    let get_trimmed = |key: &str| -> String {
        obj.and_then(|o| o.get(key))
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("")
            .to_string()
    };

    let api_key = get_trimmed("apiKey");
    let api_host = validate_weather_api_host(&get_trimmed("apiHost"))?;
    let project_id = get_trimmed("projectId");
    let credential_id = get_trimmed("credentialId");
    let private_key = get_trimmed("privateKey");

    let current_host = state
        .service_settings
        .effective_settings()
        .qweather_api_host;
    let host_changed = !current_host.trim().eq_ignore_ascii_case(&api_host);
    let clear = if host_changed {
        ServiceSettingsSecretClear::qweather_secrets()
    } else {
        ServiceSettingsSecretClear::default()
    };

    let patch = ServiceSettingsPatch {
        qweather_api_host: Some(api_host),
        qweather_project_id: Some(project_id),
        qweather_credential_id: Some(credential_id),
        qweather_api_key: (!api_key.is_empty()).then_some(api_key),
        qweather_private_key: (!private_key.is_empty()).then_some(private_key),
        ..Default::default()
    };
    state
        .service_settings
        .persist_patch_with_clear(&patch, clear)
        .map_err(|e| e.to_string())?;
    state.weather_ops.invalidate();
    Ok(weather_settings_response(&state))
}

#[tauri::command]
pub async fn weather_get_usage(
    window: WebviewWindow,
    state: State<'_, AppState>,
) -> Result<Value, String> {
    authorize_usage_window(window.label())?;
    let api = state.local_api.clone();
    state
        .caches
        .get_or_fetch(
            "QWeather usage",
            WEATHER_USAGE_CACHE_TTL,
            move || async move { api.get_weather_usage().map_err(local_api_err) },
        )
        .await
}

#[tauri::command]
pub async fn weather_get_alerts(
    window: WebviewWindow,
    state: State<'_, AppState>,
) -> Result<Value, String> {
    authorize_usage_window(window.label())?;
    get_cached_weather_alerts(&state).await
}

#[tauri::command]
pub async fn weather_refresh_official_usage(
    window: WebviewWindow,
    state: State<'_, AppState>,
) -> Result<Value, String> {
    authorize_main_window(window.label())?;
    state
        .local_api
        .refresh_weather_official_usage()
        .await
        .map_err(local_api_err)
}

#[tauri::command]
pub async fn weather_refresh_alerts(
    window: WebviewWindow,
    state: State<'_, AppState>,
) -> Result<Value, String> {
    authorize_usage_window(window.label())?;
    state.caches.invalidate("QWeather alerts");
    let alerts = get_cached_weather_alerts(&state).await?;
    state.caches.invalidate("Notifications");
    state.schedule_digest_refresh();
    Ok(alerts)
}

#[tauri::command]
pub async fn mail_get_settings(
    window: WebviewWindow,
    state: State<'_, AppState>,
) -> Result<Value, String> {
    authorize_main_window(window.label())?;
    let api = state.local_api.clone();
    state
        .caches
        .get_or_fetch("Mail settings", MAIL_CACHE_TTL, move || async move {
            serde_json::to_value(api.get_mail_settings()).map_err(|e| e.to_string())
        })
        .await
}

#[tauri::command]
pub async fn mail_save_settings(
    window: WebviewWindow,
    state: State<'_, AppState>,
    settings: Value,
) -> Result<Value, String> {
    authorize_main_window(window.label())?;
    let obj = settings.as_object();
    let raw_address = obj
        .and_then(|o| o.get("address"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let raw_auth = obj
        .and_then(|o| o.get("authCode"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let current_effective = state.service_settings.effective_settings();
    let (address, auth_code) = validate_qq_mail_settings_input(
        raw_address,
        raw_auth,
        &current_effective.qq_mail_auth_code,
    )?;

    let patch = ServiceSettingsPatch {
        qq_mail_address: Some(address),
        qq_mail_auth_code: Some(auth_code),
        qq_mail_imap_host: Some(DEFAULT_QQ_MAIL_IMAP_HOST.to_string()),
        qq_mail_imap_port: Some(DEFAULT_QQ_MAIL_IMAP_PORT.to_string()),
        qq_mail_smtp_host: Some(DEFAULT_QQ_MAIL_SMTP_HOST.to_string()),
        qq_mail_smtp_port: Some(DEFAULT_QQ_MAIL_SMTP_PORT.to_string()),
        ..Default::default()
    };
    let pub_settings = state
        .service_settings
        .persist_patch(&patch)
        .map_err(|e| e.to_string())?;

    state.caches.invalidate("Mail settings");
    state.caches.invalidate("Mail outline");

    let connected = state
        .local_api
        .connect_mail()
        .await
        .map(|r| r.connected)
        .unwrap_or(false);

    let resp = MailSettingsResponse {
        configured: true,
        connected,
        address: pub_settings.qq_mail_address,
        protocol: "IMAP".to_string(),
        query: MAIL_QUERY.to_string(),
        window_days: MAIL_WINDOW_DAYS,
        imap: MailEndpointSettings {
            host: pub_settings.qq_mail_imap_host,
            port: pub_settings
                .qq_mail_imap_port
                .parse::<u16>()
                .unwrap_or(QQ_IMAP_PORT),
            secure: QQ_IMAP_SECURE,
        },
        smtp: MailEndpointSettings {
            host: pub_settings.qq_mail_smtp_host,
            port: pub_settings
                .qq_mail_smtp_port
                .parse::<u16>()
                .unwrap_or(QQ_SMTP_PORT),
            secure: QQ_SMTP_SECURE,
        },
        updated_at: None,
    };
    serde_json::to_value(resp).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn mail_get_outline(
    window: WebviewWindow,
    state: State<'_, AppState>,
) -> Result<Value, String> {
    authorize_main_window(window.label())?;
    let api = state.local_api.clone();
    state
        .caches
        .get_or_fetch("Mail outline", MAIL_CACHE_TTL, move || async move {
            let outline = api.get_mail_outline().await.map_err(local_api_err)?;
            serde_json::to_value(outline).map_err(|e| e.to_string())
        })
        .await
}

#[tauri::command]
pub async fn mail_get_unread_count(
    window: WebviewWindow,
    state: State<'_, AppState>,
) -> Result<Value, String> {
    authorize_usage_window(window.label())?;
    let api = state.local_api.clone();
    let outline_val = state
        .caches
        .get_or_fetch("Mail outline", MAIL_CACHE_TTL, move || async move {
            let outline = api.get_mail_outline().await.map_err(local_api_err)?;
            serde_json::to_value(outline).map_err(|e| e.to_string())
        })
        .await?;
    Ok(extract_mail_unread_summary(&outline_val))
}

#[tauri::command]
pub async fn mail_refresh(
    window: WebviewWindow,
    state: State<'_, AppState>,
) -> Result<Value, String> {
    authorize_main_window(window.label())?;
    let outline = state
        .local_api
        .refresh_mail_outline()
        .await
        .map_err(local_api_err)?;
    state.caches.invalidate("Mail outline");
    state.caches.invalidate("Notifications");
    state.schedule_digest_refresh();
    serde_json::to_value(outline).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn mail_connect(
    window: WebviewWindow,
    state: State<'_, AppState>,
) -> Result<Value, String> {
    authorize_main_window(window.label())?;
    let payload = state
        .local_api
        .connect_mail()
        .await
        .map_err(local_api_err)?;
    state.caches.invalidate("Mail settings");
    state.caches.invalidate("Mail outline");
    serde_json::to_value(payload).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn mail_get_message(
    window: WebviewWindow,
    state: State<'_, AppState>,
    uid: Value,
) -> Result<Value, String> {
    authorize_main_window(window.label())?;
    let message_uid = extract_id_or_uid(&uid);
    if message_uid.is_empty() {
        return Err("邮件 UID 不能为空".to_string());
    }
    let detail = state
        .local_api
        .get_mail_message_detail(&message_uid)
        .await
        .map_err(local_api_err)?;
    serde_json::to_value(detail).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn email_read_message(
    window: WebviewWindow,
    state: State<'_, AppState>,
    uid: Value,
) -> Result<Value, String> {
    authorize_main_window(window.label())?;
    let message_uid = extract_id_or_uid(&uid);
    if message_uid.is_empty() {
        return Err("邮件 UID 不能为空".to_string());
    }
    let detail = state
        .local_api
        .read_mail_message_detail(&message_uid)
        .await
        .map_err(local_api_err)?;
    state.caches.invalidate("Mail outline");
    state.caches.invalidate("Notifications");
    state.schedule_digest_refresh();
    serde_json::to_value(detail).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn mail_mark_all_read(
    window: WebviewWindow,
    state: State<'_, AppState>,
) -> Result<Value, String> {
    authorize_main_window(window.label())?;
    let outline = state
        .local_api
        .mark_mail_messages_read()
        .await
        .map_err(local_api_err)?;
    state.caches.invalidate("Mail outline");
    state.caches.invalidate("Notifications");
    state.schedule_digest_refresh();
    serde_json::to_value(outline).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn mail_mark_unread(
    window: WebviewWindow,
    state: State<'_, AppState>,
    uid: Value,
) -> Result<Value, String> {
    authorize_main_window(window.label())?;
    let message_uid = extract_id_or_uid(&uid);
    if message_uid.is_empty() {
        return Err("邮件 UID 不能为空".to_string());
    }
    let payload = state
        .local_api
        .mark_mail_message_unread(&message_uid)
        .await
        .map_err(local_api_err)?;
    state.caches.invalidate("Mail outline");
    state.caches.invalidate("Notifications");
    state.schedule_digest_refresh();
    serde_json::to_value(payload).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn mail_open(app: AppHandle, window: WebviewWindow) -> Result<Value, String> {
    authorize_main_window(window.label())?;
    #[allow(deprecated)]
    app.shell()
        .open("https://mail.qq.com/", None)
        .map_err(|e| format!("无法打开 QQ 邮箱：{e}"))?;
    Ok(json!({ "opened": true }))
}

#[tauri::command]
pub async fn notifications_get(
    window: WebviewWindow,
    state: State<'_, AppState>,
    options: Option<Value>,
) -> Result<Value, String> {
    authorize_usage_window(window.label())?;
    let force = extract_force(&options);
    let skip_source_sync = extract_skip_source_sync(&options);
    load_normalized_notifications(&state, force, skip_source_sync).await
}

#[tauri::command]
pub async fn notification_get_digest(
    window: WebviewWindow,
    state: State<'_, AppState>,
) -> Result<Value, String> {
    authorize_usage_window(window.label())?;
    let digest = state
        .local_api
        .digest_snapshot()
        .await
        .map_err(local_api_err)?;
    serde_json::to_value(digest).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn notifications_get_detail(
    window: WebviewWindow,
    state: State<'_, AppState>,
    id: Value,
) -> Result<Value, String> {
    authorize_main_window(window.label())?;
    let safe_id = extract_id_or_uid(&id);
    if safe_id.is_empty() {
        return Err("Notification id is required".to_string());
    }
    let detail = state
        .local_api
        .get_notification_detail(&safe_id)
        .await
        .map_err(local_api_err)?;
    serde_json::to_value(detail).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn notifications_navigate(
    app: AppHandle,
    window: WebviewWindow,
    state: State<'_, AppState>,
    action: Value,
) -> Result<Value, String> {
    authorize_main_window(window.label())?;
    let resolved = state
        .local_api
        .resolve_navigation(&action)
        .await
        .map_err(local_api_err)?;
    if resolved.kind != "navigate" {
        return Err("Notification action is not navigable".to_string());
    }
    app_windows::show_main_window(&app, Some(Value::Object(resolved.payload.clone())));
    Ok(json!({ "ok": true, "action": resolved }))
}

#[tauri::command]
pub fn notifications_copy(window: WebviewWindow, text: Value) -> Result<Value, String> {
    authorize_main_window(window.label())?;
    let content = text.as_str().unwrap_or("");
    if content.is_empty() {
        return Err("Notification copy text is empty".to_string());
    }
    copy_text_to_clipboard(content)?;
    Ok(json!({ "ok": true }))
}

#[tauri::command]
pub async fn notifications_mark_read(
    window: WebviewWindow,
    state: State<'_, AppState>,
    id: Value,
) -> Result<Value, String> {
    authorize_main_window(window.label())?;
    let safe_id = extract_id_or_uid(&id);
    if safe_id.is_empty() {
        return Err("Notification id is required".to_string());
    }
    let summary = state
        .local_api
        .mark_notification_read(&safe_id)
        .await
        .map_err(local_api_err)?;
    state.caches.invalidate("Notifications");
    state.schedule_digest_refresh();
    serde_json::to_value(state.normalize_api_notifications(summary)).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn notifications_mark_read_many(
    window: WebviewWindow,
    state: State<'_, AppState>,
    ids: Value,
) -> Result<Value, String> {
    authorize_main_window(window.label())?;
    let safe_ids = validate_notification_ids(&ids)?;
    let summary = state
        .local_api
        .mark_development_notifications_read(&safe_ids)
        .await
        .map_err(local_api_err)?;
    state.caches.invalidate("Notifications");
    state.schedule_digest_refresh();
    serde_json::to_value(state.normalize_api_notifications(summary)).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn notifications_mark_all_read(
    window: WebviewWindow,
    state: State<'_, AppState>,
) -> Result<Value, String> {
    authorize_main_window(window.label())?;
    let summary = state
        .local_api
        .mark_all_notifications_read()
        .await
        .map_err(local_api_err)?;
    state.caches.invalidate("Notifications");
    state.schedule_digest_refresh();
    serde_json::to_value(state.normalize_api_notifications(summary)).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn notifications_clear(
    window: WebviewWindow,
    state: State<'_, AppState>,
) -> Result<Value, String> {
    authorize_main_window(window.label())?;
    let summary = state
        .local_api
        .clear_notifications()
        .await
        .map_err(local_api_err)?;
    state.caches.invalidate("Notifications");
    state.schedule_digest_refresh();
    serde_json::to_value(state.normalize_api_notifications(summary)).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn notifications_clear_read(
    window: WebviewWindow,
    state: State<'_, AppState>,
) -> Result<Value, String> {
    authorize_main_window(window.label())?;
    let summary = state
        .local_api
        .clear_read_notifications()
        .await
        .map_err(local_api_err)?;
    state.caches.invalidate("Notifications");
    state.schedule_digest_refresh();
    serde_json::to_value(state.normalize_api_notifications(summary)).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn notifications_push_test(
    window: WebviewWindow,
    state: State<'_, AppState>,
) -> Result<Value, String> {
    authorize_main_window(window.label())?;
    state
        .local_api
        .push_notification(&NotificationPayload {
            source: "codex".to_string(),
            title: "Codex 任务完成".to_string(),
            message: Some("WinPlate 已收到一条本地测试通知".to_string()),
            level: "success".to_string(),
            external_url: None,
            created_at: None,
            id: None,
        })
        .map_err(local_api_err)?;
    state.caches.invalidate("Notifications");
    state.schedule_digest_refresh();
    load_normalized_notifications(&state, true, true).await
}

#[tauri::command]
pub async fn codex_usage(
    window: WebviewWindow,
    state: State<'_, AppState>,
    options: Option<Value>,
) -> Result<Value, String> {
    authorize_usage_window(window.label())?;
    let force = extract_force(&options);
    let usage = state.codex.read_usage(force).await;
    Ok(serde_json::to_value(usage).unwrap_or_else(|_| json!({})))
}

#[tauri::command]
pub async fn codex_token_usage(
    window: WebviewWindow,
    state: State<'_, AppState>,
    options: Option<Value>,
) -> Result<Value, String> {
    authorize_usage_window(window.label())?;
    let force = extract_force(&options);
    let usage = state.codex.read_token_usage(force).await;
    Ok(serde_json::to_value(usage).unwrap_or_else(|_| json!({})))
}

#[tauri::command]
pub async fn antigravity_usage(
    window: WebviewWindow,
    state: State<'_, AppState>,
    options: Option<Value>,
) -> Result<Value, String> {
    authorize_usage_window(window.label())?;
    let force = extract_force(&options);
    let usage = state.antigravity.read_usage(force).await;
    Ok(serde_json::to_value(usage).unwrap_or_else(|_| json!({})))
}

#[tauri::command]
pub async fn antigravity_token_usage(
    window: WebviewWindow,
    state: State<'_, AppState>,
    options: Option<Value>,
) -> Result<Value, String> {
    authorize_usage_window(window.label())?;
    let force = extract_force(&options);
    let usage = state.antigravity.read_token_usage(force).await;
    Ok(serde_json::to_value(usage).unwrap_or_else(|_| json!({})))
}

#[tauri::command]
pub fn deepseek_get_settings(
    window: WebviewWindow,
    state: State<'_, AppState>,
) -> Result<Value, String> {
    authorize_main_window(window.label())?;
    Ok(deepseek_settings_response(&state))
}

#[tauri::command]
pub async fn deepseek_save_settings(
    window: WebviewWindow,
    state: State<'_, AppState>,
    settings: Value,
) -> Result<Value, String> {
    authorize_main_window(window.label())?;
    let obj = settings.as_object();
    let api_key = obj
        .and_then(|o| o.get("apiKey"))
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_string();
    let requested_base_url = obj
        .and_then(|o| o.get("baseUrl"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let base_url = validate_deepseek_base_url(requested_base_url)?;

    let current_base = state
        .service_settings
        .effective_settings()
        .deepseek_base_url;
    let clear = if deepseek_endpoint_changed(&current_base, &base_url) {
        ServiceSettingsSecretClear::deepseek_api_key()
    } else {
        ServiceSettingsSecretClear::default()
    };

    let patch = ServiceSettingsPatch {
        deepseek_base_url: Some(base_url),
        deepseek_api_key: (!api_key.is_empty()).then_some(api_key),
        ..Default::default()
    };
    state
        .service_settings
        .persist_patch_with_clear(&patch, clear)
        .map_err(|e| e.to_string())?;
    state.deepseek.clear_cache().await;
    Ok(deepseek_settings_response(&state))
}

#[tauri::command]
pub async fn deepseek_usage(
    window: WebviewWindow,
    state: State<'_, AppState>,
    options: Option<Value>,
) -> Result<Value, String> {
    authorize_usage_window(window.label())?;
    let force = extract_force(&options);
    let effective = state.service_settings.effective_settings();
    let cfg = DeepSeekConfig::new(effective.deepseek_api_key, effective.deepseek_base_url);
    let usage = state.deepseek.read_usage(&cfg, force).await;
    serde_json::to_value(usage).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn window_set_theme(
    app: AppHandle,
    window: WebviewWindow,
    theme: Option<Value>,
) -> Result<(), String> {
    authorize_main_window(window.label())?;
    let theme_str = theme.as_ref().and_then(Value::as_str).unwrap_or("dark");
    app_windows::set_main_window_theme(&app, theme_str);
    Ok(())
}

#[tauri::command]
pub fn window_minimize(app: AppHandle, window: WebviewWindow) -> Result<(), String> {
    authorize_main_window(window.label())?;
    app_windows::minimize_main_window(&app);
    Ok(())
}

#[tauri::command]
pub fn window_toggle_maximize(app: AppHandle, window: WebviewWindow) -> Result<bool, String> {
    authorize_main_window(window.label())?;
    Ok(app_windows::toggle_maximize_main_window(&app))
}

#[tauri::command]
pub fn window_close(app: AppHandle, window: WebviewWindow) -> Result<(), String> {
    authorize_main_window(window.label())?;
    app_windows::close_main_window(&app);
    Ok(())
}

#[tauri::command]
pub fn floating_set_pinned(
    app: AppHandle,
    window: WebviewWindow,
    value: Value,
) -> Result<bool, String> {
    authorize_floating_window(window.label())?;
    Ok(app_windows::set_floating_pinned(&app, json_truthy(&value)))
}

#[tauri::command]
pub fn floating_pin_interactive(
    app: AppHandle,
    window: WebviewWindow,
    value: Value,
) -> Result<(), String> {
    authorize_floating_window(window.label())?;
    app_windows::set_floating_pin_interactive(&app, json_truthy(&value));
    Ok(())
}

#[tauri::command]
pub fn floating_restore_capsule(app: AppHandle, window: WebviewWindow) -> Result<bool, String> {
    authorize_floating_window(window.label())?;
    Ok(app_windows::restore_floating_capsule(&app))
}

#[tauri::command]
pub fn tooltip_show(app: AppHandle, window: WebviewWindow, payload: Value) -> Result<(), String> {
    authorize_floating_window(window.label())?;
    app_windows::show_tooltip_window(&app, payload);
    Ok(())
}

#[tauri::command]
pub fn tooltip_hide(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> Result<(), String> {
    authorize_floating_window(window.label())?;
    let _ = payload;
    app_windows::hide_tooltip_window(&app);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_label_authorization_enforces_strict_isolation() {
        assert!(authorize_main_window("main").is_ok());
        assert!(authorize_main_window("floating").is_err());
        assert!(authorize_main_window("tooltip").is_err());
        assert!(authorize_main_window("").is_err());

        assert!(authorize_floating_window("floating").is_ok());
        assert!(authorize_floating_window("main").is_err());
        assert!(authorize_floating_window("tooltip").is_err());

        assert!(authorize_usage_window("main").is_ok());
        assert!(authorize_usage_window("floating").is_ok());
        assert!(authorize_usage_window("tooltip").is_err());
        assert!(authorize_usage_window("external").is_err());

        assert!(authorize_any_app_window("main").is_ok());
        assert!(authorize_any_app_window("floating").is_ok());
        assert!(authorize_any_app_window("tooltip").is_ok());
        assert!(authorize_any_app_window("external").is_err());
    }

    #[test]
    fn github_profile_url_validation_accepts_only_safe_github_routes() {
        let valid = [
            "https://github.com/octocat",
            "https://github.com/octocat/Hello-World.rs",
            "https://github.com/octocat/Hello-World/commit/abcdef1",
            "https://github.com/octocat/Hello-World/commit/0123456789abcdef0123456789abcdef01234567",
        ];
        for url in valid {
            assert!(
                validate_github_profile_url(url).is_some(),
                "expected valid: {url}"
            );
        }

        let invalid = [
            "http://github.com/octocat",
            "https://gist.github.com/octocat",
            "https://github.com:8443/octocat",
            "https://user:pass@github.com/octocat",
            "https://github.com/octocat?tab=stars",
            "https://github.com/octocat#bio",
            "https://github.com/..",
            "https://github.com/octocat/..",
            "https://github.com/octocat/Hello-World/issues/12",
            "https://github.com/octocat/Hello-World/commit/abc123",
            "https://github.com/octocat/Hello-World/commit/ggggggg",
            "javascript:alert(1)",
        ];
        for url in invalid {
            assert!(
                validate_github_profile_url(url).is_none(),
                "expected rejected: {url}"
            );
        }
    }

    #[test]
    fn github_contribution_range_and_weather_validators() {
        assert_eq!(
            validate_github_contribution_range(&json!({ "date": "2026-12-10" })).unwrap(),
            (Some("2026-12-10".to_string()), None)
        );
        assert_eq!(
            validate_github_contribution_range(&json!({ "month": "2026-12" })).unwrap(),
            (None, Some("2026-12".to_string()))
        );
        assert!(validate_github_contribution_range(&json!({ "date": "2026-12" })).is_err());
        assert!(validate_github_contribution_range(
            &json!({ "date": "2026-12-10", "month": "2026-12" })
        )
        .is_err());
        assert!(validate_github_contribution_range(&json!({})).is_err());

        assert_eq!(
            normalize_weather_coordinates(&json!({ "latitude": "31.23", "longitude": 121.47 }))
                .unwrap(),
            (31.23, 121.47)
        );
        assert_eq!(
            normalize_weather_coordinates(&json!({ "latitude": -90, "longitude": 180 })).unwrap(),
            (-90.0, 180.0)
        );
        assert!(
            normalize_weather_coordinates(&json!({ "latitude": 90.1, "longitude": 0.0 })).is_err()
        );
        assert!(
            normalize_weather_coordinates(&json!({ "latitude": 0.0, "longitude": -180.1 }))
                .is_err()
        );
        assert!(normalize_weather_coordinates(&json!({ "latitude": "" })).is_err());

        assert_eq!(
            validate_weather_api_host(" devapi.qweather.com ").unwrap(),
            "devapi.qweather.com"
        );
        for bad_host in [
            "https://devapi.qweather.com",
            "devapi.qweather.com/v7",
            "user@devapi.qweather.com",
            "devapi.qweather.com?x=1",
            "devapi.qweather.com#frag",
            "devapi qweather.com",
            "devapi.qweather.com:443",
            ".devapi.qweather.com",
            "devapi.qweather.com.",
            "devapi..qweather.com",
            "-bad.qweather.com",
            "localhost",
            "127.0.0.1",
            "   ",
        ] {
            assert!(
                validate_weather_api_host(bad_host).is_err(),
                "expected invalid host: {bad_host}"
            );
        }
    }

    #[test]
    fn mail_deepseek_and_notification_validators() {
        assert_eq!(
            validate_qq_mail_settings_input(" 123456@QQ.COM ", "new-code", "old-code").unwrap(),
            ("123456@QQ.COM".to_string(), "new-code".to_string())
        );
        assert_eq!(
            validate_qq_mail_settings_input("123456@qq.com", "  ", " existing-secret ").unwrap(),
            ("123456@qq.com".to_string(), "existing-secret".to_string())
        );
        assert!(validate_qq_mail_settings_input("user@gmail.com", "code", "").is_err());
        assert!(validate_qq_mail_settings_input("123456@qq.com", "  ", "").is_err());

        assert_eq!(
            validate_deepseek_base_url("").unwrap(),
            DEEPSEEK_DEFAULT_BASE_URL
        );
        assert_eq!(
            validate_deepseek_base_url("https://api.deepseek.com/v1").unwrap(),
            "https://api.deepseek.com/v1"
        );
        assert!(validate_deepseek_base_url("http://api.deepseek.com").is_err());
        assert!(validate_deepseek_base_url("https://user:pass@api.deepseek.com").is_err());

        assert_eq!(
            validate_notification_ids(&json!(["n1", 42])).unwrap(),
            vec!["n1".to_string(), "42".to_string()]
        );
        assert!(validate_notification_ids(&json!([])).is_err());
        assert!(validate_notification_ids(&json!(["n1", " n1 "])).is_err());
        assert!(validate_notification_ids(&json!(["   "])).is_err());
        assert!(validate_notification_ids(&json!("not-array")).is_err());
    }

    #[test]
    fn host_change_detection_and_mail_unread_summary_work() {
        assert!(!deepseek_endpoint_changed(
            "https://api.deepseek.com",
            "https://API.DeepSeek.com"
        ));
        assert!(deepseek_endpoint_changed(
            "https://api.deepseek.com",
            "https://evil.example.com"
        ));
        assert!(deepseek_endpoint_changed(
            "https://api.deepseek.com",
            "https://api.deepseek.com/proxy"
        ));

        assert_eq!(
            extract_mail_unread_summary(&json!({
                "availability": "live",
                "unreadCount": 5,
                "items": [{ "unread": true }]
            })),
            json!({ "unreadCount": 5, "availability": "live" })
        );
        assert_eq!(
            extract_mail_unread_summary(&json!({
                "availability": "live",
                "unreadCount": null,
                "items": [
                    { "unread": true, "labels": [] },
                    { "unread": false, "labels": ["UNREAD"] },
                    { "unread": false, "labels": ["INBOX"] }
                ]
            })),
            json!({ "unreadCount": 2, "availability": "live" })
        );
    }
}
