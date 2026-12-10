use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use thiserror::Error;
use url::Url;
use winplate_core::health::{
    format_iso_millis, normalize_incoming_heart_rate_samples, parse_health_date, HeartRatePoint,
    HeartRateSnapshotInput, MAX_HEART_RATE,
};

/// Current health sync payload schema version accepted by Windows and sent by iOS.
pub const HEALTH_SYNC_SCHEMA_VERSION: u32 = 2;
/// Current desktop status snapshot schema version returned to iOS.
pub const DESKTOP_STATUS_SCHEMA_VERSION: u32 = 1;
/// Default LAN port for the health-sync HTTP server.
pub const DEFAULT_HEALTH_SYNC_PORT: u16 = 8766;
/// Maximum accepted HTTP request body size (64 KiB).
pub const MAX_BODY_BYTES: usize = 64 * 1024;
/// Age after which a previously live connection transitions to `stale` (2 minutes).
pub const STALE_AFTER_MS: i64 = 2 * 60 * 1000;
/// Persisted 7-day heart-rate history filename inside WinPlate data dir.
pub const HEART_RATE_HISTORY_FILE_NAME: &str = "health-heart-rate-history.json";
/// Minimum acceptable pairing token length.
pub const MIN_HEALTH_SYNC_TOKEN_LEN: usize = 16;

const HEART_RATE_FRESH_MS: i64 = 5 * 60 * 1000;
const HEART_RATE_AGING_MS: i64 = 15 * 60 * 1000;
const ACTIVITY_FRESH_MS: i64 = 30 * 60 * 1000;
const ACTIVITY_AGING_MS: i64 = 2 * 60 * 60 * 1000;

/// Errors returned by `winplate-health-sync`.
#[derive(Debug, Error)]
pub enum HealthSyncError {
    #[error("{0}")]
    Validation(String),
    #[error("health payload is too large")]
    PayloadTooLarge,
    #[error("invalid pairing token")]
    Unauthorized,
    #[error("health sync pairing token is required: {0}")]
    InvalidToken(String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("health sync server error: {0}")]
    Server(String),
}

impl From<winplate_core::HealthError> for HealthSyncError {
    fn from(err: winplate_core::HealthError) -> Self {
        Self::Validation(err.to_string())
    }
}

/// Normalized health snapshot received from iPhone (`POST /api/health/sync`, v1/v2).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthSyncPayload {
    pub schema_version: u32,
    pub snapshot_id: Option<String>,
    pub reason: Option<String>,
    pub sender: String,
    pub sent_at: String,
    pub health_updated_at: Option<String>,
    pub permission_granted: bool,
    pub heart_rate: Option<f64>,
    pub step_count: Option<f64>,
    pub active_energy: Option<f64>,
    pub heart_rate_sample_at: Option<String>,
    pub heart_rate_samples: Vec<HeartRatePoint>,
    pub step_count_sample_at: Option<String>,
    pub active_energy_sample_at: Option<String>,
}

impl HealthSyncPayload {
    /// Parses and normalizes an incoming v1 or v2 JSON health payload.
    pub fn from_value(input: &Value) -> Result<Self, HealthSyncError> {
        normalize_health_payload(input)
    }

    /// Converts this payload into `HeartRateSnapshotInput` for `winplate_core::health::merge_heart_rate_history`.
    pub fn to_heart_rate_snapshot_input(&self) -> HeartRateSnapshotInput {
        let heart_rate_samples = if self.heart_rate_samples.is_empty() {
            None
        } else {
            serde_json::to_value(&self.heart_rate_samples).ok()
        };
        HeartRateSnapshotInput {
            heart_rate_samples,
            heart_rate: self
                .heart_rate
                .and_then(|v| serde_json::Number::from_f64(v).map(Value::Number)),
            heart_rate_sample_at: self.heart_rate_sample_at.clone().map(Value::String),
            health_updated_at: self.health_updated_at.clone().map(Value::String),
            sent_at: Some(Value::String(self.sent_at.clone())),
        }
    }
}

/// Weather alert summary included in `DesktopWeatherSnapshot`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopWeatherAlert {
    pub title: String,
    pub level: String,
    pub message: String,
}

/// Weather snapshot shared from Windows WinPlate back to iPhone.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopWeatherSnapshot {
    pub source: String,
    pub location: String,
    pub condition: String,
    pub temperature: Option<f64>,
    pub feels_like: Option<f64>,
    pub humidity: Option<i64>,
    pub icon: String,
    pub alerts: Vec<DesktopWeatherAlert>,
}

impl DesktopWeatherSnapshot {
    /// Returns `true` when this weather snapshot contains displayable location or temperature data.
    pub fn has_content(&self) -> bool {
        !self.location.trim().is_empty() || self.temperature.is_some()
    }
}

