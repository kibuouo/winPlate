use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use chrono::{Local, SecondsFormat, TimeZone, Utc};
use ed25519_dalek::{Signer, SigningKey};
use pkcs8::DecodePrivateKey;
use regex::Regex;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use tracing::warn;
use winplate_core::{weather_alert_color, weather_storage_level};

use crate::config::{clean_mail_text, truncate_chars, Clock, ConfigProvider};
use crate::db::{default_status_modules, Database};
use crate::error::LocalApiError;
use crate::notifications::{NotificationManager, PublishNotification};

pub const QWEATHER_CACHE_SECONDS: i64 = 600;
pub const QWEATHER_CACHE_MS: i64 = QWEATHER_CACHE_SECONDS * 1000;
pub const QWEATHER_CACHE_MAX_ENTRIES: usize = 64;
pub const QWEATHER_MONTHLY_LIMIT: i64 = 50_000;
pub const QWEATHER_DEFAULT_API_HOST: &str = "devapi.qweather.com";
pub const QWEATHER_JWT_UNCONFIGURED_ERROR: &str = "QWeather JWT 项目 ID、凭据 ID 或私钥尚未配置";

static COORD_QUERY_RE: OnceLock<Regex> = OnceLock::new();
static RESOLVED_ALERT_RE: OnceLock<Regex> = OnceLock::new();
static UPGRADED_ALERT_RE: OnceLock<Regex> = OnceLock::new();

fn coord_query_re() -> &'static Regex {
    COORD_QUERY_RE
        .get_or_init(|| Regex::new(r"^-?\d+(?:\.\d+)?,-?\d+(?:\.\d+)?$").expect("coord regex"))
}

fn resolved_alert_re() -> &'static Regex {
    RESOLVED_ALERT_RE.get_or_init(|| {
        Regex::new(r"(?i)解除|取消|撤销|终止|结束|失效|expired|cancel(?:led|ed)?|resolved|cleared")
            .expect("resolved alert regex")
    })
}

fn upgraded_alert_re() -> &'static Regex {
    UPGRADED_ALERT_RE.get_or_init(|| Regex::new(r"(?i)升级|提升为|升为|upgrade").expect("upgrade"))
}

/// Incoming coordinates payload for `POST /api/weather/refresh`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WeatherLocationInput {
    pub latitude: f64,
    pub longitude: f64,
}

/// Incoming city selection payload for `POST /api/weather/location/manual`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManualWeatherLocationInput {
    pub location_id: String,
    pub name: Option<String>,
    pub adm1: Option<String>,
    pub latitude: Option<f64>,
    pub longitude: Option<f64>,
}

/// Persisted weather location structure stored under `status_modules['weather_location']`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredWeatherLocation {
    pub source: String,
    pub query: String,
    pub location_id: Option<String>,
    pub name: Option<String>,
    pub adm1: Option<String>,
    pub latitude: Option<f64>,
    pub longitude: Option<f64>,
    pub display_location: Option<String>,
}

#[derive(Debug, Clone)]
pub struct WeatherHttpResponse {
    pub status: u16,
    pub body: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WeatherAuthKind {
    ApiKey,
    Jwt,
}

pub type BoxWeatherFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Transport abstraction allowing deterministic unit testing without live QWeather HTTP calls.
pub trait WeatherHttpTransport: Send + Sync {
    fn get<'a>(
        &'a self,
        url: &'a str,
        auth_kind: WeatherAuthKind,
        auth_token: &'a str,
        timeout: Duration,
    ) -> BoxWeatherFuture<'a, Result<WeatherHttpResponse, String>>;
}

/// Live QWeather transport using `reqwest::Client::builder().no_proxy()` (matching Python `trust_env=False`).
#[derive(Debug, Clone)]
pub struct ReqwestWeatherTransport {
    client: Client,
}

impl ReqwestWeatherTransport {
    pub fn new() -> Result<Self, LocalApiError> {
        let client = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(|err| {
                LocalApiError::Internal(format!("Failed to build QWeather HTTP client: {err}"))
            })?;
        Ok(Self { client })
    }
}

impl Default for ReqwestWeatherTransport {
    fn default() -> Self {
        Self::new().unwrap_or_else(|_| Self {
            client: Client::new(),
        })
    }
}

impl WeatherHttpTransport for ReqwestWeatherTransport {
    fn get<'a>(
        &'a self,
        url: &'a str,
        auth_kind: WeatherAuthKind,
        auth_token: &'a str,
        timeout: Duration,
    ) -> BoxWeatherFuture<'a, Result<WeatherHttpResponse, String>> {
        Box::pin(async move {
            let mut req = self
                .client
                .get(url)
                .timeout(timeout)
                .header("Accept", "application/json")
                .header("Accept-Encoding", "gzip")
                .header("User-Agent", "WinPlate");
            req = match auth_kind {
                WeatherAuthKind::ApiKey => req.header("X-QW-Api-Key", auth_token),
                WeatherAuthKind::Jwt => req.header("Authorization", format!("Bearer {auth_token}")),
            };
            let resp = req.send().await.map_err(|err| err.to_string())?;
            let status = resp.status().as_u16();
            let bytes = resp.bytes().await.map_err(|err| err.to_string())?;
            Ok(WeatherHttpResponse {
                status,
                body: bytes.to_vec(),
            })
        })
    }
}

pub fn qweather_jwt_configuration_error() -> &'static str {
    QWEATHER_JWT_UNCONFIGURED_ERROR
}

pub fn qweather_coord_query(longitude: f64, latitude: f64) -> String {
    format!("{longitude:.2},{latitude:.2}")
}

pub fn is_qweather_location_id(location: &str) -> bool {
    let trimmed = location.trim();
    !trimmed.is_empty() && trimmed.bytes().all(|b| b.is_ascii_digit())
}

pub fn is_qweather_coord_query(location: &str) -> bool {
    coord_query_re().is_match(location.trim())
}

pub fn qweather_display_location(place: Option<&Map<String, Value>>, fallback: &str) -> String {
    let Some(place) = place else {
        return fallback.to_string();
    };
    let raw_name = place
        .get("name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback);
    let name = clean_mail_text(raw_name, 80);
    let raw_adm1 = place.get("adm1").and_then(Value::as_str).unwrap_or("");
    let adm1 = clean_mail_text(raw_adm1, 80);
    if !name.is_empty() && !adm1.is_empty() && adm1 != name {
        format!("{name}, {adm1}")
    } else if !name.is_empty() {
        name
    } else {
        fallback.to_string()
    }
}

pub fn build_weather_wind_phrase(wind_direction: &str, wind_scale: &str) -> String {
    let direction = wind_direction.trim();
    let scale = wind_scale.trim();
    if !direction.is_empty() && !scale.is_empty() {
        format!("{direction}{scale}级")
    } else if !direction.is_empty() {
        direction.to_string()
    } else if !scale.is_empty() {
        format!("{scale}级风")
    } else {
        String::new()
    }
}

pub fn build_weather_notice(
    day_condition: &str,
    night_condition: &str,
    precipitation: f64,
    precipitation_probability: Option<i64>,
    humidity: i64,
    visibility: i64,
) -> &'static str {
    let combined = format!("{day_condition} {night_condition}");
    let wet_keywords = ["雨", "雪", "雷", "冰雹"];
    let has_wet = wet_keywords.iter().any(|kw| combined.contains(kw));
    if has_wet || precipitation >= 0.2 || precipitation_probability.is_some_and(|p| p >= 50) {
        return "出门记得带伞";
    }
    if humidity >= 85 {
        return "空气湿润";
    }
    if humidity <= 35 {
        return "空气偏干";
    }
    if visibility >= 15 {
        return "视野比较通透";
    }
    ""
}

#[allow(clippy::too_many_arguments)]
pub fn build_weather_summary(
    temperature: i64,
    feels_like: i64,
    day_condition: &str,
    night_condition: &str,
    wind_direction: &str,
    wind_scale: &str,
    precipitation: f64,
    precipitation_probability: Option<i64>,
    humidity: i64,
    visibility: i64,
) -> String {
    let mut parts: Vec<String> = Vec::new();
    if !day_condition.is_empty() && !night_condition.is_empty() {
        parts.push(format!("今天白天{day_condition}，夜晚{night_condition}"));
    } else if !day_condition.is_empty() {
        parts.push(format!("今天白天{day_condition}"));
    } else if !night_condition.is_empty() {
        parts.push(format!("今天夜晚{night_condition}"));
    }
    parts.push(format!("现在{temperature}°"));
    if (feels_like - temperature).abs() >= 3 {
        let trend = if feels_like > temperature {
            "会更闷热一些"
        } else {
            "会更凉一些"
        };
        parts.push(format!("体感{feels_like}°，{trend}"));
    } else {
        parts.push(format!("体感{feels_like}°"));
    }
    let wind_phrase = build_weather_wind_phrase(wind_direction, wind_scale);
    if !wind_phrase.is_empty() {
        parts.push(wind_phrase);
    }
    let notice = build_weather_notice(
        day_condition,
        night_condition,
        precipitation,
        precipitation_probability,
        humidity,
        visibility,
    );
    if !notice.is_empty() {
        parts.push(notice.to_string());
    }
    format!("{}。", parts.join("，"))
}

/// Sign an Ed25519 PKCS#8 PEM private key into a QWeather JWT (`EdDSA`, `kid`, `sub`, `iat`, `exp`).
pub fn sign_qweather_jwt(
    project_id: &str,
    credential_id: &str,
    private_key: &str,
    now_secs: i64,
) -> Result<String, LocalApiError> {
    let pem = private_key.trim().replace("\\n", "\n");
    let signing_key = SigningKey::from_pkcs8_pem(&pem).map_err(|err| {
        warn!(error = %err, "Failed to parse QWeather Ed25519 PKCS#8 private key");
        LocalApiError::Upstream(
            "QWeather 私钥格式无效，请重新粘贴完整的 Ed25519 PEM 私钥".to_string(),
        )
    })?;
    let header = json!({
        "alg": "EdDSA",
        "kid": credential_id,
        "typ": "JWT",
    });
    let claims = json!({
        "sub": project_id,
        "iat": now_secs - 30,
        "exp": now_secs + 900,
    });
    let header_bytes = serde_json::to_vec(&header)?;
    let claims_bytes = serde_json::to_vec(&claims)?;
    let signing_input = format!(
        "{}.{}",
        URL_SAFE_NO_PAD.encode(header_bytes),
        URL_SAFE_NO_PAD.encode(claims_bytes)
    );
    let signature = signing_key.sign(signing_input.as_bytes());
    let sig_b64 = URL_SAFE_NO_PAD.encode(signature.to_bytes());
    Ok(format!("{signing_input}.{sig_b64}"))
}