/// GitHub contribution & streak summary shared back to iPhone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopGitHubSnapshot {
    pub status: String,
    pub username: String,
    pub name: String,
    pub profile_url: String,
    pub commits_this_month: Option<i64>,
    pub streak_days: Option<i64>,
    #[serde(rename = "contributions30d")]
    pub contributions_30d: Vec<i64>,
    pub project: String,
}

impl DesktopGitHubSnapshot {
    /// Returns `true` when this GitHub snapshot has a non-empty username.
    pub fn has_content(&self) -> bool {
        !self.username.trim().is_empty()
    }
}

/// Mail unread summary shared back to iPhone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopMailSnapshot {
    pub status: String,
    pub unread_count: i64,
}

impl DesktopMailSnapshot {
    /// Returns `true` when mail status is `"live"` (case-insensitive).
    pub fn is_live(&self) -> bool {
        self.status.eq_ignore_ascii_case("live")
    }
}

/// Quota snapshot (Codex / Antigravity) shared back to iPhone.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopQuotaSnapshot {
    pub status: String,
    pub remaining_pct: Option<f64>,
    pub reset_text: String,
}

/// Account balance snapshot (DeepSeek) shared back to iPhone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopBalanceSnapshot {
    pub status: String,
    pub currency: String,
    pub balance: String,
}

/// Desktop status snapshot returned to iPhone inside `/api/health/status` and `/api/health/sync` responses.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopStatusSnapshot {
    pub schema_version: u32,
    pub sender: String,
    pub sent_at: String,
    pub weather: Option<DesktopWeatherSnapshot>,
    pub github: Option<DesktopGitHubSnapshot>,
    pub mail: Option<DesktopMailSnapshot>,
    pub codex: Option<DesktopQuotaSnapshot>,
    pub antigravity: Option<DesktopQuotaSnapshot>,
    pub deep_seek: Option<DesktopBalanceSnapshot>,
}

impl DesktopStatusSnapshot {
    /// Parses, validates, and normalizes a desktop status snapshot JSON payload.
    pub fn from_value(input: &Value) -> Result<Self, HealthSyncError> {
        normalize_desktop_status_snapshot(input)
    }
}

/// Freshness state for a single health metric.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MetricFreshnessState {
    Fresh,
    Aging,
    Stale,
    Unavailable,
}

/// Freshness classification + age in milliseconds for one health metric.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MetricFreshness {
    pub state: MetricFreshnessState,
    pub age_ms: Option<i64>,
}

/// Per-metric freshness breakdown exposed in `HealthSyncStatus`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthFreshness {
    pub heart_rate: MetricFreshness,
    pub step_count: MetricFreshness,
    pub active_energy: MetricFreshness,
}

/// Overall health-sync receiver state exposed to the UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum HealthSyncConnectionState {
    Waiting,
    Live,
    Stale,
    Error,
}

/// Complete status payload for the desktop UI (`get_health_sync_status`) and `GET /api/health/status`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthSyncStatus {
    pub schema_version: u32,
    pub state: HealthSyncConnectionState,
    pub last_received_at: Option<String>,
    pub last_snapshot_id: Option<String>,
    pub freshness: HealthFreshness,
    pub heart_rate_history: Vec<HeartRatePoint>,
    pub error: Option<String>,
    pub snapshot: Option<HealthSyncPayload>,
    pub desktop_status: Option<DesktopStatusSnapshot>,
    pub connection_urls: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pairing_token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pairing_payloads: Option<Vec<String>>,
}

/// Response body returned by `GET /health`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthCheckResponse {
    pub status: &'static str,
}

/// Response body returned by `POST /api/health/sync`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthSyncResponse {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duplicate: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ignored: Option<String>,
    pub received_at: Option<String>,
    pub desktop_status: Option<DesktopStatusSnapshot>,
}

/// Error JSON payload returned on HTTP 4xx/5xx responses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorResponse {
    pub detail: String,
}

/// Parsed endpoint + token from a pairing URI or two-line host/token string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedPairingPayload {
    pub endpoint: String,
    pub token: String,
}

fn require_object<'a>(
    input: &'a Value,
    message: &str,
) -> Result<&'a Map<String, Value>, HealthSyncError> {
    input
        .as_object()
        .ok_or_else(|| HealthSyncError::Validation(message.to_string()))
}

fn parse_schema_version(value: Option<&Value>, field_label: &str) -> Result<u32, HealthSyncError> {
    let parsed = match value {
        Some(Value::Number(n)) => n.as_u64().or_else(|| {
            n.as_f64()
                .filter(|f| f.is_finite() && *f >= 0.0 && f.fract() == 0.0)
                .map(|f| f as u64)
        }),
        Some(Value::String(s)) => s.trim().parse::<u64>().ok(),
        _ => None,
    };
    match parsed {
        Some(v) if v <= u64::from(u32::MAX) => Ok(v as u32),
        _ => Err(HealthSyncError::Validation(format!(
            "unsupported {field_label}: {}",
            value.map_or_else(|| "undefined".to_string(), Value::to_string)
        ))),
    }
}

fn optional_number(
    value: Option<&Value>,
    field_name: &str,
    minimum: f64,
    maximum: f64,
) -> Result<Option<f64>, HealthSyncError> {
    let number = match value {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::String(s)) if s.is_empty() => return Ok(None),
        Some(Value::Number(n)) => n.as_f64(),
        Some(Value::String(s)) => s.trim().parse::<f64>().ok(),
        _ => None,
    };

    match number {
        Some(n) if n.is_finite() && n >= minimum && n <= maximum => Ok(Some(n)),
        _ => Err(HealthSyncError::Validation(format!(
            "{field_name} is invalid"
        ))),
    }
}

fn optional_integer(
    value: Option<&Value>,
    field_name: &str,
    minimum: i64,
    maximum: i64,
) -> Result<Option<i64>, HealthSyncError> {
    let num = optional_number(value, field_name, minimum as f64, maximum as f64)?;
    Ok(num.map(|n| n.round() as i64))
}

fn optional_bounded_string(
    value: Option<&Value>,
    field_name: &str,
    max_utf16_len: usize,
) -> Result<Option<String>, HealthSyncError> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.is_empty() => Ok(None),
        Some(Value::String(s)) if s.encode_utf16().count() <= max_utf16_len => Ok(Some(s.clone())),
        _ => Err(HealthSyncError::Validation(format!(
            "{field_name} is invalid"
        ))),
    }
}

fn optional_status_text(
    value: Option<&Value>,
    field_name: &str,
    max_utf16_len: usize,
) -> Result<String, HealthSyncError> {
    match optional_bounded_string(value, field_name, max_utf16_len)? {
        Some(text) => Ok(text.trim().to_string()),
        None => Ok(String::new()),
    }
}

/// Validates and normalizes an incoming v1 or v2 health payload.
pub fn normalize_health_payload(input: &Value) -> Result<HealthSyncPayload, HealthSyncError> {
    let obj = require_object(input, "health payload must be an object")?;

    let schema_version = parse_schema_version(obj.get("schemaVersion"), "health schema version")?;
    if schema_version != 1 && schema_version != HEALTH_SYNC_SCHEMA_VERSION {
        return Err(HealthSyncError::Validation(format!(
            "unsupported health schema version: {schema_version}"
        )));
    }

    let sender = match obj.get("sender") {
        Some(Value::String(s)) if !s.trim().is_empty() && s.encode_utf16().count() <= 256 => {
            s.trim().to_string()
        }
        _ => return Err(HealthSyncError::Validation("sender is invalid".to_string())),
    };

    let permission_granted = match obj.get("permissionGranted") {
        Some(Value::Bool(b)) => *b,
        _ => {
            return Err(HealthSyncError::Validation(
                "permissionGranted is invalid".to_string(),
            ))
        }
    };

    let sent_at = parse_health_date(obj.get("sentAt"), "sentAt", true)?
        .ok_or_else(|| HealthSyncError::Validation("sentAt is required".to_string()))?;

    Ok(HealthSyncPayload {
        schema_version,
        snapshot_id: optional_bounded_string(obj.get("snapshotId"), "snapshotId", 100)?,
        reason: optional_bounded_string(obj.get("reason"), "reason", 64)?,
        sender,
        sent_at,
        health_updated_at: parse_health_date(obj.get("healthUpdatedAt"), "healthUpdatedAt", false)?,
        permission_granted,
        heart_rate: optional_number(obj.get("heartRate"), "heartRate", 0.0, MAX_HEART_RATE)?,
        step_count: optional_number(obj.get("stepCount"), "stepCount", 0.0, f64::INFINITY)?,
        active_energy: optional_number(
            obj.get("activeEnergy"),
            "activeEnergy",
            0.0,
            f64::INFINITY,
        )?,
        heart_rate_sample_at: parse_health_date(
            obj.get("heartRateSampleAt"),
            "heartRateSampleAt",
            false,
        )?,
        heart_rate_samples: normalize_incoming_heart_rate_samples(obj.get("heartRateSamples"))?,
        step_count_sample_at: parse_health_date(
            obj.get("stepCountSampleAt"),
            "stepCountSampleAt",
            false,
        )?,
        active_energy_sample_at: parse_health_date(
            obj.get("activeEnergySampleAt"),
            "activeEnergySampleAt",
            false,
        )?,
    })
}