pub fn sum_metric_hours(value: &Value) -> i64 {
    match value {
        Value::Object(map) => {
            if let Some(Value::Array(hours)) = map.get("hours") {
                return hours
                    .iter()
                    .filter_map(|item| json_as_i64_trunc(Some(item)))
                    .sum();
            }
            map.values().map(sum_metric_hours).sum()
        }
        Value::Array(arr) => arr.iter().map(sum_metric_hours).sum(),
        _ => 0,
    }
}

pub fn sum_named_metric(value: &Value, name: &str) -> i64 {
    match value {
        Value::Object(map) => {
            let direct = map.get(name).map(sum_metric_hours).unwrap_or(0);
            let nested: i64 = map
                .iter()
                .filter(|(k, _)| k.as_str() != name)
                .map(|(_, v)| sum_named_metric(v, name))
                .sum();
            direct + nested
        }
        Value::Array(arr) => arr.iter().map(|item| sum_named_metric(item, name)).sum(),
        _ => 0,
    }
}

pub fn localized_weather_alert_title(title: &str, display_location: Option<&str>) -> String {
    let raw_title = clean_mail_text(title, 180);
    let safe_title = if raw_title.is_empty() {
        "天气预警".to_string()
    } else {
        raw_title
    };
    let safe_location = clean_mail_text(display_location.unwrap_or(""), 80);
    if safe_location.is_empty() || safe_title.contains(&safe_location) {
        return safe_title;
    }
    let primary_location = safe_location.split(',').next().unwrap_or("").trim();
    if !primary_location.is_empty() && safe_title.contains(primary_location) {
        return safe_title;
    }
    clean_mail_text(&format!("{safe_location}：{safe_title}"), 180)
}

pub fn weather_alert_lifecycle(
    alert: &Map<String, Value>,
    title: &str,
    message: &str,
) -> &'static str {
    let status = ["status", "action", "eventStatus", "msgType", "type"]
        .iter()
        .filter_map(|k| alert.get(*k))
        .map(json_scalar_to_string)
        .collect::<Vec<_>>()
        .join(" ");
    let combined = format!("{status} {title} {message}");
    if resolved_alert_re().is_match(&combined) {
        return "resolved";
    }
    if upgraded_alert_re().is_match(&combined) {
        return "upgraded";
    }
    "issued"
}

pub fn weather_alert_family_key(alert: &Map<String, Value>) -> Option<String> {
    let issuer_raw = ["senderName", "sender", "issuer", "organization"]
        .iter()
        .find_map(|k| {
            alert
                .get(*k)
                .map(json_scalar_to_string)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_default();
    let issuer = clean_mail_text(&issuer_raw, 120).to_lowercase();

    let event_raw = ["type", "typeName", "eventType", "event"]
        .iter()
        .find_map(|k| {
            alert
                .get(*k)
                .map(json_scalar_to_string)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_default();
    let event_type = clean_mail_text(&event_raw, 120).to_lowercase();

    if issuer.is_empty() || event_type.is_empty() {
        return None;
    }
    // Python `re.sub(r"\s+", " ", f"{issuer}\x1f{event_type}").strip()` treats ASCII 0x1c..0x1f as whitespace.
    let combined = format!("{issuer}\u{001f}{event_type}");
    let collapsed = combined
        .split(|c: char| c.is_whitespace() || matches!(c, '\u{001c}'..='\u{001f}'))
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let truncated = truncate_chars(collapsed.trim(), 240);
    if truncated.is_empty() {
        None
    } else {
        Some(truncated)
    }
}

pub fn weather_raw_color_token(alert: &Map<String, Value>) -> Option<String> {
    match alert.get("color") {
        Some(Value::Object(obj)) => {
            if let Some(code) = obj.get("code").and_then(Value::as_str) {
                let trimmed = code.trim().to_ascii_lowercase();
                if !trimmed.is_empty() {
                    return Some(trimmed);
                }
            }
        }
        Some(Value::String(s)) => {
            let trimmed = s.trim().to_ascii_lowercase();
            if !trimmed.is_empty() {
                return Some(trimmed);
            }
        }
        _ => {}
    }
    if let Some(sev) = alert.get("severity").and_then(Value::as_str) {
        let trimmed = sev.trim().to_ascii_lowercase();
        if !trimmed.is_empty() {
            return Some(trimmed);
        }
    }
    None
}

/// Validate `qweather_api_host` strictly as a bare RFC-compliant hostname without scheme,
/// userinfo, port, path, query, fragment, whitespace, or empty labels.
pub fn validate_qweather_api_host(raw: &str) -> Result<String, LocalApiError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(QWEATHER_DEFAULT_API_HOST.to_string());
    }
    if trimmed.len() > 253
        || trimmed.bytes().any(|b| {
            b.is_ascii_whitespace()
                || b.is_ascii_control()
                || matches!(b, b'/' | b'\\' | b'@' | b'?' | b'#' | b':')
        })
    {
        return Err(LocalApiError::Validation(
            "QWeather API Host 格式无效".to_string(),
        ));
    }
    for label in trimmed.split('.') {
        if label.is_empty() || label.len() > 63 {
            return Err(LocalApiError::Validation(
                "QWeather API Host 格式无效".to_string(),
            ));
        }
        let bytes = label.as_bytes();
        if !bytes[0].is_ascii_alphanumeric()
            || !bytes[bytes.len() - 1].is_ascii_alphanumeric()
            || !bytes
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || *b == b'-')
        {
            return Err(LocalApiError::Validation(
                "QWeather API Host 格式无效".to_string(),
            ));
        }
    }
    Ok(trimmed.to_string())
}

#[derive(Debug)]
struct BoundedWeatherCache {
    entries: HashMap<String, (i64, Value)>,
    order: VecDeque<String>,
    max_entries: usize,
}

impl BoundedWeatherCache {
    fn new(max_entries: usize) -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
            max_entries: max_entries.max(1),
        }
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
    }

    fn get(&self, key: &str) -> Option<&(i64, Value)> {
        self.entries.get(key)
    }

    #[cfg(test)]
    fn contains_key(&self, key: &str) -> bool {
        self.entries.contains_key(key)
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.len()
    }

    fn touch(&mut self, key: &str) {
        if self.entries.contains_key(key) {
            self.order.retain(|existing| existing != key);
            self.order.push_back(key.to_string());
        }
    }

    fn insert(&mut self, key: String, value: (i64, Value)) {
        self.order.retain(|existing| existing != &key);
        self.order.push_back(key.clone());
        self.entries.insert(key, value);
        while self.entries.len() > self.max_entries {
            if let Some(oldest) = self.order.pop_front() {
                self.entries.remove(&oldest);
            } else {
                break;
            }
        }
    }
}

/// Weather & QWeather alert service encapsulating caching, usage accounting, and versioned location writes.
#[derive(Clone)]
pub struct WeatherService {
    db: Database,
    config: Arc<dyn ConfigProvider>,
    clock: Arc<dyn Clock>,
    notifications: NotificationManager,
    transport: Arc<dyn WeatherHttpTransport>,
    cache: Arc<Mutex<BoundedWeatherCache>>,
    location_version: Arc<AtomicU64>,
    location_write_gate: Arc<tokio::sync::Mutex<()>>,
}

impl WeatherService {
    pub fn new(
        db: Database,
        config: Arc<dyn ConfigProvider>,
        clock: Arc<dyn Clock>,
        notifications: NotificationManager,
        transport: Arc<dyn WeatherHttpTransport>,
    ) -> Self {
        Self {
            db,
            config,
            clock,
            notifications,
            transport,
            cache: Arc::new(Mutex::new(BoundedWeatherCache::new(
                QWEATHER_CACHE_MAX_ENTRIES,
            ))),
            location_version: Arc::new(AtomicU64::new(0)),
            location_write_gate: Arc::new(tokio::sync::Mutex::new(())),
        }
    }

    pub fn clear_cache(&self) {
        if let Ok(mut guard) = self.cache.lock() {
            guard.clear();
        }
    }

    pub fn default_weather_status(&self) -> Value {
        let loc = self.config.qweather_location();
        default_status_modules(&loc)
            .into_iter()
            .find(|(k, _)| *k == "weather")
            .map(|(_, v)| v)
            .unwrap_or_else(|| json!({"source": "unconfigured"}))
    }

    fn current_month_day(&self) -> (String, String) {
        let now_ms = self.clock.now_ms();
        let dt = Local
            .timestamp_millis_opt(now_ms)
            .single()
            .unwrap_or_else(Local::now);
        (
            dt.format("%Y-%m").to_string(),
            dt.format("%Y-%m-%d").to_string(),
        )
    }

    pub fn record_qweather_request(&self) -> Result<(), LocalApiError> {
        let (month, day) = self.current_month_day();
        self.db.record_qweather_request(&month, &day)
    }

    pub fn qweather_usage(&self) -> Result<Value, LocalApiError> {
        let (month, day) = self.current_month_day();
        let (used, today) = self.db.get_qweather_usage_counts(&month, &day)?;
        let remaining = (QWEATHER_MONTHLY_LIMIT - used).max(0);
        let raw_percent =
            (used as f64 / QWEATHER_MONTHLY_LIMIT as f64 * 100.0 * 10.0).round() / 10.0;
        let percent = raw_percent.min(100.0);
        Ok(json!({
            "month": month,
            "used": used,
            "total": QWEATHER_MONTHLY_LIMIT,
            "remaining": remaining,
            "percent": percent,
            "today": today,
        }))
    }

    fn validated_api_host(&self) -> Result<String, LocalApiError> {
        let settings = self.config.effective_service_settings();
        validate_qweather_api_host(&settings.qweather_api_host)
    }

    fn build_qweather_url(
        &self,
        path: &str,
        params: &[(&str, &str)],
    ) -> Result<String, LocalApiError> {
        let host = self.validated_api_host()?;
        if params.is_empty() {
            Ok(format!("https://{host}{path}"))
        } else {
            let mut serializer = url::form_urlencoded::Serializer::new(String::new());
            for (k, v) in params {
                serializer.append_pair(k, v);
            }
            let query = serializer.finish();
            Ok(format!("https://{host}{path}?{query}"))
        }
    }

    async fn record_qweather_request_async(&self) -> Result<(), LocalApiError> {
        let this = self.clone();
        tokio::task::spawn_blocking(move || this.record_qweather_request())
            .await
            .map_err(|err| LocalApiError::Internal(format!("Weather usage task panicked: {err}")))?
    }