fn normalize_desktop_weather_alerts(
    alerts: Option<&Value>,
) -> Result<Vec<DesktopWeatherAlert>, HealthSyncError> {
    let arr = match alerts {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::String(s)) if s.is_empty() => return Ok(Vec::new()),
        Some(Value::Array(items)) => items,
        _ => {
            return Err(HealthSyncError::Validation(
                "weather.alerts is invalid".to_string(),
            ))
        }
    };

    arr.iter()
        .take(3)
        .enumerate()
        .map(|(index, item)| {
            let obj = item.as_object().ok_or_else(|| {
                HealthSyncError::Validation(format!("weather.alerts[{index}] is invalid"))
            })?;
            let title = optional_status_text(
                obj.get("title"),
                &format!("weather.alerts[{index}].title"),
                80,
            )?;
            let level = optional_status_text(
                obj.get("level"),
                &format!("weather.alerts[{index}].level"),
                32,
            )?;
            let message = optional_status_text(
                obj.get("message"),
                &format!("weather.alerts[{index}].message"),
                120,
            )?;
            Ok(DesktopWeatherAlert {
                title: if title.is_empty() {
                    "天气预警".to_string()
                } else {
                    title
                },
                level: if level.is_empty() {
                    "warning".to_string()
                } else {
                    level
                },
                message,
            })
        })
        .collect()
}

fn normalize_desktop_weather(
    input: Option<&Value>,
) -> Result<Option<DesktopWeatherSnapshot>, HealthSyncError> {
    let Some(obj) = input.and_then(Value::as_object) else {
        return Ok(None);
    };
    Ok(Some(DesktopWeatherSnapshot {
        source: optional_status_text(obj.get("source"), "weather.source", 256)?,
        location: optional_status_text(obj.get("location"), "weather.location", 256)?,
        condition: optional_status_text(obj.get("condition"), "weather.condition", 256)?,
        temperature: optional_number(obj.get("temperature"), "weather.temperature", -100.0, 100.0)?,
        feels_like: optional_number(obj.get("feelsLike"), "weather.feelsLike", -100.0, 100.0)?,
        humidity: optional_integer(obj.get("humidity"), "weather.humidity", 0, 100)?,
        icon: optional_status_text(obj.get("icon"), "weather.icon", 32)?,
        alerts: normalize_desktop_weather_alerts(obj.get("alerts"))?,
    }))
}

fn normalize_desktop_github(
    input: Option<&Value>,
) -> Result<Option<DesktopGitHubSnapshot>, HealthSyncError> {
    let obj = match input {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::String(s)) if s.is_empty() => return Ok(None),
        Some(Value::Object(obj)) => obj,
        _ => return Err(HealthSyncError::Validation("github is invalid".to_string())),
    };

    let contributions_30d = match obj.get("contributions30d") {
        Some(Value::Array(items)) => {
            let start = items.len().saturating_sub(30);
            let mut out = Vec::with_capacity(items.len() - start);
            for (index, item) in items[start..].iter().enumerate() {
                let count = optional_integer(
                    Some(item),
                    &format!("github.contributions30d[{index}]"),
                    0,
                    10_000,
                )?
                .unwrap_or(0);
                out.push(count);
            }
            out
        }
        _ => Vec::new(),
    };

    Ok(Some(DesktopGitHubSnapshot {
        status: optional_status_text(obj.get("status"), "github.status", 64)?,
        username: optional_status_text(obj.get("username"), "github.username", 64)?,
        name: optional_status_text(obj.get("name"), "github.name", 80)?,
        profile_url: optional_status_text(obj.get("profileUrl"), "github.profileUrl", 256)?,
        commits_this_month: optional_integer(
            obj.get("commitsThisMonth"),
            "github.commitsThisMonth",
            0,
            100_000,
        )?,
        streak_days: optional_integer(obj.get("streakDays"), "github.streakDays", 0, 10_000)?,
        contributions_30d,
        project: optional_status_text(obj.get("project"), "github.project", 80)?,
    }))
}

fn normalize_desktop_mail(
    input: Option<&Value>,
) -> Result<Option<DesktopMailSnapshot>, HealthSyncError> {
    let obj = match input {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::String(s)) if s.is_empty() => return Ok(None),
        Some(Value::Object(obj)) => obj,
        _ => return Err(HealthSyncError::Validation("mail is invalid".to_string())),
    };

    let status = optional_status_text(obj.get("status"), "mail.status", 64)?;
    let unread_count = optional_integer(obj.get("unreadCount"), "mail.unreadCount", 0, 9_999)?
        .unwrap_or(0)
        .max(0);

    Ok(Some(DesktopMailSnapshot {
        status: if status.is_empty() {
            "unavailable".to_string()
        } else {
            status
        },
        unread_count,
    }))
}

fn normalize_desktop_quota(
    input: Option<&Value>,
    field_name: &str,
) -> Result<Option<DesktopQuotaSnapshot>, HealthSyncError> {
    let Some(obj) = input.and_then(Value::as_object) else {
        return Ok(None);
    };
    Ok(Some(DesktopQuotaSnapshot {
        status: optional_status_text(obj.get("status"), &format!("{field_name}.status"), 256)?,
        remaining_pct: optional_number(
            obj.get("remainingPct"),
            &format!("{field_name}.remainingPct"),
            0.0,
            100.0,
        )?,
        reset_text: optional_status_text(
            obj.get("resetText"),
            &format!("{field_name}.resetText"),
            128,
        )?,
    }))
}

fn normalize_desktop_balance(
    input: Option<&Value>,
) -> Result<Option<DesktopBalanceSnapshot>, HealthSyncError> {
    let Some(obj) = input.and_then(Value::as_object) else {
        return Ok(None);
    };
    Ok(Some(DesktopBalanceSnapshot {
        status: optional_status_text(obj.get("status"), "deepSeek.status", 256)?,
        currency: optional_status_text(obj.get("currency"), "deepSeek.currency", 16)?,
        balance: optional_status_text(obj.get("balance"), "deepSeek.balance", 64)?,
    }))
}

/// Validates and normalizes a desktop status snapshot payload (`schemaVersion == 1`).
pub fn normalize_desktop_status_snapshot(
    input: &Value,
) -> Result<DesktopStatusSnapshot, HealthSyncError> {
    let obj = require_object(input, "desktop status must be an object")?;
    let schema_version =
        parse_schema_version(obj.get("schemaVersion"), "desktop status schema version")?;
    if schema_version != DESKTOP_STATUS_SCHEMA_VERSION {
        return Err(HealthSyncError::Validation(format!(
            "unsupported desktop status schema version: {schema_version}"
        )));
    }

    let sender = optional_status_text(obj.get("sender"), "sender", 256)?;
    let sent_at = parse_health_date(obj.get("sentAt"), "sentAt", true)?
        .ok_or_else(|| HealthSyncError::Validation("sentAt is required".to_string()))?;

    let antigravity_val = obj
        .get("antigravity")
        .filter(|v| !v.is_null())
        .or_else(|| obj.get("superGrok"));

    Ok(DesktopStatusSnapshot {
        schema_version,
        sender,
        sent_at,
        weather: normalize_desktop_weather(obj.get("weather"))?,
        github: normalize_desktop_github(obj.get("github"))?,
        mail: normalize_desktop_mail(obj.get("mail"))?,
        codex: normalize_desktop_quota(obj.get("codex"), "codex")?,
        antigravity: normalize_desktop_quota(antigravity_val, "antigravity")?,
        deep_seek: normalize_desktop_balance(obj.get("deepSeek"))?,
    })
}

fn prefer_desktop_mail(
    incoming: Option<DesktopMailSnapshot>,
    existing: Option<DesktopMailSnapshot>,
) -> Option<DesktopMailSnapshot> {
    match (incoming, existing) {
        (None, existing) => existing,
        (incoming, None) => incoming,
        (Some(inc), Some(ext)) => {
            if inc.is_live() {
                Some(inc)
            } else if ext.is_live() {
                Some(ext)
            } else {
                Some(inc)
            }
        }
    }
}

/// Merges a newly published desktop status snapshot onto an existing snapshot, preserving valid cached sections.
pub fn merge_desktop_status_snapshot(
    incoming: Option<DesktopStatusSnapshot>,
    existing: Option<DesktopStatusSnapshot>,
) -> Option<DesktopStatusSnapshot> {
    match (incoming, existing) {
        (None, existing) => existing,
        (incoming, None) => incoming,
        (Some(inc), Some(ext)) => Some(DesktopStatusSnapshot {
            schema_version: inc.schema_version,
            sender: if inc.sender.is_empty() {
                ext.sender
            } else {
                inc.sender
            },
            sent_at: if inc.sent_at.is_empty() {
                ext.sent_at
            } else {
                inc.sent_at
            },
            weather: if inc
                .weather
                .as_ref()
                .is_some_and(DesktopWeatherSnapshot::has_content)
            {
                inc.weather
            } else {
                ext.weather
            },
            github: if inc
                .github
                .as_ref()
                .is_some_and(DesktopGitHubSnapshot::has_content)
            {
                inc.github
            } else {
                ext.github
            },
            mail: prefer_desktop_mail(inc.mail, ext.mail),
            codex: inc.codex.or(ext.codex),
            antigravity: inc.antigravity.or(ext.antigravity),
            deep_seek: inc.deep_seek.or(ext.deep_seek),
        }),
    }
}

/// Computes metric freshness from an ISO-8601 sample timestamp string.
pub fn metric_freshness(
    sample_at: Option<&str>,
    now_ms: i64,
    fresh_ms: i64,
    aging_ms: i64,
) -> MetricFreshness {
    let Some(sample_at) = sample_at.filter(|s| !s.trim().is_empty()) else {
        return MetricFreshness {
            state: MetricFreshnessState::Unavailable,
            age_ms: None,
        };
    };
    let Ok(dt) = chrono::DateTime::parse_from_rfc3339(sample_at.trim()) else {
        return MetricFreshness {
            state: MetricFreshnessState::Unavailable,
            age_ms: None,
        };
    };
    let age_ms = (now_ms - dt.timestamp_millis()).max(0);
    let state = if age_ms <= fresh_ms {
        MetricFreshnessState::Fresh
    } else if age_ms <= aging_ms {
        MetricFreshnessState::Aging
    } else {
        MetricFreshnessState::Stale
    };
    MetricFreshness {
        state,
        age_ms: Some(age_ms),
    }
}