    pub async fn qweather_request(
        &self,
        path: &str,
        params: &[(&str, &str)],
    ) -> Result<Map<String, Value>, LocalApiError> {
        let settings = self.config.effective_service_settings();
        let api_key = settings.qweather_api_key.trim();
        if api_key.is_empty() {
            return Err(LocalApiError::Upstream(
                "QWEATHER_API_KEY is not configured".to_string(),
            ));
        }
        let url = self.build_qweather_url(path, params)?;
        self.record_qweather_request_async().await?;
        let response = self
            .transport
            .get(
                &url,
                WeatherAuthKind::ApiKey,
                api_key,
                Duration::from_secs(10),
            )
            .await
            .map_err(|err| LocalApiError::Upstream(format!("QWeather API unavailable: {err}")))?;

        if response.status != 200 {
            if matches!(response.status, 401 | 403) {
                return Err(LocalApiError::Upstream(
                    "QWeather API Key 无效、未授权，或 API Host 与订阅不匹配".to_string(),
                ));
            }
            return Err(LocalApiError::Upstream(format!(
                "QWeather API returned HTTP {}",
                response.status
            )));
        }
        let payload = decode_qweather_json_object(&response.body).map_err(|err| {
            LocalApiError::Upstream(format!("QWeather API returned an invalid response: {err}"))
        })?;
        let code = payload.get("code").and_then(Value::as_str);
        if code != Some("200") {
            let display_code = payload
                .get("code")
                .map(json_scalar_to_string)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "invalid response".to_string());
            return Err(LocalApiError::Upstream(format!(
                "QWeather API returned code {display_code}"
            )));
        }
        Ok(payload)
    }

    pub async fn qweather_jwt_request(
        &self,
        path: &str,
        params: &[(&str, &str)],
    ) -> Result<Map<String, Value>, LocalApiError> {
        let settings = self.config.effective_service_settings();
        let project_id = settings.qweather_project_id.trim();
        let credential_id = settings.qweather_credential_id.trim();
        let private_key = settings.qweather_private_key.trim();
        if project_id.is_empty() || credential_id.is_empty() || private_key.is_empty() {
            return Err(LocalApiError::Upstream(
                QWEATHER_JWT_UNCONFIGURED_ERROR.to_string(),
            ));
        }

        let now_secs = self.clock.now_ms() / 1000;
        let url = self.build_qweather_url(path, params)?;
        let token = sign_qweather_jwt(project_id, credential_id, private_key, now_secs)?;
        self.record_qweather_request_async().await?;
        let response = self
            .transport
            .get(&url, WeatherAuthKind::Jwt, &token, Duration::from_secs(10))
            .await
            .map_err(|err| LocalApiError::Upstream(format!("QWeather 接口不可用: {err}")))?;

        if response.status != 200 {
            let detail = decode_qweather_json_object(&response.body)
                .ok()
                .and_then(|obj| obj.get("error").cloned())
                .and_then(|err_val| {
                    err_val
                        .get("detail")
                        .and_then(Value::as_str)
                        .map(String::from)
                });
            if matches!(response.status, 401 | 403) {
                let mut msg = "QWeather JWT 凭据无效或权限不足".to_string();
                if let Some(d) = detail.filter(|s| !s.is_empty()) {
                    msg = format!("{msg}: {d}");
                }
                return Err(LocalApiError::Upstream(msg));
            }
            let mut msg = format!("QWeather 接口返回 HTTP {}", response.status);
            if let Some(d) = detail.filter(|s| !s.is_empty()) {
                msg = format!("{msg}: {d}");
            } else if response.status == 400 {
                msg = format!("{msg}，请检查该凭据的 Console API 请求量统计权限");
            }
            return Err(LocalApiError::Upstream(msg));
        }

        decode_qweather_json_object(&response.body)
            .map_err(|_| LocalApiError::Upstream("QWeather 接口返回了无效响应".to_string()))
    }

    pub async fn qweather_official_stats(&self) -> Result<Value, LocalApiError> {
        let payload_map = self.qweather_jwt_request("/metrics/v1/stats", &[]).await?;
        let payload = Value::Object(payload_map.clone());
        let success = sum_named_metric(&payload, "success");
        let errors = sum_named_metric(&payload, "errors");
        let as_of = payload_map
            .get("asOf")
            .or_else(|| payload_map.get("updateTime"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .unwrap_or_else(|| {
                let dt = Utc
                    .timestamp_millis_opt(self.clock.now_ms())
                    .single()
                    .unwrap_or_else(Utc::now);
                dt.to_rfc3339_opts(SecondsFormat::Secs, true)
            });
        Ok(json!({
            "total": success + errors,
            "success": success,
            "errors": errors,
            "asOf": as_of,
        }))
    }

    pub async fn search_locations(
        &self,
        query: &str,
        number: usize,
    ) -> Result<Vec<Value>, LocalApiError> {
        let safe_query = query.trim();
        if safe_query.is_empty() {
            return Ok(Vec::new());
        }
        let number_str = number.to_string();
        let payload = self
            .qweather_request(
                "/geo/v2/city/lookup",
                &[
                    ("location", safe_query),
                    ("number", &number_str),
                    ("lang", "zh"),
                ],
            )
            .await?;
        let Some(locations) = payload.get("location").and_then(Value::as_array) else {
            return Ok(Vec::new());
        };
        let mut results = Vec::new();
        for place_val in locations {
            let Some(place) = place_val.as_object() else {
                continue;
            };
            let id = place
                .get("id")
                .map(json_scalar_to_string)
                .unwrap_or_default()
                .trim()
                .to_string();
            if id.is_empty() {
                continue;
            }
            let name = place
                .get("name")
                .map(json_scalar_to_string)
                .unwrap_or_default()
                .trim()
                .to_string();
            let adm1 = place
                .get("adm1")
                .map(json_scalar_to_string)
                .unwrap_or_default()
                .trim()
                .to_string();
            let adm2 = place
                .get("adm2")
                .map(json_scalar_to_string)
                .unwrap_or_default()
                .trim()
                .to_string();
            let country = place
                .get("country")
                .map(json_scalar_to_string)
                .unwrap_or_default()
                .trim()
                .to_string();
            let display_parts: Vec<&str> = [name.as_str(), adm1.as_str(), country.as_str()]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect();
            let display_name = if display_parts.is_empty() {
                name.clone()
            } else {
                display_parts.join(" · ")
            };
            results.push(json!({
                "id": id,
                "name": name,
                "adm1": adm1,
                "adm2": adm2,
                "country": country,
                "lat": place.get("lat").cloned().unwrap_or(Value::Null),
                "lon": place.get("lon").cloned().unwrap_or(Value::Null),
                "displayName": display_name,
            }));
        }
        Ok(results)
    }

    async fn weather_visual_context(
        &self,
        latitude: Option<f64>,
        longitude: Option<f64>,
    ) -> Map<String, Value> {
        let mut out = Map::new();
        let (Some(lat), Some(lon)) = (latitude, longitude) else {
            out.insert("minutelySummary".to_string(), Value::String(String::new()));
            out.insert(
                "minutelyPrecipitation".to_string(),
                Value::Array(Vec::new()),
            );
            out.insert("airQuality".to_string(), Value::Null);
            return out;
        };

        let mut minutely_summary = String::new();
        let mut minutely_precipitation = Vec::new();
        let mut air_quality = Value::Null;

        let coord = qweather_coord_query(lon, lat);
        if let Ok(payload) = self
            .qweather_request("/v7/minutely/5m", &[("location", &coord), ("lang", "zh")])
            .await
        {
            minutely_summary = clean_mail_text(
                payload.get("summary").and_then(Value::as_str).unwrap_or(""),
                120,
            );
            if let Some(points) = payload.get("minutely").and_then(Value::as_array) {
                for point_val in points.iter().take(24) {
                    let Some(point) = point_val.as_object() else {
                        continue;
                    };
                    let precip = json_as_f64(point.get("precip")).unwrap_or(0.0).max(0.0);
                    let precip_type = if point
                        .get("type")
                        .and_then(Value::as_str)
                        .is_some_and(|s| s.eq_ignore_ascii_case("snow"))
                    {
                        "snow"
                    } else {
                        "rain"
                    };
                    minutely_precipitation.push(json!({
                        "time": point.get("fxTime").and_then(Value::as_str).unwrap_or(""),
                        "precipitation": precip,
                        "type": precip_type,
                    }));
                }
            }
        }

        let aqi_path = format!("/airquality/v1/current/{lat:.2}/{lon:.2}");
        if let Ok(payload) = self
            .qweather_jwt_request(&aqi_path, &[("lang", "zh")])
            .await
        {
            if let Some(indexes) = payload.get("indexes").and_then(Value::as_array) {
                let preferred = indexes
                    .iter()
                    .filter_map(Value::as_object)
                    .find(|item| {
                        item.get("code")
                            .and_then(Value::as_str)
                            .is_some_and(|c| c.starts_with("cn-"))
                    })
                    .or_else(|| indexes.iter().find_map(Value::as_object));
                if let Some(index) = preferred {
                    let color = index
                        .get("color")
                        .and_then(Value::as_object)
                        .cloned()
                        .unwrap_or_default();
                    let aqi_val = json_as_f64(index.get("aqi"))
                        .map(|n| json!(n))
                        .unwrap_or(Value::Null);
                    let alpha = json_as_f64(color.get("alpha")).unwrap_or(1.0);
                    air_quality = json!({
                        "aqi": aqi_val,
                        "display": index.get("aqiDisplay").map(json_scalar_to_string).unwrap_or_default(),
                        "category": index.get("category").map(json_scalar_to_string).unwrap_or_default(),
                        "color": {
                            "red": json_as_i64_trunc(color.get("red")).unwrap_or(0),
                            "green": json_as_i64_trunc(color.get("green")).unwrap_or(0),
                            "blue": json_as_i64_trunc(color.get("blue")).unwrap_or(0),
                            "alpha": alpha,
                        }
                    });
                }
            }
        }

        out.insert(
            "minutelySummary".to_string(),
            Value::String(minutely_summary),
        );
        out.insert(
            "minutelyPrecipitation".to_string(),
            Value::Array(minutely_precipitation),
        );
        out.insert("airQuality".to_string(), air_quality);
        out
    }

    pub async fn build_weather_status(
        &self,
        location: &str,
        display_location: Option<&str>,
        location_source: Option<&str>,
        latitude: Option<f64>,
        longitude: Option<f64>,
    ) -> Result<Map<String, Value>, LocalApiError> {
        let query = location.trim();
        let mut place: Option<Map<String, Value>> = None;
        let weather_location: String;
        let resolved_location: Value;

        if is_qweather_location_id(query) {
            weather_location = query.to_string();
            resolved_location = json!({
                "id": query,
                "name": display_location.filter(|s| !s.is_empty()).unwrap_or(query),
                "lat": latitude,
                "lon": longitude,
            });
        } else {
            let loc_payload = self
                .qweather_request(
                    "/geo/v2/city/lookup",
                    &[("location", query), ("number", "1"), ("lang", "zh")],
                )
                .await?;
            let matched = loc_payload
                .get("location")
                .and_then(Value::as_array)
                .and_then(|arr| arr.first())
                .and_then(Value::as_object)
                .cloned();
            let Some(found) = matched else {
                return Err(LocalApiError::Upstream(format!(
                    "QWeather could not find location: {query}"
                )));
            };
            let found_id = found
                .get("id")
                .map(json_scalar_to_string)
                .unwrap_or_default();
            if found_id.is_empty() {
                return Err(LocalApiError::Upstream(format!(
                    "QWeather could not find location: {query}"
                )));
            }
            weather_location = found_id.clone();
            let computed_display = qweather_display_location(Some(&found), query);
            resolved_location = json!({
                "id": found_id,
                "name": found.get("name").map(json_scalar_to_string).unwrap_or_default(),
                "adm1": found.get("adm1").map(json_scalar_to_string).unwrap_or_default(),
                "adm2": found.get("adm2").map(json_scalar_to_string).unwrap_or_default(),
                "country": found.get("country").map(json_scalar_to_string).unwrap_or_default(),
                "lat": found.get("lat").cloned().unwrap_or(Value::Null),
                "lon": found.get("lon").cloned().unwrap_or(Value::Null),
                "displayLocation": computed_display,
            });
            place = Some(found);
        }

        let weather_payload = self
            .qweather_request(
                "/v7/weather/now",
                &[
                    ("location", &weather_location),
                    ("lang", "zh"),
                    ("unit", "m"),
                ],
            )
            .await?;
        let hourly_payload = self
            .qweather_request(
                "/v7/weather/24h",
                &[
                    ("location", &weather_location),
                    ("lang", "zh"),
                    ("unit", "m"),
                ],
            )
            .await?;
        let daily_payload = self
            .qweather_request(
                "/v7/weather/7d",
                &[
                    ("location", &weather_location),
                    ("lang", "zh"),
                    ("unit", "m"),
                ],
            )
            .await?;

        let Some(now) = weather_payload.get("now").and_then(Value::as_object) else {
            return Err(LocalApiError::Upstream(
                "QWeather current weather response is missing 'now'".to_string(),
            ));
        };

        let temperature = json_as_i64_trunc(now.get("temp")).ok_or_else(|| {
            LocalApiError::Upstream("QWeather response missing 'temp'".to_string())
        })?;
        let feels_like = json_as_i64_trunc(now.get("feelsLike")).ok_or_else(|| {
            LocalApiError::Upstream("QWeather response missing 'feelsLike'".to_string())
        })?;
        let icon = now
            .get("icon")
            .map(json_scalar_to_string)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "999".to_string());
        let humidity = json_as_i64_trunc(now.get("humidity")).ok_or_else(|| {
            LocalApiError::Upstream("QWeather response missing 'humidity'".to_string())
        })?;
        let precipitation = json_as_f64(now.get("precip")).ok_or_else(|| {
            LocalApiError::Upstream("QWeather response missing 'precip'".to_string())
        })?;
        let pressure = json_as_i64_trunc(now.get("pressure")).ok_or_else(|| {
            LocalApiError::Upstream("QWeather response missing 'pressure'".to_string())
        })?;
        let visibility = json_as_i64_trunc(now.get("vis")).ok_or_else(|| {
            LocalApiError::Upstream("QWeather response missing 'vis'".to_string())
        })?;
        let cloud_cover = json_as_i64_trunc(now.get("cloud")).unwrap_or(0);
        let wind_speed = json_as_f64(now.get("windSpeed")).unwrap_or(0.0);
        let wind_degrees = json_as_i64_trunc(now.get("wind360")).unwrap_or(0);
        let wind_direction = now
            .get("windDir")
            .map(json_scalar_to_string)
            .unwrap_or_default();
        let wind_scale = now
            .get("windScale")
            .map(json_scalar_to_string)
            .unwrap_or_default();

        let hourly = hourly_payload
            .get("hourly")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let daily = daily_payload
            .get("daily")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);

        let precipitation_probability = hourly
            .first()
            .and_then(Value::as_object)
            .and_then(|item| json_as_i64_digits(item.get("pop")));

        let today = daily.first().and_then(Value::as_object);
        let day_condition = today
            .and_then(|d| d.get("textDay"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let night_condition = today
            .and_then(|d| d.get("textNight"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();

        let weather_summary = build_weather_summary(
            temperature,
            feels_like,
            &day_condition,
            &night_condition,
            &wind_direction,
            &wind_scale,
            precipitation,
            precipitation_probability,
            humidity,
            visibility,
        );

        let place_name = match &place {
            Some(p) => p
                .get("name")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(query)
                .to_string(),
            None => display_location
                .filter(|s| !s.is_empty())
                .unwrap_or(query)
                .to_string(),
        };
        let admin = place
            .as_ref()
            .and_then(|p| p.get("adm1"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let formatted_location = if !admin.is_empty() && admin != place_name {
            format!("{place_name}, {admin}")
        } else {
            place_name
        };

        let mut forecast = Vec::new();
        for item_val in daily.iter().take(5) {
            let Some(item) = item_val.as_object() else {
                continue;
            };
            let (Some(tmax), Some(tmin)) = (
                json_as_i64_trunc(item.get("tempMax")),
                json_as_i64_trunc(item.get("tempMin")),
            ) else {
                continue;
            };
            let precip_prob = json_as_i64_digits(item.get("precip"));
            forecast.push(json!({
                "date": item.get("fxDate").and_then(Value::as_str).unwrap_or(""),
                "icon": item.get("iconDay").map(json_scalar_to_string).filter(|s| !s.is_empty()).unwrap_or_else(|| "999".to_string()),
                "condition": item.get("textDay").and_then(Value::as_str).unwrap_or("未知"),
                "tempMax": tmax,
                "tempMin": tmin,
                "precipitationProbability": precip_prob,
            }));
        }

        let resolved_lat = json_as_f64(resolved_location.get("lat")).or(latitude);
        let resolved_lon = json_as_f64(resolved_location.get("lon")).or(longitude);
        let visual_context = self
            .weather_visual_context(resolved_lat, resolved_lon)
            .await;

        let mut map = Map::new();
        map.insert("source".to_string(), Value::String("qweather".to_string()));
        map.insert("icon".to_string(), Value::String(icon));
        map.insert("temperature".to_string(), json!(temperature));
        map.insert("feelsLike".to_string(), json!(feels_like));
        map.insert(
            "condition".to_string(),
            Value::String(
                now.get("text")
                    .and_then(Value::as_str)
                    .unwrap_or("未知")
                    .to_string(),
            ),
        );
        map.insert("location".to_string(), Value::String(formatted_location));
        map.insert("humidity".to_string(), json!(humidity));
        map.insert("precipitation".to_string(), json!(precipitation));
        map.insert("pressure".to_string(), json!(pressure));
        map.insert("visibility".to_string(), json!(visibility));
        map.insert("cloudCover".to_string(), json!(cloud_cover));
        map.insert("windSpeed".to_string(), json!(wind_speed));
        map.insert("windDegrees".to_string(), json!(wind_degrees));
        map.insert(
            "precipitationProbability".to_string(),
            precipitation_probability
                .map(|v| json!(v))
                .unwrap_or(Value::Null),
        );
        map.insert("weatherSummary".to_string(), Value::String(weather_summary));
        map.insert("forecast".to_string(), Value::Array(forecast));
        map.insert("windDirection".to_string(), Value::String(wind_direction));
        map.insert("windScale".to_string(), Value::String(wind_scale));
        map.insert(
            "observedAt".to_string(),
            Value::String(
                now.get("obsTime")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
            ),
        );
        map.insert(
            "updatedAt".to_string(),
            Value::String(
                weather_payload
                    .get("updateTime")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
            ),
        );
        map.insert("locationId".to_string(), Value::String(weather_location));
        map.insert(
            "locationSource".to_string(),
            Value::String(location_source.unwrap_or("").to_string()),
        );
        map.insert("resolvedLocation".to_string(), resolved_location);
        for (k, v) in visual_context {
            map.insert(k, v);
        }
        Ok(map)
    }

    pub async fn weather_status(
        &self,
        location: Option<&str>,
        force: bool,
        display_location: Option<&str>,
        location_source: Option<&str>,
        latitude: Option<f64>,
        longitude: Option<f64>,
    ) -> Result<Value, LocalApiError> {
        let env_loc = self.config.qweather_location();
        let query = location
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(env_loc.as_str())
            .to_string();
        if query.is_empty() {
            return Ok(self.default_weather_status());
        }

        let now_ms = self.clock.now_ms();
        let cached = {
            let mut guard = self
                .cache
                .lock()
                .map_err(|_| LocalApiError::Internal("Weather cache lock poisoned".to_string()))?;
            let hit = guard.get(&query).cloned();
            if !force {
                if let Some((cached_ms, _)) = hit {
                    if now_ms.saturating_sub(cached_ms) < QWEATHER_CACHE_MS {
                        guard.touch(&query);
                    }
                }
            }
            hit
        };

        if !force {
            if let Some((cached_ms, ref cached_val)) = cached {
                if now_ms.saturating_sub(cached_ms) < QWEATHER_CACHE_MS {
                    let mut out = cached_val.as_object().cloned().unwrap_or_default();
                    out.insert(
                        "availability".to_string(),
                        Value::String("fresh".to_string()),
                    );
                    out.insert("locationQuery".to_string(), Value::String(query));
                    let existing_src = out
                        .get("locationSource")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    out.insert(
                        "locationSource".to_string(),
                        Value::String(
                            location_source
                                .filter(|s| !s.is_empty())
                                .map(String::from)
                                .unwrap_or(existing_src),
                        ),
                    );
                    return Ok(Value::Object(out));
                }
            }
        }

        match self
            .build_weather_status(
                &query,
                display_location,
                location_source,
                latitude,
                longitude,
            )
            .await
        {
            Ok(mut built) => {
                built.insert(
                    "availability".to_string(),
                    Value::String("fresh".to_string()),
                );
                built.insert("locationQuery".to_string(), Value::String(query.clone()));
                built.insert("error".to_string(), Value::String(String::new()));
                let val = Value::Object(built);
                let mut guard = self.cache.lock().map_err(|_| {
                    LocalApiError::Internal("Weather cache lock poisoned".to_string())
                })?;
                guard.insert(query, (now_ms, val.clone()));
                Ok(val)
            }
            Err(err) => {
                if let Some((_, cached_val)) = cached {
                    let mut out = cached_val.as_object().cloned().unwrap_or_default();
                    out.insert(
                        "availability".to_string(),
                        Value::String("stale".to_string()),
                    );
                    out.insert("locationQuery".to_string(), Value::String(query));
                    let existing_src = out
                        .get("locationSource")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    out.insert(
                        "locationSource".to_string(),
                        Value::String(
                            location_source
                                .filter(|s| !s.is_empty())
                                .map(String::from)
                                .unwrap_or(existing_src),
                        ),
                    );
                    out.insert(
                        "error".to_string(),
                        Value::String(err.message().to_string()),
                    );
                    Ok(Value::Object(out))
                } else {
                    Err(err)
                }
            }
        }
    }

    pub async fn current_weather_status(&self, force: bool) -> Result<Value, LocalApiError> {
        let this = self.clone();
        let stored = tokio::task::spawn_blocking(move || this.read_weather_location())
            .await
            .map_err(|err| LocalApiError::Internal(format!("Weather db task panicked: {err}")))??;
        let env_loc = self.config.qweather_location();
        let query = stored
            .as_ref()
            .map(|s| s.query.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or(env_loc);
        if query.is_empty() {
            return Ok(self.default_weather_status());
        }
        let loc_source = stored.as_ref().map(|s| s.source.as_str()).unwrap_or("env");
        self.weather_status(
            Some(&query),
            force,
            stored.as_ref().and_then(|s| s.display_location.as_deref()),
            Some(loc_source),
            stored.as_ref().and_then(|s| s.latitude),
            stored.as_ref().and_then(|s| s.longitude),
        )
        .await
    }

    pub fn unavailable_weather_status(
        &self,
        error: &str,
        source: &str,
    ) -> Result<Value, LocalApiError> {
        let mut map = self
            .default_weather_status()
            .as_object()
            .cloned()
            .unwrap_or_default();
        map.insert("source".to_string(), Value::String(source.to_string()));
        map.insert(
            "availability".to_string(),
            Value::String("empty".to_string()),
        );
        map.insert("error".to_string(), Value::String(error.to_string()));

        let stored = self.read_weather_location()?;
        let env_loc = self.config.qweather_location();
        let query = stored
            .as_ref()
            .map(|s| s.query.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or(env_loc);
        if !query.is_empty() {
            let display = stored
                .as_ref()
                .and_then(|s| s.display_location.clone())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| query.clone());
            let loc_src = stored
                .as_ref()
                .map(|s| s.source.clone())
                .unwrap_or_else(|| "env".to_string());
            map.insert("locationQuery".to_string(), Value::String(query));
            map.insert("location".to_string(), Value::String(display));
            map.insert("locationSource".to_string(), Value::String(loc_src));
        }
        Ok(Value::Object(map))
    }

    pub fn begin_location_change(&self) -> Result<u64, LocalApiError> {
        Ok(self.location_version.fetch_add(1, Ordering::SeqCst) + 1)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn persist_current_weather_location(
        &self,
        version: u64,
        latitude: Option<f64>,
        longitude: Option<f64>,
        display_location: Option<&str>,
        source: &str,
        query: Option<&str>,
        location_id: Option<&str>,
        name: Option<&str>,
        adm1: Option<&str>,
    ) -> Result<(), LocalApiError> {
        if version == self.location_version.load(Ordering::SeqCst) {
            self.persist_weather_location(
                latitude,
                longitude,
                display_location,
                source,
                query,
                location_id,
                name,
                adm1,
            )?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn persist_current_weather_location_async(
        &self,
        version: u64,
        latitude: Option<f64>,
        longitude: Option<f64>,
        display_location: Option<&str>,
        source: &str,
        query: Option<&str>,
        location_id: Option<&str>,
        name: Option<&str>,
        adm1: Option<&str>,
    ) -> Result<(), LocalApiError> {
        let _gate = self.location_write_gate.lock().await;
        if version != self.location_version.load(Ordering::SeqCst) {
            return Ok(());
        }
        let this = self.clone();
        let display_location = display_location.map(ToOwned::to_owned);
        let source = source.to_string();
        let query = query.map(ToOwned::to_owned);
        let location_id = location_id.map(ToOwned::to_owned);
        let name = name.map(ToOwned::to_owned);
        let adm1 = adm1.map(ToOwned::to_owned);
        tokio::task::spawn_blocking(move || {
            if version != this.location_version.load(Ordering::SeqCst) {
                return Ok(());
            }
            this.persist_weather_location(
                latitude,
                longitude,
                display_location.as_deref(),
                &source,
                query.as_deref(),
                location_id.as_deref(),
                name.as_deref(),
                adm1.as_deref(),
            )
        })
        .await
        .map_err(|err| LocalApiError::Internal(format!("Weather db task panicked: {err}")))?
    }

    #[allow(clippy::too_many_arguments)]
    pub fn persist_weather_location(
        &self,
        latitude: Option<f64>,
        longitude: Option<f64>,
        display_location: Option<&str>,
        source: &str,
        query: Option<&str>,
        location_id: Option<&str>,
        name: Option<&str>,
        adm1: Option<&str>,
    ) -> Result<(), LocalApiError> {
        if !matches!(source, "manual" | "system" | "ip" | "env") {
            return Err(LocalApiError::BadRequest(
                "Invalid weather location source".to_string(),
            ));
        }
        let saved_query = query
            .filter(|s| !s.is_empty())
            .or_else(|| location_id.filter(|s| !s.is_empty()))
            .map(String::from)
            .or_else(|| match (latitude, longitude) {
                (Some(lat), Some(lon)) => Some(qweather_coord_query(lon, lat)),
                _ => None,
            })
            .ok_or_else(|| {
                LocalApiError::BadRequest("Weather location query is required".to_string())
            })?;

        let updated_at_ms = (self.clock.now_ms() / 1000) * 1000;
        let payload = json!({
            "source": source,
            "query": saved_query,
            "locationId": location_id,
            "name": name,
            "adm1": adm1,
            "latitude": latitude,
            "longitude": longitude,
            "displayLocation": display_location,
            "updatedAt": updated_at_ms,
        });
        self.db.upsert_status_module("weather_location", &payload)
    }

    pub fn read_weather_location(&self) -> Result<Option<StoredWeatherLocation>, LocalApiError> {
        let Some(Value::Object(payload)) = self.db.get_status_module("weather_location")? else {
            return Ok(None);
        };
        let mut query = payload
            .get("query")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let latitude = payload.get("latitude").and_then(Value::as_f64);
        let longitude = payload.get("longitude").and_then(Value::as_f64);
        if query.is_empty() {
            if let (Some(lat), Some(lon)) = (latitude, longitude) {
                query = qweather_coord_query(lon, lat);
            }
        }
        if query.is_empty() {
            return Ok(None);
        }
        let source = payload
            .get("source")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("system")
            .to_string();
        let location_id = payload
            .get("locationId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(String::from);
        let name = {
            let cleaned = clean_mail_text(
                payload.get("name").and_then(Value::as_str).unwrap_or(""),
                80,
            );
            if cleaned.is_empty() {
                None
            } else {
                Some(cleaned)
            }
        };
        let adm1 = {
            let cleaned = clean_mail_text(
                payload.get("adm1").and_then(Value::as_str).unwrap_or(""),
                80,
            );
            if cleaned.is_empty() {
                None
            } else {
                Some(cleaned)
            }
        };
        let display_location = {
            let cleaned = clean_mail_text(
                payload
                    .get("displayLocation")
                    .and_then(Value::as_str)
                    .unwrap_or(""),
                80,
            );
            if cleaned.is_empty() {
                None
            } else {
                Some(cleaned)
            }
        };
        Ok(Some(StoredWeatherLocation {
            source,
            query,
            location_id,
            name,
            adm1,
            latitude,
            longitude,
            display_location,
        }))
    }

    pub async fn refresh_weather(
        &self,
        location: Option<WeatherLocationInput>,
    ) -> Result<Value, LocalApiError> {
        let Some(loc) = location else {
            return self.current_weather_status(true).await;
        };
        if !(-90.0..=90.0).contains(&loc.latitude) || !(-180.0..=180.0).contains(&loc.longitude) {
            return Err(LocalApiError::Validation("经纬度无效".to_string()));
        }
        let query = qweather_coord_query(loc.longitude, loc.latitude);
        let location_version = self.begin_location_change()?;
        let data = self
            .weather_status(
                Some(&query),
                true,
                None,
                Some("system"),
                Some(loc.latitude),
                Some(loc.longitude),
            )
            .await?;

        let resolved = data.get("resolvedLocation").and_then(Value::as_object);
        let resolved_name = resolved.and_then(|r| r.get("name")).and_then(Value::as_str);
        let resolved_adm1 = resolved.and_then(|r| r.get("adm1")).and_then(Value::as_str);
        let display_loc = data.get("location").and_then(Value::as_str);
        let loc_id = data.get("locationId").and_then(Value::as_str);
        self.persist_current_weather_location_async(
            location_version,
            Some(loc.latitude),
            Some(loc.longitude),
            display_loc,
            "system",
            Some(&query),
            loc_id,
            resolved_name,
            resolved_adm1,
        )
        .await?;
        Ok(data)
    }

    pub async fn set_manual_weather_location(
        &self,
        location: ManualWeatherLocationInput,
    ) -> Result<Value, LocalApiError> {
        let location_id = location.location_id.trim();
        if location_id.is_empty() {
            return Err(LocalApiError::Validation("LocationID 不能为空".to_string()));
        }
        if let Some(lat) = location.latitude {
            if !(-90.0..=90.0).contains(&lat) {
                return Err(LocalApiError::Validation("经纬度无效".to_string()));
            }
        }
        if let Some(lon) = location.longitude {
            if !(-180.0..=180.0).contains(&lon) {
                return Err(LocalApiError::Validation("经纬度无效".to_string()));
            }
        }
        let parts: Vec<&str> = [
            location.name.as_deref().unwrap_or("").trim(),
            location.adm1.as_deref().unwrap_or("").trim(),
        ]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect();
        let display_location = if parts.is_empty() {
            location_id.to_string()
        } else {
            parts.join(", ")
        };

        let location_version = self.begin_location_change()?;
        let data = self
            .weather_status(
                Some(location_id),
                true,
                Some(&display_location),
                Some("manual"),
                location.latitude,
                location.longitude,
            )
            .await?;

        self.persist_current_weather_location_async(
            location_version,
            location.latitude,
            location.longitude,
            Some(&display_location),
            "manual",
            Some(location_id),
            Some(location_id),
            location.name.as_deref(),
            location.adm1.as_deref(),
        )
        .await?;
        Ok(data)
    }

    pub async fn qweather_alerts(
        &self,
        latitude: Option<f64>,
        longitude: Option<f64>,
    ) -> Result<Value, LocalApiError> {
        let (lat, lon, display_location, loc_query) = match (latitude, longitude) {
            (Some(lat), Some(lon)) => (lat, lon, String::new(), qweather_coord_query(lon, lat)),
            _ => {
                let this = self.clone();
                let stored_opt = tokio::task::spawn_blocking(move || this.read_weather_location())
                    .await
                    .map_err(|err| {
                        LocalApiError::Internal(format!("Weather db task panicked: {err}"))
                    })??;
                let Some(stored) = stored_opt else {
                    return Ok(json!({
                        "source": "qweather",
                        "availability": "unavailable",
                        "alerts": [],
                        "updatedAt": Value::Null,
                        "error": "天气预警需要先获取一次定位",
                    }));
                };
                let (Some(lat), Some(lon)) = (stored.latitude, stored.longitude) else {
                    return Ok(json!({
                        "source": "qweather",
                        "availability": "unavailable",
                        "alerts": [],
                        "updatedAt": Value::Null,
                        "error": "天气预警需要位置坐标",
                    }));
                };
                (
                    lat,
                    lon,
                    stored.display_location.unwrap_or_default(),
                    stored.query,
                )
            }
        };

        if !(-90.0..=90.0).contains(&lat) || !(-180.0..=180.0).contains(&lon) {
            return Err(LocalApiError::Upstream(
                "Invalid weather alert coordinates".to_string(),
            ));
        }

        let path = format!("/weatheralert/v1/current/{lat:.2}/{lon:.2}");
        let payload = self.qweather_jwt_request(&path, &[]).await?;
        let raw_alerts = payload
            .get("alerts")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);

        struct AlertPublishOp {
            notification_id: String,
            family_key: Option<String>,
            settle_family: bool,
            title: String,
            message: String,
            level: &'static str,
            created_at: Option<i64>,
            metadata: Map<String, Value>,
        }

        let mut normalized: Vec<Value> = Vec::new();
        let mut current_notification_ids: HashSet<String> = HashSet::new();
        let mut publish_ops: Vec<AlertPublishOp> = Vec::new();

        for alert_val in raw_alerts {
            let Some(alert) = alert_val.as_object() else {
                continue;
            };
            let alert_id = ["id", "alertId", "identifier"]
                .iter()
                .find_map(|k| {
                    alert
                        .get(*k)
                        .map(json_scalar_to_string)
                        .filter(|s| !s.is_empty())
                })
                .unwrap_or_default();
            let raw_title = alert
                .get("headline")
                .or_else(|| alert.get("title"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("天气预警");
            let title = localized_weather_alert_title(
                raw_title,
                if display_location.is_empty() {
                    None
                } else {
                    Some(display_location.as_str())
                },
            );
            let mut message = clean_mail_text(
                alert
                    .get("description")
                    .or_else(|| alert.get("text"))
                    .and_then(Value::as_str)
                    .unwrap_or(""),
                360,
            );
            let raw_severity = alert
                .get("severity")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            let raw_color = weather_raw_color_token(alert).unwrap_or_default();
            let lifecycle = weather_alert_lifecycle(alert, &title, &message);
            let family_key = weather_alert_family_key(alert);

            let mut classify_meta = Map::new();
            classify_meta.insert(
                "lifecycle".to_string(),
                Value::String(lifecycle.to_string()),
            );
            let fallback_token = if !raw_color.is_empty() {
                Some(raw_color.as_str())
            } else if !raw_severity.is_empty() {
                Some(raw_severity.as_str())
            } else {
                None
            };
            let alert_color = weather_alert_color(
                Some("qweather"),
                &title,
                &message,
                &classify_meta,
                fallback_token,
            );
            let severity = if !raw_severity.is_empty() {
                raw_severity
            } else {
                raw_color
            };
            let level = if lifecycle == "resolved" {
                "success"
            } else {
                alert_color
                    .and_then(weather_storage_level)
                    .map(|l| l.as_str())
                    .unwrap_or("warning")
            };
            if lifecycle == "resolved" && !format!("{title} {message}").contains("风险降低") {
                message = clean_mail_text(&format!("预警已解除，风险降低。{message}"), 360);
            }
            let created_at = ["issuedTime", "effectiveTime", "onset", "startTime"]
                .iter()
                .find_map(|k| {
                    alert
                        .get(*k)
                        .and_then(Value::as_str)
                        .and_then(|raw| chrono::DateTime::parse_from_rfc3339(raw).ok())
                        .map(|dt| dt.timestamp_millis())
                });
            let risk_delta = match lifecycle {
                "resolved" => "decreased",
                "upgraded" => "increased",
                _ => "active",
            };

            let mut norm_obj = Map::new();
            norm_obj.insert("id".to_string(), Value::String(alert_id.clone()));
            norm_obj.insert("title".to_string(), Value::String(title.clone()));
            norm_obj.insert("message".to_string(), Value::String(message.clone()));
            norm_obj.insert("level".to_string(), Value::String(level.to_string()));
            norm_obj.insert("severity".to_string(), Value::String(severity.clone()));
            norm_obj.insert(
                "lifecycle".to_string(),
                Value::String(lifecycle.to_string()),
            );
            norm_obj.insert(
                "riskDelta".to_string(),
                Value::String(risk_delta.to_string()),
            );
            norm_obj.insert(
                "createdAt".to_string(),
                created_at.map(|v| json!(v)).unwrap_or(Value::Null),
            );
            if let Some(ref fk) = family_key {
                norm_obj.insert("familyKey".to_string(), Value::String(fk.clone()));
            }
            if let Some(color) = alert_color {
                norm_obj.insert(
                    "alertColor".to_string(),
                    Value::String(color.as_str().to_string()),
                );
            }
            normalized.push(Value::Object(norm_obj));

            if !alert_id.is_empty() {
                let notification_id = format!("qweather:{alert_id}");
                current_notification_ids.insert(notification_id.clone());
                let mut metadata = Map::new();
                metadata.insert("severity".to_string(), Value::String(severity));
                metadata.insert(
                    "lifecycle".to_string(),
                    Value::String(lifecycle.to_string()),
                );
                metadata.insert(
                    "riskDelta".to_string(),
                    Value::String(risk_delta.to_string()),
                );
                if let Some(color) = alert_color {
                    metadata.insert(
                        "alertColor".to_string(),
                        Value::String(color.as_str().to_string()),
                    );
                }
                if let Some(ref fk) = family_key {
                    metadata.insert("familyKey".to_string(), Value::String(fk.clone()));
                }
                metadata.insert("alertId".to_string(), Value::String(alert_id));
                publish_ops.push(AlertPublishOp {
                    notification_id,
                    settle_family: family_key.is_some()
                        && matches!(lifecycle, "resolved" | "upgraded"),
                    family_key,
                    title,
                    message,
                    level,
                    created_at,
                    metadata,
                });
            }
        }

        let notifications = self.notifications.clone();
        tokio::task::spawn_blocking(move || {
            for op in publish_ops {
                if op.settle_family {
                    if let Some(ref fk) = op.family_key {
                        notifications.settle_metadata_family(
                            "qweather",
                            fk,
                            &op.notification_id,
                        )?;
                    }
                }
                notifications.publish(PublishNotification {
                    id: &op.notification_id,
                    source: "qweather",
                    title: &op.title,
                    message: &op.message,
                    level: op.level,
                    created_at: op.created_at,
                    external_url: None,
                    metadata: Some(op.metadata),
                    unread: None,
                })?;
            }
            notifications.settle_stale_source_notifications("qweather", &current_notification_ids)
        })
        .await
        .map_err(|err| {
            LocalApiError::Internal(format!("Weather alert db task panicked: {err}"))
        })??;

        let availability = if normalized.is_empty() {
            "empty"
        } else {
            "active"
        };
        let updated_at_ms = (self.clock.now_ms() / 1000) * 1000;
        Ok(json!({
            "source": "qweather",
            "alerts": normalized,
            "availability": availability,
            "locationQuery": loc_query,
            "updatedAt": updated_at_ms,
        }))
    }

    /// Route-facing alerts wrapper matching `@api.get("/api/weather/alerts")`.
    pub async fn get_weather_alerts_route(&self) -> Result<Value, LocalApiError> {
        match self.qweather_alerts(None, None).await {
            Ok(val) => Ok(val),
            Err(err) if err.message() == QWEATHER_JWT_UNCONFIGURED_ERROR => Ok(json!({
                "source": "qweather",
                "availability": "unconfigured",
                "alerts": [],
                "updatedAt": Value::Null,
                "error": "天气预警未配置 JWT 凭据，天气实况不受影响",
            })),
            Err(err) => Err(err),
        }
    }

    pub async fn qweather_alert_detail(&self, alert_id: &str) -> Result<Value, LocalApiError> {
        let safe_id = alert_id.trim();
        if safe_id.is_empty() {
            return Err(LocalApiError::BadRequest(
                "天气预警 ID 不能为空".to_string(),
            ));
        }
        let payload = self.qweather_alerts(None, None).await.map_err(|err| {
            let msg = err.message().to_string();
            if msg.contains("不存在") || msg.contains("失效") {
                LocalApiError::NotFound(msg)
            } else {
                LocalApiError::BadRequest(msg)
            }
        })?;
        if let Some(alerts) = payload.get("alerts").and_then(Value::as_array) {
            for alert in alerts {
                if alert.get("id").and_then(Value::as_str).map(str::trim) == Some(safe_id) {
                    let mut detail = alert.as_object().cloned().unwrap_or_default();
                    let body = detail
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    detail.insert("source".to_string(), Value::String("qweather".to_string()));
                    detail.insert("body".to_string(), Value::String(body));
                    return Ok(Value::Object(detail));
                }
            }
        }
        Err(LocalApiError::NotFound(
            "天气预警不存在或已失效".to_string(),
        ))
    }
}

fn decode_qweather_json_object(body: &[u8]) -> Result<Map<String, Value>, String> {
    let val: Value = serde_json::from_slice(body).map_err(|e| e.to_string())?;
    match val {
        Value::Object(map) => Ok(map),
        _ => Err("QWeather response is not an object".to_string()),
    }
}

fn json_scalar_to_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        _ => String::new(),
    }
}

fn json_as_f64(v: Option<&Value>) -> Option<f64> {
    match v? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    }
}

fn json_as_i64_trunc(v: Option<&Value>) -> Option<i64> {
    match v? {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Value::String(s) => {
            let trimmed = s.trim();
            if let Ok(i) = trimmed.parse::<i64>() {
                Some(i)
            } else {
                trimmed.parse::<f64>().ok().map(|f| f as i64)
            }
        }
        _ => None,
    }
}

fn json_as_i64_digits(v: Option<&Value>) -> Option<i64> {
    match v? {
        Value::Number(n) => n.as_u64().and_then(|u| i64::try_from(u).ok()),
        Value::String(s) => {
            let trimmed = s.trim();
            if !trimmed.is_empty() && trimmed.bytes().all(|b| b.is_ascii_digit()) {
                trimmed.parse::<i64>().ok()
            } else {
                None
            }
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::MemoryConfigProvider;
    use ed25519_dalek::{Signature, Verifier, VerifyingKey};
    use pkcs8::EncodePrivateKey;
    use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
    use tempfile::TempDir;
    use tokio::sync::Notify;
    use winplate_settings::ServiceSettings;

    struct TestClock {
        now_ms: AtomicI64,
    }

    impl TestClock {
        fn new(ms: i64) -> Self {
            Self {
                now_ms: AtomicI64::new(ms),
            }
        }

        fn set(&self, ms: i64) {
            self.now_ms.store(ms, Ordering::SeqCst);
        }
    }

    impl Clock for TestClock {
        fn now_ms(&self) -> i64 {
            self.now_ms.load(Ordering::SeqCst)
        }
    }

    type MockResponder = Box<
        dyn Fn(&str, WeatherAuthKind, &str) -> Result<WeatherHttpResponse, String> + Send + Sync,
    >;

    struct MockWeatherTransport {
        responder: MockResponder,
        calls: Mutex<Vec<(String, WeatherAuthKind, String)>>,
    }

    impl MockWeatherTransport {
        fn new<F>(f: F) -> Self
        where
            F: Fn(&str, WeatherAuthKind, &str) -> Result<WeatherHttpResponse, String>
                + Send
                + Sync
                + 'static,
        {
            Self {
                responder: Box::new(f),
                calls: Mutex::new(Vec::new()),
            }
        }

        fn take_calls(&self) -> Vec<(String, WeatherAuthKind, String)> {
            let mut guard = self.calls.lock().unwrap();
            std::mem::take(&mut *guard)
        }
    }

    impl WeatherHttpTransport for MockWeatherTransport {
        fn get<'a>(
            &'a self,
            url: &'a str,
            auth_kind: WeatherAuthKind,
            auth_token: &'a str,
            _timeout: Duration,
        ) -> BoxWeatherFuture<'a, Result<WeatherHttpResponse, String>> {
            Box::pin(async move {
                self.calls.lock().unwrap().push((
                    url.to_string(),
                    auth_kind,
                    auth_token.to_string(),
                ));
                (self.responder)(url, auth_kind, auth_token)
            })
        }
    }

    fn setup_weather_service(
        transport: Arc<dyn WeatherHttpTransport>,
        settings: ServiceSettings,
    ) -> (
        TempDir,
        WeatherService,
        Arc<TestClock>,
        Arc<MemoryConfigProvider>,
        NotificationManager,
    ) {
        let dir = TempDir::new().unwrap();
        let db = Database::new(dir.path().join("weather.db"));
        db.initialize("").unwrap();
        let clock = Arc::new(TestClock::new(1_776_000_000_000));
        let config = Arc::new(MemoryConfigProvider::new(settings));
        let notifications = NotificationManager::new(db.clone(), clock.clone());
        let service = WeatherService::new(
            db,
            config.clone(),
            clock.clone(),
            notifications.clone(),
            transport,
        );
        (dir, service, clock, config, notifications)
    }

    fn sample_qweather_responses(url: &str) -> Result<WeatherHttpResponse, String> {
        let json_val = if url.contains("/geo/v2/city/lookup") {
            json!({
                "code": "200",
                "location": [{
                    "id": "101280101",
                    "name": "广州",
                    "adm1": "广东省",
                    "adm2": "广州",
                    "country": "中国",
                    "lat": "23.13",
                    "lon": "113.26"
                }]
            })
        } else if url.contains("/v7/weather/now") {
            json!({
                "code": "200",
                "updateTime": "2026-12-10T10:00+08:00",
                "now": {
                    "temp": "23",
                    "feelsLike": "24",
                    "icon": "101",
                    "text": "多云",
                    "humidity": "65",
                    "precip": "0.0",
                    "pressure": "1015",
                    "vis": "18",
                    "cloud": "40",
                    "windSpeed": "12",
                    "wind360": "90",
                    "windDir": "东风",
                    "windScale": "3",
                    "obsTime": "2026-12-10T09:55+08:00"
                }
            })
        } else if url.contains("/v7/weather/24h") {
            json!({
                "code": "200",
                "hourly": [{"pop": "15"}]
            })
        } else if url.contains("/v7/weather/7d") {
            json!({
                "code": "200",
                "daily": [{
                    "fxDate": "2026-12-10",
                    "iconDay": "101",
                    "textDay": "多云",
                    "textNight": "晴",
                    "tempMax": "26",
                    "tempMin": "16",
                    "precip": "0"
                }]
            })
        } else {
            json!({"code": "200"})
        };
        Ok(WeatherHttpResponse {
            status: 200,
            body: serde_json::to_vec(&json_val).unwrap(),
        })
    }

    #[test]
    fn ed25519_jwt_signing_verifies_with_pkcs8_pem_and_rejects_bad_pem() {
        let signing = SigningKey::from_bytes(&[7u8; 32]);
        let pem = signing
            .to_pkcs8_pem(pkcs8::LineEnding::LF)
            .unwrap()
            .to_string()
            .replace('\n', "\\n");

        let token = sign_qweather_jwt("proj-1", "cred-1", &pem, 1_700_000_000).unwrap();
        let parts: Vec<&str> = token.split('.').collect();
        assert_eq!(parts.len(), 3);

        let header: Value =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[0]).unwrap()).unwrap();
        let claims: Value =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[1]).unwrap()).unwrap();
        assert_eq!(header["alg"], "EdDSA");
        assert_eq!(header["kid"], "cred-1");
        assert_eq!(claims["sub"], "proj-1");
        assert_eq!(claims["iat"], 1_699_999_970);
        assert_eq!(claims["exp"], 1_700_000_900);

        let sig_bytes = URL_SAFE_NO_PAD.decode(parts[2]).unwrap();
        let sig = Signature::from_slice(&sig_bytes).unwrap();
        let verifying: VerifyingKey = signing.verifying_key();
        let msg = format!("{}.{}", parts[0], parts[1]);
        assert!(verifying.verify(msg.as_bytes(), &sig).is_ok());

        let err =
            sign_qweather_jwt("proj-1", "cred-1", "not-a-valid-key", 1_700_000_000).unwrap_err();
        assert_eq!(
            err.message(),
            "QWeather 私钥格式无效，请重新粘贴完整的 Ed25519 PEM 私钥"
        );
    }

    #[test]
    fn weather_alert_family_key_collapses_x1f_like_python_whitespace() {
        let mut alert = Map::new();
        alert.insert("senderName".to_string(), json!("江夏区气象台"));
        alert.insert("typeName".to_string(), json!("Rainstorm"));
        assert_eq!(
            weather_alert_family_key(&alert).as_deref(),
            Some("江夏区气象台 rainstorm")
        );
    }

    #[test]
    fn weather_summary_matches_python_format() {
        let summary =
            build_weather_summary(23, 27, "多云", "小雨", "东风", "3", 0.0, Some(20), 65, 18);
        assert_eq!(
            summary,
            "今天白天多云，夜晚小雨，现在23°，体感27°，会更闷热一些，东风3级，出门记得带伞。"
        );
    }

    #[tokio::test]
    async fn qweather_request_counts_success_and_network_failure() {
        let should_fail = Arc::new(AtomicUsize::new(0));
        let flag = should_fail.clone();
        let transport = Arc::new(MockWeatherTransport::new(move |_url, _auth, _tok| {
            if flag.load(Ordering::SeqCst) == 0 {
                Ok(WeatherHttpResponse {
                    status: 200,
                    body: serde_json::to_vec(&json!({"code": "200", "location": []})).unwrap(),
                })
            } else {
                Err("connection refused".to_string())
            }
        }));
        let settings = ServiceSettings {
            qweather_api_key: "secret-key".to_string(),
            ..Default::default()
        };
        let (_dir, service, _clock, _config, _) = setup_weather_service(transport, settings);

        assert_eq!(service.qweather_usage().unwrap()["used"], 0);
        service
            .qweather_request("/geo/v2/city/lookup", &[("location", "101280101")])
            .await
            .unwrap();
        assert_eq!(service.qweather_usage().unwrap()["used"], 1);
        assert_eq!(service.qweather_usage().unwrap()["today"], 1);

        should_fail.store(1, Ordering::SeqCst);
        let err = service
            .qweather_request("/v7/weather/now", &[("location", "101280101")])
            .await
            .unwrap_err();
        assert!(err.message().contains("QWeather API unavailable"));
        assert_eq!(service.qweather_usage().unwrap()["used"], 2);
        assert_eq!(service.qweather_usage().unwrap()["today"], 2);
    }

    #[tokio::test]
    async fn refresh_and_status_share_saved_location_despite_env_fallback() {
        let transport = Arc::new(MockWeatherTransport::new(|url, _auth, _tok| {
            sample_qweather_responses(url)
        }));
        let settings = ServiceSettings {
            qweather_api_key: "key".to_string(),
            ..Default::default()
        };
        let (_dir, service, _clock, config, _) = setup_weather_service(transport.clone(), settings);
        config.set_qweather_location("wrong-city");
        service
            .persist_weather_location(
                Some(23.13),
                Some(113.26),
                Some("广州"),
                "manual",
                Some("101280101"),
                None,
                None,
                None,
            )
            .unwrap();

        let refreshed = service.refresh_weather(None).await.unwrap();
        let status = service.current_weather_status(false).await.unwrap();
        assert_eq!(refreshed["location"], "广州");
        assert_eq!(refreshed["locationSource"], "manual");
        assert_eq!(refreshed["locationQuery"], "101280101");
        assert_eq!(status, refreshed);

        let calls = transport.take_calls();
        assert!(!calls.is_empty());
        assert!(calls.iter().all(|(u, _, _)| !u.contains("wrong-city")));
        assert!(calls
            .iter()
            .filter(|(u, _, _)| u.contains("/v7/weather/"))
            .all(|(u, _, _)| u.contains("101280101")));
    }

    #[tokio::test]
    async fn failed_refresh_reuses_same_location_without_extending_ttl() {
        let fail = Arc::new(AtomicUsize::new(0));
        let flag = fail.clone();
        let transport = Arc::new(MockWeatherTransport::new(move |url, _auth, _tok| {
            if flag.load(Ordering::SeqCst) == 1 {
                return Err("offline".to_string());
            }
            sample_qweather_responses(url)
        }));
        let settings = ServiceSettings {
            qweather_api_key: "key".to_string(),
            ..Default::default()
        };
        let (_dir, service, clock, _config, _) = setup_weather_service(transport, settings);

        clock.set(100_000);
        let initial = service
            .weather_status(Some("A"), true, None, Some("manual"), None, None)
            .await
            .unwrap();
        assert_eq!(initial["availability"], "fresh");
        assert_eq!(initial["temperature"], 23);

        clock.set(800_000);
        fail.store(1, Ordering::SeqCst);

        let stale = service
            .weather_status(Some("A"), true, None, None, None, None)
            .await
            .unwrap();
        assert_eq!(stale["availability"], "stale");
        assert_eq!(stale["temperature"], 23);
        assert_eq!(stale["locationQuery"], "A");
        assert!(stale["error"].as_str().unwrap().contains("offline"));

        let err_b = service
            .weather_status(Some("B"), true, None, None, None, None)
            .await
            .unwrap_err();
        assert!(err_b.message().contains("offline"));

        // Verify TTL timestamp was NOT extended from 100_000.
        {
            let guard = service.cache.lock().unwrap();
            assert_eq!(guard.get("A").unwrap().0, 100_000);
            assert!(!guard.contains_key("B"));
        }

        fail.store(0, Ordering::SeqCst);
        let recovered = service
            .weather_status(Some("A"), true, None, None, None, None)
            .await
            .unwrap();
        assert_eq!(recovered["availability"], "fresh");
        assert_eq!(recovered["error"], "");
    }

    #[tokio::test]
    async fn late_backend_request_cannot_overwrite_newer_saved_city() {
        struct RaceTransport {
            started: Arc<Notify>,
            release: Arc<Notify>,
        }
        impl WeatherHttpTransport for RaceTransport {
            fn get<'a>(
                &'a self,
                url: &'a str,
                _auth_kind: WeatherAuthKind,
                _auth_token: &'a str,
                _timeout: Duration,
            ) -> BoxWeatherFuture<'a, Result<WeatherHttpResponse, String>> {
                Box::pin(async move {
                    if url.contains("2.00%2C1.00") || url.contains("2.00,1.00") {
                        self.started.notify_one();
                        self.release.notified().await;
                    }
                    sample_qweather_responses(url)
                })
            }
        }

        let started = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let transport = Arc::new(RaceTransport {
            started: started.clone(),
            release: release.clone(),
        });
        let settings = ServiceSettings {
            qweather_api_key: "key".to_string(),
            ..Default::default()
        };
        let (_dir, service, _clock, _config, _) = setup_weather_service(transport, settings);

        let svc_old = service.clone();
        let old_handle = tokio::spawn(async move {
            svc_old
                .refresh_weather(Some(WeatherLocationInput {
                    latitude: 1.0,
                    longitude: 2.0,
                }))
                .await
        });

        started.notified().await;
        service
            .set_manual_weather_location(ManualWeatherLocationInput {
                location_id: "101280101".to_string(),
                name: Some("广州".to_string()),
                adm1: Some("广东省".to_string()),
                latitude: Some(23.13),
                longitude: Some(113.26),
            })
            .await
            .unwrap();
        release.notify_one();
        old_handle.await.unwrap().unwrap();

        assert_eq!(
            service.read_weather_location().unwrap().unwrap().query,
            "101280101"
        );
    }

    #[tokio::test]
    async fn weather_alerts_lifecycle_family_and_stale_settling() {
        let signing = SigningKey::from_bytes(&[11u8; 32]);
        let pem = signing
            .to_pkcs8_pem(pkcs8::LineEnding::LF)
            .unwrap()
            .to_string();

        let phase = Arc::new(AtomicUsize::new(0));
        let phase_clone = phase.clone();
        let transport = Arc::new(MockWeatherTransport::new(move |url, _auth, _tok| {
            let p = phase_clone.load(Ordering::SeqCst);
            let body = if url.contains("/weatheralert/v1/current") {
                match p {
                    0 => json!({
                        "alerts": [{
                            "id": "alert-blue",
                            "senderName": "江夏区气象台",
                            "typeName": "雷雨大风",
                            "headline": "江夏区气象台发布雷雨大风蓝色预警",
                            "description": "阵风7级",
                            "color": { "code": "blue" },
                            "severity": "Minor",
                            "issuedTime": "2026-12-10T09:00:00+08:00"
                        }]
                    }),
                    1 => json!({
                        "alerts": [{
                            "id": "alert-yellow",
                            "senderName": "江夏区气象台",
                            "typeName": "雷雨大风",
                            "headline": "江夏区气象台升级发布雷雨大风黄色预警",
                            "description": "风力增大",
                            "status": "升级",
                            "color": { "code": "yellow" },
                            "severity": "Moderate",
                            "issuedTime": "2026-12-10T10:00:00+08:00"
                        }]
                    }),
                    _ => json!({ "alerts": [] }),
                }
            } else {
                json!({ "code": "200" })
            };
            Ok(WeatherHttpResponse {
                status: 200,
                body: serde_json::to_vec(&body).unwrap(),
            })
        }));

        let settings = ServiceSettings {
            qweather_project_id: "proj".to_string(),
            qweather_credential_id: "cred".to_string(),
            qweather_private_key: pem,
            ..Default::default()
        };
        let (_dir, service, _clock, _config, notifications) =
            setup_weather_service(transport, settings);

        // Without saved coordinates, route returns unavailable.
        let unavail = service.get_weather_alerts_route().await.unwrap();
        assert_eq!(unavail["availability"], "unavailable");

        service
            .persist_weather_location(
                Some(23.13),
                Some(113.26),
                Some("武汉, 湖北"),
                "manual",
                Some("101200101"),
                None,
                None,
                None,
            )
            .unwrap();

        let res0 = service.get_weather_alerts_route().await.unwrap();
        assert_eq!(res0["availability"], "active");
        assert_eq!(res0["alerts"][0]["alertColor"], "blue");
        assert_eq!(res0["alerts"][0]["level"], "info");

        phase.store(1, Ordering::SeqCst);
        let res1 = service.get_weather_alerts_route().await.unwrap();
        assert_eq!(res1["alerts"][0]["lifecycle"], "upgraded");
        assert_eq!(res1["alerts"][0]["alertColor"], "yellow");
        assert_eq!(res1["alerts"][0]["level"], "warning");

        // Blue alert was settled when same-family upgrade arrived.
        let summary1 = notifications.summary(50).unwrap();
        let blue = summary1
            .items
            .iter()
            .find(|n| n.id == "qweather:alert-blue")
            .unwrap();
        let yellow = summary1
            .items
            .iter()
            .find(|n| n.id == "qweather:alert-yellow")
            .unwrap();
        assert!(!blue.unread);
        assert!(yellow.unread);

        let detail = service.qweather_alert_detail("alert-yellow").await.unwrap();
        assert_eq!(detail["source"], "qweather");
        assert_eq!(detail["body"], "风力增大");

        let not_found = service.qweather_alert_detail("missing").await.unwrap_err();
        assert!(matches!(not_found, LocalApiError::NotFound(_)));

        // Empty snapshot settles stale active alert notifications.
        phase.store(2, Ordering::SeqCst);
        let res2 = service.get_weather_alerts_route().await.unwrap();
        assert_eq!(res2["availability"], "empty");
        assert_eq!(notifications.summary(50).unwrap().unread_count, 0);
    }

    #[tokio::test]
    async fn official_stats_sums_nested_metrics_and_unconfigured_alerts_returns_200_shape() {
        let signing = SigningKey::from_bytes(&[13u8; 32]);
        let pem = signing
            .to_pkcs8_pem(pkcs8::LineEnding::LF)
            .unwrap()
            .to_string();

        let transport = Arc::new(MockWeatherTransport::new(|url, _auth, _tok| {
            if url.contains("/metrics/v1/stats") {
                Ok(WeatherHttpResponse {
                    status: 200,
                    body: serde_json::to_vec(&json!({
                        "asOf": "2026-12-10T10:00:00Z",
                        "weather": {
                            "success": { "hours": [10, 5] },
                            "errors": { "hours": [2] }
                        }
                    }))
                    .unwrap(),
                })
            } else {
                Ok(WeatherHttpResponse {
                    status: 200,
                    body: b"{}".to_vec(),
                })
            }
        }));

        // First: unconfigured JWT yields 200 unconfigured alerts shape.
        let (_dir, unconf_service, _clock, config, _) =
            setup_weather_service(transport.clone(), ServiceSettings::default());
        unconf_service
            .persist_weather_location(
                Some(23.13),
                Some(113.26),
                Some("广州"),
                "manual",
                Some("101280101"),
                None,
                None,
                None,
            )
            .unwrap();
        let unconf_alerts = unconf_service.get_weather_alerts_route().await.unwrap();
        assert_eq!(unconf_alerts["availability"], "unconfigured");
        assert_eq!(
            unconf_alerts["error"],
            "天气预警未配置 JWT 凭据，天气实况不受影响"
        );

        // Configure JWT credentials dynamically.
        config.set_service_settings(ServiceSettings {
            qweather_project_id: "proj".to_string(),
            qweather_credential_id: "cred".to_string(),
            qweather_private_key: pem,
            ..Default::default()
        });
        let stats = unconf_service.qweather_official_stats().await.unwrap();
        assert_eq!(stats["total"], 17);
        assert_eq!(stats["success"], 15);
        assert_eq!(stats["errors"], 2);
        assert_eq!(stats["asOf"], "2026-12-10T10:00:00Z");
    }

    #[tokio::test]
    async fn qweather_rejects_malformed_api_host_before_attaching_credentials() {
        let transport = Arc::new(MockWeatherTransport::new(|url, _auth, _tok| {
            sample_qweather_responses(url)
        }));
        let (_dir, service, _clock, config, _) =
            setup_weather_service(transport.clone(), ServiceSettings::default());

        for bad_host in [
            "https://evil.example",
            "HTTPS://evil.example",
            "devapi.qweather.com/evil",
            "user@evil.example",
            "evil.example?token=1",
            "evil.example#frag",
            "evil example.com",
            ".evil.com",
            "evil.com.",
            "evil..com",
            "-bad.example.com",
            "bad-.example.com",
            "devapi.qweather.com:8443",
        ] {
            config.set_service_settings(ServiceSettings {
                qweather_api_key: "secret-key".to_string(),
                qweather_api_host: bad_host.to_string(),
                ..Default::default()
            });
            let err = service
                .qweather_request("/geo/v2/city/lookup", &[("location", "101280101")])
                .await
                .unwrap_err();
            assert!(
                matches!(err, LocalApiError::Validation(_)),
                "expected Validation error for {bad_host:?}"
            );
        }

        // Transport must NEVER have been invoked with credentials for rejected hosts.
        assert!(transport.take_calls().is_empty());
        assert_eq!(service.qweather_usage().unwrap()["used"], 0);

        // Valid bare hostnames succeed.
        assert_eq!(
            validate_qweather_api_host("  api.qweather.com  ").unwrap(),
            "api.qweather.com"
        );
        assert_eq!(
            validate_qweather_api_host("   ").unwrap(),
            QWEATHER_DEFAULT_API_HOST
        );
    }

    #[tokio::test]
    async fn weather_cache_is_bounded_to_64_entries_with_lru_eviction() {
        let transport = Arc::new(MockWeatherTransport::new(|url, _auth, _tok| {
            sample_qweather_responses(url)
        }));
        let settings = ServiceSettings {
            qweather_api_key: "key".to_string(),
            ..Default::default()
        };
        let (_dir, service, _clock, _config, _) = setup_weather_service(transport, settings);

        for i in 0..(QWEATHER_CACHE_MAX_ENTRIES + 10) {
            let loc = format!("10128{:04}", i);
            service
                .weather_status(Some(&loc), true, None, Some("manual"), None, None)
                .await
                .unwrap();
        }

        let guard = service.cache.lock().unwrap();
        assert_eq!(guard.len(), QWEATHER_CACHE_MAX_ENTRIES);
        assert!(!guard.contains_key("101280000"));
        assert!(guard.contains_key(&format!("10128{:04}", QWEATHER_CACHE_MAX_ENTRIES + 9)));
    }
}