/// Computes per-metric freshness for an optional health snapshot.
pub fn build_metric_freshness(
    snapshot: Option<&HealthSyncPayload>,
    now_ms: i64,
) -> HealthFreshness {
    HealthFreshness {
        heart_rate: metric_freshness(
            snapshot.and_then(|s| s.heart_rate_sample_at.as_deref()),
            now_ms,
            HEART_RATE_FRESH_MS,
            HEART_RATE_AGING_MS,
        ),
        step_count: metric_freshness(
            snapshot.and_then(|s| s.step_count_sample_at.as_deref()),
            now_ms,
            ACTIVITY_FRESH_MS,
            ACTIVITY_AGING_MS,
        ),
        active_energy: metric_freshness(
            snapshot.and_then(|s| s.active_energy_sample_at.as_deref()),
            now_ms,
            ACTIVITY_FRESH_MS,
            ACTIVITY_AGING_MS,
        ),
    }
}

/// Builds a `winplate://<host>:<port>#<token>` pairing URI from host, port, and pairing token.
pub fn build_pairing_uri(host: &str, port: u16, token: &str) -> Result<String, HealthSyncError> {
    let trimmed_host = host.trim();
    if trimmed_host.is_empty() || token.is_empty() || port == 0 {
        return Err(HealthSyncError::Validation(
            "health pairing payload requires a host, port, and token".to_string(),
        ));
    }
    let formatted_host = if trimmed_host.contains(':') && !trimmed_host.starts_with('[') {
        format!("[{trimmed_host}]")
    } else {
        trimmed_host.to_string()
    };
    Ok(format!("winplate://{formatted_host}:{port}#{token}"))
}

/// Builds a `winplate://<host>:<port>#<token>` pairing URI from a sync endpoint URL and token.
pub fn build_health_pairing_payload(url: &str, token: &str) -> Result<String, HealthSyncError> {
    if url.is_empty() || token.is_empty() {
        return Err(HealthSyncError::Validation(
            "health pairing payload requires a url and token".to_string(),
        ));
    }
    let parsed = Url::parse(url).map_err(|_| {
        HealthSyncError::Validation("health pairing payload requires a valid url".to_string())
    })?;
    let host = parsed.host_str().ok_or_else(|| {
        HealthSyncError::Validation("health pairing payload requires a url host".to_string())
    })?;
    let port = parsed.port().unwrap_or(DEFAULT_HEALTH_SYNC_PORT);
    build_pairing_uri(host, port, token)
}

/// Parses a copied Windows pairing URI (`winplate://...#<token>`, `http://...?token=...`, or 2-line host+token).
pub fn parse_health_pairing_payload(value: &str) -> Option<ParsedPairingPayload> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }

    let lines: Vec<&str> = trimmed
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    if lines.len() >= 2 {
        if let Some(first) = parse_single_pairing_value(lines[0]) {
            return Some(ParsedPairingPayload {
                endpoint: first.endpoint,
                token: if first.token.is_empty() {
                    lines[1].to_string()
                } else {
                    first.token
                },
            });
        }
    }

    parse_single_pairing_value(trimmed)
}

fn parse_single_pairing_value(value: &str) -> Option<ParsedPairingPayload> {
    let candidate = if value.contains("://") {
        value.to_string()
    } else {
        format!("http://{value}")
    };
    let parsed = Url::parse(&candidate).ok()?;
    let scheme = parsed.scheme().to_ascii_lowercase();
    if !matches!(scheme.as_str(), "http" | "https" | "winplate") {
        return None;
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    let host = parsed.host_str()?.trim();
    if host.is_empty() {
        return None;
    }
    let port = parsed.port().unwrap_or(if scheme == "https" {
        443
    } else {
        DEFAULT_HEALTH_SYNC_PORT
    });

    let token = parsed
        .fragment()
        .filter(|frag| !frag.is_empty())
        .map(percent_decode_lossy)
        .or_else(|| {
            parsed
                .query_pairs()
                .find(|(k, _)| k == "token")
                .map(|(_, v)| v.into_owned())
        })
        .unwrap_or_default();

    let output_scheme = if scheme == "https" { "https" } else { "http" };
    Some(ParsedPairingPayload {
        endpoint: format!("{output_scheme}://{host}:{port}/api/health/sync"),
        token,
    })
}

fn percent_decode_lossy(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Formats epoch milliseconds using `winplate_core::health::format_iso_millis`.
pub(crate) fn format_timestamp_ms(timestamp_ms: i64) -> Option<String> {
    format_iso_millis(timestamp_ms)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const TOKEN: &str = "test-health-sync-token-123456";

    #[test]
    fn normalizes_v1_swift_reference_date_payload() {
        let swift_seconds = (1_786_000_000_000.0 / 1000.0) - 978_307_200.0;
        let payload = normalize_health_payload(&json!({
            "schemaVersion": 1,
            "sender": " iPhone 16 Pro ",
            "sentAt": swift_seconds,
            "healthUpdatedAt": "2026-08-08T00:00:00.000Z",
            "permissionGranted": true,
            "heartRate": 76,
            "stepCount": 4321,
            "activeEnergy": 245.5
        }))
        .unwrap();

        assert_eq!(payload.schema_version, 1);
        assert_eq!(payload.sender, "iPhone 16 Pro");
        assert_eq!(payload.heart_rate, Some(76.0));
        assert_eq!(payload.step_count, Some(4321.0));
        assert_eq!(payload.active_energy, Some(245.5));
        assert!(payload.sent_at.ends_with('Z'));
    }

    #[test]
    fn normalizes_v2_payload_snapshot_id_and_samples() {
        let payload = normalize_health_payload(&json!({
            "schemaVersion": 2,
            "snapshotId": "snapshot-123",
            "reason": "healthKitObserver",
            "sender": "iPhone",
            "sentAt": "2026-08-08T00:00:00.000Z",
            "healthUpdatedAt": "2026-08-08T00:00:00.000Z",
            "permissionGranted": true,
            "heartRate": 81,
            "heartRateSampleAt": "2026-08-07T23:55:00.000Z",
            "heartRateSamples": [
                { "sampleAt": "2026-08-07T22:00:00.000Z", "heartRate": 72 },
                { "sampleAt": "2026-08-07T23:00:00.000Z", "bpm": 80 },
                { "sampleAt": "2026-08-07T23:50:00.000Z", "heartRate": 90 }
            ],
            "stepCount": 1200,
            "stepCountSampleAt": "2026-08-08T00:00:00.000Z",
            "activeEnergy": 125,
            "activeEnergySampleAt": "2026-08-08T00:00:00.000Z"
        }))
        .unwrap();

        assert_eq!(payload.schema_version, 2);
        assert_eq!(payload.snapshot_id.as_deref(), Some("snapshot-123"));
        assert_eq!(payload.reason.as_deref(), Some("healthKitObserver"));
        assert_eq!(payload.heart_rate_samples.len(), 3);
        assert_eq!(
            payload.heart_rate_sample_at.as_deref(),
            Some("2026-08-07T23:55:00.000Z")
        );
    }

    #[test]
    fn rejects_invalid_health_payloads() {
        assert!(normalize_health_payload(&json!([])).is_err());
        assert!(normalize_health_payload(&json!({
            "schemaVersion": 99,
            "sender": "iPhone",
            "sentAt": "2026-08-08T00:00:00.000Z",
            "permissionGranted": true
        }))
        .is_err());
        assert!(normalize_health_payload(&json!({
            "schemaVersion": 2,
            "sender": "   ",
            "sentAt": "2026-08-08T00:00:00.000Z",
            "permissionGranted": true
        }))
        .is_err());
        assert!(normalize_health_payload(&json!({
            "schemaVersion": 2,
            "sender": "iPhone",
            "sentAt": "2026-08-08T00:00:00.000Z",
            "permissionGranted": "yes"
        }))
        .is_err());
        assert!(normalize_health_payload(&json!({
            "schemaVersion": 2,
            "sender": "iPhone",
            "sentAt": "2026-08-08T00:00:00.000Z",
            "permissionGranted": true,
            "heartRate": 301
        }))
        .is_err());
        assert!(normalize_health_payload(&json!({
            "schemaVersion": 2,
            "sender": "iPhone",
            "sentAt": "2026-08-08T00:00:00.000Z",
            "permissionGranted": true,
            "heartRateSamples": "not-an-array"
        }))
        .is_err());
    }

    #[test]
    fn normalizes_and_merges_desktop_status_snapshots_preserving_cached_sections() {
        let full = normalize_desktop_status_snapshot(&json!({
            "schemaVersion": 1,
            "sender": "Windows WinPlate",
            "sentAt": "2026-08-08T00:00:00.000Z",
            "weather": {
                "source": "qweather",
                "location": "上海",
                "condition": "晴",
                "temperature": 28,
                "feelsLike": 30,
                "humidity": 65,
                "icon": "100",
                "alerts": [
                    { "title": "暴雨橙色预警", "level": "warning", "message": "今天下午到夜里有强降雨" }
                ]
            },
            "github": {
                "status": "Live",
                "username": "kibuouo",
                "name": "Will",
                "profileUrl": "https://github.com/kibuouo",
                "commitsThisMonth": 42,
                "streakDays": 8,
                "contributions30d": [0, 1, 3],
                "project": "winPlate"
            },
            "mail": { "status": "live", "unreadCount": 4 },
            "codex": { "status": "Normal", "remainingPct": 84, "resetText": "6d 20h" },
            "antigravity": { "status": "Unavailable", "remainingPct": null, "resetText": null },
            "deepSeek": { "status": "Normal", "currency": "CNY", "balance": "12.34" }
        }))
        .unwrap();

        let serialized = serde_json::to_value(&full).unwrap();
        assert_eq!(serialized["weather"]["humidity"], 65);
        assert_eq!(serialized["github"]["commitsThisMonth"], 42);
        assert_eq!(serialized["github"]["contributions30d"], json!([0, 1, 3]));
        assert_eq!(serialized["mail"]["unreadCount"], 4);
        assert_eq!(serialized["deepSeek"]["balance"], "12.34");
        assert!(serialized.get("apiKey").is_none());

        let legacy = normalize_desktop_status_snapshot(&json!({
            "schemaVersion": 1,
            "sender": "Windows WinPlate",
            "sentAt": "2026-08-08T00:00:00.000Z",
            "superGrok": { "status": "Normal", "remainingPct": 77, "resetText": "2h" }
        }))
        .unwrap();
        assert!(legacy.weather.is_none());
        assert!(legacy.github.is_none());
        assert!(legacy.mail.is_none());
        assert_eq!(legacy.antigravity.unwrap().remaining_pct, Some(77.0));

        let incomplete = normalize_desktop_status_snapshot(&json!({
            "schemaVersion": 1,
            "sender": "Windows WinPlate",
            "sentAt": "2026-08-08T01:00:00.000Z",
            "weather": full.weather,
            "github": { "status": "Unavailable", "username": "", "name": "", "profileUrl": "", "contributions30d": [] },
            "mail": { "status": "unavailable", "unreadCount": 0 },
            "codex": { "status": "Normal", "remainingPct": 80, "resetText": "6d 19h" },
            "antigravity": { "status": "Normal", "remainingPct": 94, "resetText": "5d 3h" },
            "deepSeek": full.deep_seek
        }))
        .unwrap();

        let merged = merge_desktop_status_snapshot(Some(incomplete), Some(full)).unwrap();
        assert_eq!(merged.github.as_ref().unwrap().username, "kibuouo");
        assert_eq!(merged.github.as_ref().unwrap().commits_this_month, Some(42));
        assert_eq!(merged.mail.as_ref().unwrap().status, "live");
        assert_eq!(merged.mail.as_ref().unwrap().unread_count, 4);
        assert_eq!(merged.codex.as_ref().unwrap().remaining_pct, Some(80.0));
        assert_eq!(
            merged.antigravity.as_ref().unwrap().remaining_pct,
            Some(94.0)
        );
    }

    #[test]
    fn builds_and_parses_pairing_uris() {
        let payload =
            build_health_pairing_payload("http://192.168.1.20:8766/api/health/sync", TOKEN)
                .unwrap();
        assert_eq!(payload, format!("winplate://192.168.1.20:8766#{TOKEN}"));
        assert_eq!(
            build_pairing_uri("192.168.1.20", 8766, TOKEN).unwrap(),
            payload
        );

        assert_eq!(
            parse_health_pairing_payload(&payload),
            Some(ParsedPairingPayload {
                endpoint: "http://192.168.1.20:8766/api/health/sync".to_string(),
                token: TOKEN.to_string(),
            })
        );
        assert_eq!(
            parse_health_pairing_payload(
                "http://192.168.1.20:8766/api/health/sync?token=legacy-token"
            ),
            Some(ParsedPairingPayload {
                endpoint: "http://192.168.1.20:8766/api/health/sync".to_string(),
                token: "legacy-token".to_string(),
            })
        );
        assert_eq!(
            parse_health_pairing_payload("192.168.1.20:8766\nsecond-line-token"),
            Some(ParsedPairingPayload {
                endpoint: "http://192.168.1.20:8766/api/health/sync".to_string(),
                token: "second-line-token".to_string(),
            })
        );
    }

    #[test]
    fn computes_metric_freshness_tiers() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-08-08T01:00:00.000Z")
            .unwrap()
            .timestamp_millis();
        let payload = normalize_health_payload(&json!({
            "schemaVersion": 2,
            "sender": "iPhone",
            "sentAt": "2026-08-08T01:00:00.000Z",
            "permissionGranted": true,
            "heartRateSampleAt": "2026-08-08T00:57:00.000Z",
            "stepCountSampleAt": "2026-08-08T00:15:00.000Z",
            "activeEnergySampleAt": "2026-08-07T20:00:00.000Z"
        }))
        .unwrap();

        let freshness = build_metric_freshness(Some(&payload), now);
        assert_eq!(freshness.heart_rate.state, MetricFreshnessState::Fresh);
        assert_eq!(freshness.step_count.state, MetricFreshnessState::Aging);
        assert_eq!(freshness.active_energy.state, MetricFreshnessState::Stale);

        let empty = build_metric_freshness(None, now);
        assert_eq!(empty.heart_rate.state, MetricFreshnessState::Unavailable);
        assert_eq!(empty.heart_rate.age_ms, None);
    }
}
