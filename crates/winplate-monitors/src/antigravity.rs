use std::collections::HashMap;
use std::fs::{self, File};
use std::future::Future;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, UNIX_EPOCH};

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::AsyncReadExt;
use winplate_core::usage::{UsageSummary, UsageWindow, UsageWindows};

use crate::aggregator::{
    aggregate_token_usage, earliest_day_cutoff_ms, unavailable_token_usage, TokenUsageEntry,
    TokenUsageSummary,
};
use crate::common::{
    build_cli_command, env_value, find_executable_on_path, format_reset_clock,
    format_reset_timestamp, now_millis, parse_iso_ms, user_home_dir, SingleFlight,
};

pub const READ_TIMEOUT: Duration = Duration::from_secs(12);
pub const SUCCESS_CACHE_TTL: Duration = Duration::from_secs(5 * 60);
pub const FAILURE_CACHE_TTL: Duration = Duration::from_secs(60);
pub const TOKEN_READ_BUDGET: Duration = Duration::from_secs(4);
pub const MAX_FILES: usize = 48;
pub const TOKEN_CACHE_TTL: Duration = Duration::from_secs(60);
pub const HISTORY_HORIZON_DAYS: u32 = 30;

const MAX_OUTPUT_BYTES: usize = 512 * 1024;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AntigravityWindow {
    pub remaining_pct: f64,
    pub used_pct: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reset_text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reset_clock: Option<String>,
    pub reset_at: Option<i64>,
}

impl From<&AntigravityWindow> for UsageWindow {
    fn from(w: &AntigravityWindow) -> Self {
        UsageWindow {
            remaining_pct: Some(w.remaining_pct),
            used_pct: Some(w.used_pct),
            reset_text: w.reset_text.clone(),
            reset_clock: w.reset_clock.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AntigravityWindows {
    pub five_hour: Option<AntigravityWindow>,
    pub seven_day: Option<AntigravityWindow>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AntigravityGroup {
    pub name: String,
    pub weekly: Option<AntigravityWindow>,
    pub five_hour: Option<AntigravityWindow>,
    pub weekly_disabled: bool,
    pub five_hour_disabled: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThirdPartyQuota {
    pub name: String,
    pub weekly: Option<AntigravityWindow>,
    pub five_hour: Option<AntigravityWindow>,
}

/// Full Antigravity quota snapshot compatible with both `antigravityUsage.js` / `app.js` and `usage.v1`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AntigravityUsage {
    pub schema_version: u32,
    pub source: String,
    pub remaining_pct: Option<f64>,
    pub used_pct: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reset_text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reset_clock: Option<String>,
    pub reset_at: Option<i64>,
    pub windows: AntigravityWindows,
    pub groups: Vec<AntigravityGroup>,
    pub third_party_quota: Option<ThirdPartyQuota>,
    pub updated_at: i64,
    pub status: String,
    pub raw: String,
}

impl AntigravityUsage {
    /// Converts into strict `usage.v1.schema.json` [`UsageSummary`].
    pub fn to_usage_summary(&self) -> UsageSummary {
        UsageSummary {
            schema_version: 1,
            source: self.source.clone(),
            status: self.status.clone(),
            configured: None,
            available: None,
            remaining_pct: self.remaining_pct,
            used_pct: self.used_pct,
            reset_text: self.reset_text.clone(),
            reset_clock: self.reset_clock.clone(),
            updated_at: Some(self.updated_at),
            raw: Some(self.raw.clone()),
            windows: Some(UsageWindows {
                five_hour: self.windows.five_hour.as_ref().map(UsageWindow::from),
                seven_day: self.windows.seven_day.as_ref().map(UsageWindow::from),
            }),
            token_usage: None,
            balances: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AntigravityLaunch {
    pub command: PathBuf,
    pub args: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct AntigravityLaunchEnv {
    pub is_windows: bool,
    pub home_dir: Option<PathBuf>,
    pub local_app_data: Option<PathBuf>,
    pub environment: Vec<(String, String)>,
}

impl AntigravityLaunchEnv {
    pub fn from_process() -> Self {
        let environment: Vec<(String, String)> = std::env::vars().collect();
        let local_app_data = env_value(&environment, "LOCALAPPDATA")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        Self {
            is_windows: cfg!(windows),
            home_dir: user_home_dir(),
            local_app_data,
            environment,
        }
    }
}

fn is_regular_file(path: &Path) -> bool {
    fs::metadata(path).map(|m| m.is_file()).unwrap_or(false)
}

/// Computes candidate installation paths for the `agy` CLI binary.
pub fn resolve_antigravity_binary_candidates(cfg: &AntigravityLaunchEnv) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(configured) = env_value(&cfg.environment, "AGY_CLI_PATH")
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        candidates.push(PathBuf::from(configured));
    }

    if cfg.is_windows {
        if let Some(local_app_data) = cfg.local_app_data.as_deref() {
            if !local_app_data.as_os_str().is_empty() {
                candidates.push(local_app_data.join("agy").join("bin").join("agy.exe"));
            }
        }
        if let Some(home) = cfg.home_dir.as_deref() {
            if !home.as_os_str().is_empty() {
                candidates.push(
                    home.join("AppData")
                        .join("Local")
                        .join("agy")
                        .join("bin")
                        .join("agy.exe"),
                );
                candidates.push(home.join(".local").join("bin").join("agy.exe"));
            }
        }
    } else {
        if let Some(home) = cfg.home_dir.as_deref() {
            if !home.as_os_str().is_empty() {
                candidates.push(home.join(".local").join("bin").join("agy"));
            }
        }
        candidates.push(PathBuf::from("/opt/homebrew/bin/agy"));
        candidates.push(PathBuf::from("/usr/local/bin/agy"));
    }

    let mut deduped = Vec::with_capacity(candidates.len());
    for cand in candidates {
        if !deduped.contains(&cand) {
            deduped.push(cand);
        }
    }
    deduped
}

/// Resolves the `agy` CLI binary matching `antigravityUsage.js::resolveAntigravityLaunch`.
pub fn resolve_antigravity_launch() -> AntigravityLaunch {
    resolve_antigravity_launch_with(&AntigravityLaunchEnv::from_process(), is_regular_file)
}

/// Testable version of [`resolve_antigravity_launch`] with injectable environment and file predicate.
pub fn resolve_antigravity_launch_with<F>(
    cfg: &AntigravityLaunchEnv,
    is_file: F,
) -> AntigravityLaunch
where
    F: Fn(&Path) -> bool,
{
    if let Some(configured) = env_value(&cfg.environment, "AGY_CLI_PATH")
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let p = PathBuf::from(configured);
        if is_file(&p) {
            return AntigravityLaunch {
                command: p,
                args: Vec::new(),
            };
        }
    }

    let path_names: &[&str] = if cfg.is_windows {
        &["agy.exe", "agy.cmd"]
    } else {
        &["agy"]
    };
    let delimiter = if cfg.is_windows { ';' } else { ':' };

    if let Some(path_val) = env_value(&cfg.environment, "PATH") {
        if let Some(on_path) = find_executable_on_path(path_val, path_names, delimiter, &is_file) {
            return AntigravityLaunch {
                command: on_path,
                args: Vec::new(),
            };
        }
    }

    for candidate in resolve_antigravity_binary_candidates(cfg) {
        if is_file(&candidate) {
            return AntigravityLaunch {
                command: candidate,
                args: Vec::new(),
            };
        }
    }

    AntigravityLaunch {
        command: PathBuf::from(if cfg.is_windows { "agy.exe" } else { "agy" }),
        args: Vec::new(),
    }
}

pub fn unavailable_usage(
    message: impl Into<String>,
    status: Option<&str>,
    source: Option<&str>,
    groups: Vec<AntigravityGroup>,
    now_ms: i64,
) -> AntigravityUsage {
    AntigravityUsage {
        schema_version: 1,
        source: source.unwrap_or("antigravity-cli").to_string(),
        remaining_pct: None,
        used_pct: None,
        reset_text: None,
        reset_clock: None,
        reset_at: None,
        windows: AntigravityWindows::default(),
        groups,
        third_party_quota: None,
        updated_at: now_ms,
        status: status.unwrap_or("Unavailable").to_string(),
        raw: message.into(),
    }
}

fn clamp_percent(value: f64) -> Option<f64> {
    if !value.is_finite() {
        return None;
    }
    Some(value.round().clamp(0.0, 100.0))
}

#[derive(Debug, Clone)]
struct NormalizedBucket {
    id: String,
    name: String,
    window: String,
    disabled: bool,
    remaining_pct: Option<f64>,
    used_pct: Option<f64>,
    reset_at: Option<i64>,
    reset_text: Option<String>,
    reset_clock: Option<String>,
}

impl NormalizedBucket {
    fn to_compact_window(&self) -> Option<AntigravityWindow> {
        if self.disabled {
            return None;
        }
        let remaining_pct = self.remaining_pct?;
        let used_pct = self.used_pct?;
        Some(AntigravityWindow {
            remaining_pct,
            used_pct,
            reset_text: self.reset_text.clone(),
            reset_clock: self.reset_clock.clone(),
            reset_at: self.reset_at,
        })
    }
}

fn normalize_bucket(raw: &Value, now_ms: i64) -> Option<NormalizedBucket> {
    let obj = raw.as_object()?;
    let disabled = obj
        .get("disabled")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let window = obj
        .get("window")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let id = obj
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let name = obj
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();

    let reset_at = obj
        .get("reset_time")
        .or_else(|| obj.get("resetTime"))
        .and_then(Value::as_str)
        .and_then(parse_iso_ms);
    let reset_text = reset_at.map(|ms| format_reset_timestamp(ms, now_ms));
    let reset_clock = reset_at.and_then(format_reset_clock);

    if disabled {
        return Some(NormalizedBucket {
            id,
            name,
            window,
            disabled: true,
            remaining_pct: None,
            used_pct: None,
            reset_at,
            reset_text,
            reset_clock,
        });
    }

    let pct = obj
        .get("remaining_fraction")
        .and_then(Value::as_f64)
        .and_then(|frac| clamp_percent(frac * 100.0))
        .or_else(|| {
            obj.get("remainingPct")
                .and_then(Value::as_f64)
                .and_then(clamp_percent)
        })?;

    Some(NormalizedBucket {
        id,
        name,
        window,
        disabled: false,
        remaining_pct: Some(pct),
        used_pct: Some(100.0 - pct),
        reset_at,
        reset_text,
        reset_clock,
    })
}

fn classify_group_buckets(
    buckets: &[NormalizedBucket],
) -> (Option<NormalizedBucket>, Option<NormalizedBucket>) {
    static WEEKLY_RE: OnceLock<Regex> = OnceLock::new();
    static FIVE_HOUR_NAME_RE: OnceLock<Regex> = OnceLock::new();
    static FIVE_HOUR_ID_RE: OnceLock<Regex> = OnceLock::new();

    let weekly_re = WEEKLY_RE.get_or_init(|| Regex::new(r"(?i)weekly").unwrap());
    let five_hour_id_re = FIVE_HOUR_ID_RE.get_or_init(|| Regex::new(r"(?i)5h").unwrap());
    let five_hour_name_re =
        FIVE_HOUR_NAME_RE.get_or_init(|| Regex::new(r"(?i)five\s*hour|5\s*h").unwrap());

    let mut weekly: Option<NormalizedBucket> = None;
    let mut five_hour: Option<NormalizedBucket> = None;

    for bucket in buckets {
        let is_weekly = bucket.window == "weekly"
            || weekly_re.is_match(&bucket.id)
            || weekly_re.is_match(&bucket.name);
        let is_five_hour = bucket.window == "5h"
            || five_hour_id_re.is_match(&bucket.id)
            || five_hour_name_re.is_match(&bucket.name);

        if is_weekly && weekly.is_none() {
            weekly = Some(bucket.clone());
        } else if is_five_hour && five_hour.is_none() {
            five_hour = Some(bucket.clone());
        }
    }

    (weekly, five_hour)
}

fn finalize_groups(groups: Vec<AntigravityGroup>, now_ms: i64, source: &str) -> AntigravityUsage {
    static GEMINI_RE: OnceLock<Regex> = OnceLock::new();
    let gemini_re = GEMINI_RE.get_or_init(|| Regex::new(r"(?i)gemini").unwrap());

    let gemini_idx = groups
        .iter()
        .position(|g| gemini_re.is_match(&g.name))
        .or_else(|| {
            groups
                .iter()
                .position(|g| g.weekly.is_some() || g.five_hour.is_some())
        });

    let third_party_idx = gemini_idx.and_then(|gi| {
        groups
            .iter()
            .enumerate()
            .position(|(i, g)| i != gi && (g.weekly.is_some() || g.five_hour.is_some()))
            .or_else(|| groups.iter().enumerate().position(|(i, _)| i != gi))
    });

    let gemini_group = gemini_idx.map(|i| &groups[i]);
    let seven_day = gemini_group.and_then(|g| g.weekly.clone());
    let five_hour = gemini_group.and_then(|g| g.five_hour.clone());
    let display = seven_day.clone().or_else(|| five_hour.clone());

    let Some(display_win) = display else {
        return unavailable_usage(
            "Antigravity quota data unavailable",
            Some("Unavailable"),
            Some(source),
            groups,
            now_ms,
        );
    };

    let third_party_quota = third_party_idx.map(|idx| {
        let g = &groups[idx];
        ThirdPartyQuota {
            name: g.name.clone(),
            weekly: g.weekly.clone(),
            five_hour: g.five_hour.clone(),
        }
    });

    AntigravityUsage {
        schema_version: 1,
        source: source.to_string(),
        remaining_pct: Some(display_win.remaining_pct),
        used_pct: Some(display_win.used_pct),
        reset_text: display_win.reset_text,
        reset_clock: display_win.reset_clock,
        reset_at: display_win.reset_at,
        windows: AntigravityWindows {
            five_hour,
            seven_day,
        },
        groups,
        third_party_quota,
        updated_at: now_ms,
        status: "Normal".to_string(),
        raw: String::new(),
    }
}

fn is_auth_unconfigured_error(message: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re =
        RE.get_or_init(|| Regex::new(r"(?i)auth|sign in|login|api key|gemini_api_key").unwrap());
    re.is_match(message)
}

/// Parses a JSON value returned by `agy -p /usage --output-format json`.
pub fn parse_antigravity_usage_response(payload: &Value, now_ms: i64) -> AntigravityUsage {
    parse_antigravity_usage_response_with_source(payload, now_ms, "antigravity-cli")
}

pub fn parse_antigravity_usage_response_with_source(
    payload: &Value,
    now_ms: i64,
    source: &str,
) -> AntigravityUsage {
    let Some(obj) = payload.as_object() else {
        return unavailable_usage(
            "Invalid JSON output from agy -p /usage",
            None,
            Some(source),
            Vec::new(),
            now_ms,
        );
    };

    if let Some(status_val) = obj.get("status").and_then(Value::as_str) {
        if !status_val.eq_ignore_ascii_case("SUCCESS") {
            let error_msg = obj
                .get("error")
                .and_then(Value::as_str)
                .or_else(|| obj.get("response").and_then(Value::as_str))
                .map(|s| s.trim().to_string())
                .unwrap_or_else(|| format!("agy status: {status_val}"));
            let status = if is_auth_unconfigured_error(&error_msg) {
                "Unconfigured"
            } else {
                "Unavailable"
            };
            return unavailable_usage(error_msg, Some(status), Some(source), Vec::new(), now_ms);
        }
    }

    let raw_groups = obj
        .get("command")
        .and_then(|c| c.get("data"))
        .and_then(|d| d.get("groups"))
        .and_then(Value::as_array)
        .or_else(|| {
            obj.get("data")
                .and_then(|d| d.get("groups"))
                .and_then(Value::as_array)
        })
        .or_else(|| obj.get("groups").and_then(Value::as_array));

    let Some(raw_groups) = raw_groups else {
        if let Some(resp_text) = obj
            .get("response")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return parse_antigravity_usage_text_with_source(resp_text, now_ms, source);
        }
        return unavailable_usage(
            "Antigravity usage response missing quota groups",
            None,
            Some(source),
            Vec::new(),
            now_ms,
        );
    };

    let groups: Vec<AntigravityGroup> = raw_groups
        .iter()
        .map(|group| {
            let normalized_buckets: Vec<NormalizedBucket> = group
                .get("buckets")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|b| normalize_bucket(b, now_ms))
                        .collect()
                })
                .unwrap_or_default();
            let (weekly, five_hour) = classify_group_buckets(&normalized_buckets);
            let name = group
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Antigravity")
                .to_string();
            AntigravityGroup {
                name,
                weekly_disabled: weekly.as_ref().is_some_and(|w| w.disabled),
                five_hour_disabled: five_hour.as_ref().is_some_and(|f| f.disabled),
                weekly: weekly
                    .as_ref()
                    .and_then(NormalizedBucket::to_compact_window),
                five_hour: five_hour
                    .as_ref()
                    .and_then(NormalizedBucket::to_compact_window),
            }
        })
        .collect();

    finalize_groups(groups, now_ms, source)
}

/// Parses raw stdout (JSON or TSV fallback) from `agy -p /usage --output-format json`.
pub fn parse_antigravity_usage_str(raw: &str, now_ms: i64) -> AntigravityUsage {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return unavailable_usage(
            "Empty output from agy -p /usage",
            None,
            Some("antigravity-cli"),
            Vec::new(),
            now_ms,
        );
    }
    match serde_json::from_str::<Value>(trimmed) {
        Ok(val) => parse_antigravity_usage_response(&val, now_ms),
        Err(_) => parse_antigravity_usage_text(trimmed, now_ms),
    }
}

/// Parses tab-separated fallback output (`Group\tBucket\t94%\t2026-12-08T14:48:13Z`).
pub fn parse_antigravity_usage_text(text: &str, now_ms: i64) -> AntigravityUsage {
    parse_antigravity_usage_text_with_source(text, now_ms, "antigravity-cli")
}

pub fn parse_antigravity_usage_text_with_source(
    text: &str,
    now_ms: i64,
    source: &str,
) -> AntigravityUsage {
    static PCT_RE: OnceLock<Regex> = OnceLock::new();
    static WEEKLY_RE: OnceLock<Regex> = OnceLock::new();
    static FIVE_HOUR_RE: OnceLock<Regex> = OnceLock::new();

    let pct_re = PCT_RE.get_or_init(|| Regex::new(r"^(\d+(?:\.\d+)?)\s*%$").unwrap());
    let weekly_re = WEEKLY_RE.get_or_init(|| Regex::new(r"(?i)weekly").unwrap());
    let five_hour_re = FIVE_HOUR_RE.get_or_init(|| Regex::new(r"(?i)five\s*hour|5\s*h").unwrap());

    let mut group_order: Vec<String> = Vec::new();
    let mut by_group: HashMap<String, Vec<NormalizedBucket>> = HashMap::new();

    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.len() < 3 {
            continue;
        }
        let key = parts[0].trim();
        if key.is_empty() {
            continue;
        }
        let bucket_name = parts[1].trim();
        let value_text = parts[2].trim();
        let raw_reset = parts.get(3).map(|s| s.trim()).filter(|s| !s.is_empty());

        let disabled = value_text.eq_ignore_ascii_case("disabled");
        let remaining_pct = if disabled {
            None
        } else {
            pct_re
                .captures(value_text)
                .and_then(|c| c[1].parse::<f64>().ok())
                .and_then(clamp_percent)
        };

        let window_kind = if weekly_re.is_match(bucket_name) {
            "weekly"
        } else if five_hour_re.is_match(bucket_name) {
            "5h"
        } else {
            ""
        };

        let id_slug = key
            .to_ascii_lowercase()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join("-");
        let synthetic_bucket = serde_json::json!({
            "id": format!("{id_slug}-{}", if window_kind.is_empty() { "quota" } else { window_kind }),
            "name": bucket_name,
            "window": window_kind,
            "disabled": disabled,
            "remainingPct": remaining_pct,
            "reset_time": raw_reset,
        });

        if !by_group.contains_key(key) {
            group_order.push(key.to_string());
            by_group.insert(key.to_string(), Vec::new());
        }
        if let Some(bucket) = normalize_bucket(&synthetic_bucket, now_ms) {
            if let Some(list) = by_group.get_mut(key) {
                list.push(bucket);
            }
        }
    }

    if by_group.is_empty() {
        return unavailable_usage(
            "No quota entries found in agy /usage output",
            None,
            Some(source),
            Vec::new(),
            now_ms,
        );
    }

    let groups: Vec<AntigravityGroup> = group_order
        .into_iter()
        .map(|name| {
            let buckets = by_group.remove(&name).unwrap_or_default();
            let (weekly, five_hour) = classify_group_buckets(&buckets);
            AntigravityGroup {
                name,
                weekly_disabled: weekly.as_ref().is_some_and(|w| w.disabled),
                five_hour_disabled: five_hour.as_ref().is_some_and(|f| f.disabled),
                weekly: weekly
                    .as_ref()
                    .and_then(NormalizedBucket::to_compact_window),
                five_hour: five_hour
                    .as_ref()
                    .and_then(NormalizedBucket::to_compact_window),
            }
        })
        .collect();

    finalize_groups(groups, now_ms, source)
}

async fn read_capped<R: tokio::io::AsyncRead + Unpin>(mut reader: R) -> String {
    let mut out = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        match reader.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let remaining = MAX_OUTPUT_BYTES.saturating_sub(out.len());
                if remaining > 0 {
                    out.extend_from_slice(&chunk[..n.min(remaining)]);
                }
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub(crate) fn classify_agy_process_result(
    exit_code: Option<i32>,
    stdout: &str,
    stderr: &str,
    now_ms: i64,
) -> AntigravityUsage {
    if exit_code == Some(2) {
        let message = if !stderr.trim().is_empty() {
            stderr.trim().to_string()
        } else if !stdout.trim().is_empty() {
            stdout.trim().to_string()
        } else {
            "Antigravity 未登录或正在使用 API Key（无账号配额）".to_string()
        };
        return unavailable_usage(message, Some("Unconfigured"), None, Vec::new(), now_ms);
    }

    if exit_code != Some(0) && stdout.trim().is_empty() {
        let message = if !stderr.trim().is_empty() {
            stderr.trim().to_string()
        } else {
            match exit_code {
                Some(code) => format!("agy exited with code {code}"),
                None => "agy exited unexpectedly".to_string(),
            }
        };
        let status = if is_auth_unconfigured_error(&message) {
            "Unconfigured"
        } else {
            "Unavailable"
        };
        return unavailable_usage(message, Some(status), None, Vec::new(), now_ms);
    }

    parse_antigravity_usage_str(stdout, now_ms)
}

async fn spawn_antigravity_usage(
    launch: &AntigravityLaunch,
    timeout: Duration,
) -> AntigravityUsage {
    let mut cmd_args: Vec<&str> = launch.args.iter().map(String::as_str).collect();
    cmd_args.extend(["-p", "/usage", "--output-format", "json"]);

    let mut cmd = build_cli_command(&launch.command, &cmd_args);
    if let Some(home) = user_home_dir() {
        cmd.current_dir(home);
    }
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);

    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) => {
            let is_missing = err.kind() == std::io::ErrorKind::NotFound;
            let msg = if is_missing {
                "未找到 agy CLI，请先安装 Antigravity CLI".to_string()
            } else {
                err.to_string()
            };
            return unavailable_usage(
                msg,
                Some(if is_missing {
                    "Unconfigured"
                } else {
                    "Unavailable"
                }),
                None,
                Vec::new(),
                now_millis(),
            );
        }
    };

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let stdout_task = tokio::spawn(async move {
        match stdout_pipe {
            Some(pipe) => read_capped(pipe).await,
            None => String::new(),
        }
    });
    let stderr_task = tokio::spawn(async move {
        match stderr_pipe {
            Some(pipe) => read_capped(pipe).await,
            None => String::new(),
        }
    });

    match tokio::time::timeout(timeout, child.wait()).await {
        Ok(Ok(status)) => {
            let stdout = stdout_task.await.unwrap_or_default();
            let stderr = stderr_task.await.unwrap_or_default();
            classify_agy_process_result(status.code(), &stdout, &stderr, now_millis())
        }
        Ok(Err(err)) => {
            let _ = child.kill().await;
            unavailable_usage(
                err.to_string(),
                Some("Unavailable"),
                None,
                Vec::new(),
                now_millis(),
            )
        }
        Err(_) => {
            let _ = child.kill().await;
            let stderr = tokio::time::timeout(Duration::from_millis(200), stderr_task)
                .await
                .ok()
                .and_then(Result::ok)
                .unwrap_or_default();
            let msg = if !stderr.trim().is_empty() {
                stderr.trim().to_string()
            } else {
                "Timed out reading Antigravity quota".to_string()
            };
            unavailable_usage(msg, Some("Unavailable"), None, Vec::new(), now_millis())
        }
    }
}

/// Resolves Antigravity home directory (`$ANTIGRAVITY_HOME`, fallback `~/.gemini/antigravity`).
pub fn resolve_antigravity_home() -> PathBuf {
    let env_val = std::env::var("ANTIGRAVITY_HOME").ok();
    resolve_antigravity_home_from(env_val.as_deref(), user_home_dir().as_deref())
}

pub fn resolve_antigravity_home_from(
    antigravity_home_env: Option<&str>,
    home_dir: Option<&Path>,
) -> PathBuf {
    if let Some(env_path) = antigravity_home_env
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return PathBuf::from(env_path);
    }
    home_dir
        .map(|h| h.join(".gemini").join("antigravity"))
        .unwrap_or_else(|| PathBuf::from(".gemini").join("antigravity"))
}

fn to_non_negative_int(value: Option<&Value>) -> u64 {
    match value {
        Some(Value::Number(num)) => num
            .as_u64()
            .or_else(|| {
                num.as_f64()
                    .filter(|n| n.is_finite() && *n >= 0.0)
                    .map(|n| n.trunc() as u64)
            })
            .unwrap_or(0),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if !trimmed.is_empty() && trimmed.bytes().all(|b| b.is_ascii_digit()) {
                trimmed.parse::<u64>().unwrap_or(0)
            } else {
                0
            }
        }
        _ => 0,
    }
}

fn parse_timestamp_ms(value: Option<&Value>) -> Option<i64> {
    match value? {
        Value::Number(num) => {
            let n = num.as_f64().filter(|x| x.is_finite())?;
            Some(if n < 1e12 {
                (n * 1000.0) as i64
            } else {
                n as i64
            })
        }
        Value::String(s) => parse_iso_ms(s),
        _ => None,
    }
}

/// Parses Antigravity transcript JSONL lines and aggregates token totals within `[cutoff_ms, ..]`.
pub fn parse_antigravity_token_lines<S: AsRef<str>>(
    lines: &[S],
    cutoff_ms: i64,
    now_ms: i64,
) -> TokenUsageSummary {
    let mut entries = Vec::new();

    for raw_line in lines {
        let line = raw_line.as_ref();
        if line.is_empty()
            || (!line.contains("input_tokens")
                && !line.contains("output_tokens")
                && !line.contains("total_tokens"))
        {
            continue;
        }
        let Ok(root) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let Some(date_ms) =
            parse_timestamp_ms(root.get("created_at").or_else(|| root.get("timestamp")))
        else {
            continue;
        };
        if date_ms < cutoff_ms {
            continue;
        }

        let total = match root.get("total_tokens").filter(|v| !v.is_null()) {
            Some(v) => to_non_negative_int(Some(v)),
            None => to_non_negative_int(root.get("input_tokens"))
                .saturating_add(to_non_negative_int(root.get("cache_read_tokens")))
                .saturating_add(to_non_negative_int(root.get("output_tokens"))),
        };
        if total == 0 {
            continue;
        }
        entries.push(TokenUsageEntry {
            date_ms,
            tokens: total,
        });
    }

    aggregate_token_usage(&entries, now_ms)
}

/// Collects `brain/*/.system_generated/logs/transcript.jsonl` modified on/after `modified_after_ms`, newest first.
pub fn collect_transcript_files(root: &Path, modified_after_ms: i64) -> Vec<PathBuf> {
    let brain_dir = root.join("brain");
    if !brain_dir.exists() {
        return Vec::new();
    }
    let Ok(entries) = fs::read_dir(&brain_dir) else {
        return Vec::new();
    };

    let mut results: Vec<(PathBuf, i64)> = Vec::new();
    for entry in entries.filter_map(Result::ok) {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_dir() {
            continue;
        }
        let candidate = entry
            .path()
            .join(".system_generated")
            .join("logs")
            .join("transcript.jsonl");
        let Ok(meta) = fs::metadata(&candidate) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let mtime_ms = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
            .unwrap_or(0);
        if mtime_ms >= modified_after_ms {
            results.push((candidate, mtime_ms));
        }
    }

    results.sort_by_key(|a| std::cmp::Reverse(a.1));
    results.into_iter().map(|(path, _)| path).collect()
}

fn read_lines_within_budget(path: &Path, deadline: Instant) -> Option<Vec<String>> {
    let file = File::open(path).ok()?;
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    let mut lines = Vec::new();
    let mut buf = Vec::new();

    while Instant::now() < deadline {
        buf.clear();
        match reader.read_until(b'\n', &mut buf) {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                let text = String::from_utf8_lossy(&buf);
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    lines.push(trimmed.to_string());
                }
            }
        }
    }
    Some(lines)
}

/// Reads and aggregates 30-day Antigravity token usage from `$ANTIGRAVITY_HOME/brain/*/.system_generated/logs/transcript.jsonl`.
pub fn read_antigravity_token_usage_from_home(home: &Path, now_ms: i64) -> TokenUsageSummary {
    read_antigravity_token_usage_with_limits(home, now_ms, MAX_FILES, TOKEN_READ_BUDGET)
}

pub(crate) fn read_antigravity_token_usage_with_limits(
    home: &Path,
    now_ms: i64,
    max_files: usize,
    budget: Duration,
) -> TokenUsageSummary {
    let cutoff_ms = earliest_day_cutoff_ms(now_ms, HISTORY_HORIZON_DAYS);
    let files = collect_transcript_files(home, cutoff_ms);
    if files.is_empty() {
        return unavailable_token_usage(now_ms);
    }

    let deadline = Instant::now() + budget;
    let mut lines = Vec::new();
    let mut any_readable = false;

    for file in files.into_iter().take(max_files) {
        if Instant::now() >= deadline {
            break;
        }
        if let Some(file_lines) = read_lines_within_budget(&file, deadline) {
            any_readable = true;
            lines.extend(file_lines);
        }
    }

    if !any_readable {
        return unavailable_token_usage(now_ms);
    }
    parse_antigravity_token_lines(&lines, cutoff_ms, now_ms)
}

#[derive(Default)]
struct AntigravityUsageCache {
    cached_usage: Option<AntigravityUsage>,
    cached_at: Option<Instant>,
    last_successful: Option<AntigravityUsage>,
}

#[derive(Default)]
struct TokenUsageCache {
    cached_usage: Option<TokenUsageSummary>,
    cached_at: Option<Instant>,
}

/// Stateful Antigravity CLI & transcript token monitor with single-flight coalescing and TTL caching.
pub struct AntigravityMonitor {
    usage_cache: Mutex<AntigravityUsageCache>,
    usage_flight: SingleFlight<AntigravityUsage>,
    token_cache: Mutex<TokenUsageCache>,
    token_flight: SingleFlight<TokenUsageSummary>,
}

impl Default for AntigravityMonitor {
    fn default() -> Self {
        Self::new()
    }
}

impl AntigravityMonitor {
    pub fn new() -> Self {
        Self {
            usage_cache: Mutex::new(AntigravityUsageCache::default()),
            usage_flight: SingleFlight::new(),
            token_cache: Mutex::new(TokenUsageCache::default()),
            token_flight: SingleFlight::new(),
        }
    }

    /// Reads Antigravity quota via `agy -p /usage --output-format json` (5m success / 60s failure cache).
    pub async fn read_usage(&self, force: bool) -> AntigravityUsage {
        self.read_usage_with_runner(force, || async {
            let launch = resolve_antigravity_launch();
            spawn_antigravity_usage(&launch, READ_TIMEOUT).await
        })
        .await
    }

    pub async fn read_usage_with_runner<F, Fut>(&self, force: bool, runner: F) -> AntigravityUsage
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = AntigravityUsage>,
    {
        if !force {
            let guard = self.usage_cache.lock().unwrap_or_else(|e| e.into_inner());
            if let (Some(cached), Some(cached_at)) = (&guard.cached_usage, guard.cached_at) {
                let ttl = if cached.status == "Normal" {
                    SUCCESS_CACHE_TTL
                } else {
                    FAILURE_CACHE_TTL
                };
                if cached_at.elapsed() < ttl {
                    return cached.clone();
                }
            }
        }

        self.usage_flight
            .run(|| async {
                let usage = runner().await;
                let mut guard = self.usage_cache.lock().unwrap_or_else(|e| e.into_inner());
                guard.cached_at = Some(Instant::now());

                if usage.status == "Normal" {
                    guard.last_successful = Some(usage.clone());
                    guard.cached_usage = Some(usage.clone());
                    return usage;
                }

                if usage.status == "Unconfigured" {
                    guard.cached_usage = Some(usage.clone());
                    return usage;
                }

                if let Some(prev) = guard.last_successful.clone() {
                    let degraded = AntigravityUsage {
                        source: "antigravity-cli-cache".to_string(),
                        status: "Cached".to_string(),
                        raw: usage.raw,
                        ..prev
                    };
                    guard.cached_usage = Some(degraded.clone());
                    return degraded;
                }

                guard.cached_usage = Some(usage.clone());
                usage
            })
            .await
    }

    /// Reads 30-day Antigravity token usage from `$ANTIGRAVITY_HOME` transcripts (60s cache).
    pub async fn read_token_usage(&self, force: bool) -> TokenUsageSummary {
        let home = resolve_antigravity_home();
        self.read_token_usage_in_home(&home, force, now_millis())
            .await
    }

    pub async fn read_token_usage_in_home(
        &self,
        home: &Path,
        force: bool,
        now_ms: i64,
    ) -> TokenUsageSummary {
        if !force {
            let guard = self.token_cache.lock().unwrap_or_else(|e| e.into_inner());
            if let (Some(cached), Some(cached_at)) = (&guard.cached_usage, guard.cached_at) {
                if cached_at.elapsed() < TOKEN_CACHE_TTL {
                    return cached.clone();
                }
            }
        }

        let home_owned = home.to_path_buf();
        self.token_flight
            .run(|| async move {
                let usage = tokio::task::spawn_blocking(move || {
                    read_antigravity_token_usage_from_home(&home_owned, now_ms)
                })
                .await
                .unwrap_or_else(|_| unavailable_token_usage(now_ms));

                let mut guard = self.token_cache.lock().unwrap_or_else(|e| e.into_inner());
                guard.cached_at = Some(Instant::now());
                guard.cached_usage = Some(usage.clone());
                usage
            })
            .await
    }

    pub async fn clear_cache(&self) {
        {
            let mut guard = self.usage_cache.lock().unwrap_or_else(|e| e.into_inner());
            *guard = AntigravityUsageCache::default();
        }
        {
            let mut guard = self.token_cache.lock().unwrap_or_else(|e| e.into_inner());
            *guard = TokenUsageCache::default();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn sample_usage_json() -> Value {
        serde_json::json!({
            "conversation_id": "",
            "status": "SUCCESS",
            "response": "Gemini Models\tWeekly Limit Remaining\t94%\t2026-12-08T14:48:13Z\nGemini Models\tFive Hour Limit Remaining\t96%\t2026-12-03T16:04:19Z\nClaude and GPT models\tWeekly Limit Remaining\t0%\t2026-12-04T08:49:16Z\nClaude and GPT models\tFive Hour Limit Remaining\tdisabled\t\n",
            "duration_seconds": 0,
            "num_turns": 0,
            "usage": { "input_tokens": 0, "output_tokens": 0, "thinking_tokens": 0, "cache_read_tokens": 0, "total_tokens": 0 },
            "command": {
                "name": "usage",
                "data": {
                    "groups": [
                        {
                            "name": "Gemini Models",
                            "buckets": [
                                {
                                    "id": "gemini-weekly",
                                    "name": "Weekly Limit Remaining",
                                    "window": "weekly",
                                    "remaining_fraction": 0.9438436,
                                    "reset_time": "2026-12-08T14:48:13Z"
                                },
                                {
                                    "id": "gemini-5h",
                                    "name": "Five Hour Limit Remaining",
                                    "window": "5h",
                                    "remaining_fraction": 0.9571618,
                                    "reset_time": "2026-12-03T16:04:19Z"
                                }
                            ]
                        },
                        {
                            "name": "Claude and GPT models",
                            "buckets": [
                                {
                                    "id": "3p-weekly",
                                    "name": "Weekly Limit Remaining",
                                    "window": "weekly",
                                    "remaining_fraction": 0,
                                    "reset_time": "2026-12-04T08:49:16Z"
                                },
                                {
                                    "id": "3p-5h",
                                    "name": "Five Hour Limit Remaining",
                                    "window": "5h",
                                    "disabled": true,
                                    "remaining_fraction": 1
                                }
                            ]
                        }
                    ]
                }
            }
        })
    }

    #[test]
    fn maps_gemini_weekly_5h_and_ignores_disabled_3p_5h_bucket() {
        let now = parse_iso_ms("2026-12-03T11:30:00Z").unwrap();
        let usage = parse_antigravity_usage_response(&sample_usage_json(), now);

        assert_eq!(usage.status, "Normal");
        assert_eq!(usage.source, "antigravity-cli");
        assert_eq!(usage.remaining_pct, Some(94.0));
        assert_eq!(usage.used_pct, Some(6.0));
        assert_eq!(usage.reset_text.as_deref(), Some("5d 3h"));
        assert_eq!(
            usage.windows.seven_day.as_ref().unwrap().remaining_pct,
            94.0
        );
        let five_hour = usage.windows.five_hour.as_ref().unwrap();
        assert_eq!(five_hour.remaining_pct, 96.0);
        assert_eq!(five_hour.reset_text.as_deref(), Some("4h 35m"));

        let tp = usage.third_party_quota.as_ref().unwrap();
        assert_eq!(tp.name, "Claude and GPT models");
        assert_eq!(tp.weekly.as_ref().unwrap().remaining_pct, 0.0);
        assert!(tp.five_hour.is_none());

        // Also converts cleanly to usage.v1 UsageSummary
        let summary = usage.to_usage_summary();
        assert_eq!(summary.schema_version, 1);
        assert_eq!(summary.remaining_pct, Some(94.0));
    }

    #[test]
    fn parses_tab_separated_fallback_output() {
        let now = parse_iso_ms("2026-12-03T11:30:00Z").unwrap();
        let tsv = sample_usage_json()["response"]
            .as_str()
            .unwrap()
            .to_string();
        let usage = parse_antigravity_usage_text(&tsv, now);

        assert_eq!(usage.status, "Normal");
        assert_eq!(usage.remaining_pct, Some(94.0));
        assert_eq!(
            usage.windows.five_hour.as_ref().unwrap().remaining_pct,
            96.0
        );
        let tp = usage.third_party_quota.as_ref().unwrap();
        assert_eq!(tp.weekly.as_ref().unwrap().remaining_pct, 0.0);
        assert!(tp.five_hour.is_none());
    }

    #[test]
    fn resolves_default_windows_agy_install_location() {
        let expected = PathBuf::from(r"C:\Users\demo\AppData\Local\agy\bin\agy.exe");
        let cfg = AntigravityLaunchEnv {
            is_windows: true,
            home_dir: Some(PathBuf::from(r"C:\Users\demo")),
            local_app_data: Some(PathBuf::from(r"C:\Users\demo\AppData\Local")),
            environment: vec![("PATH".into(), String::new())],
        };
        let launch = resolve_antigravity_launch_with(&cfg, |p| p == expected);
        assert_eq!(launch.command, expected);
        assert!(launch.args.is_empty());
    }

    #[tokio::test]
    async fn caches_successful_reads_and_degrades_to_cached_on_failure() {
        let monitor = AntigravityMonitor::new();
        let now = parse_iso_ms("2026-12-03T11:30:00Z").unwrap();
        let live_payload = sample_usage_json();

        let live = monitor
            .read_usage_with_runner(true, || async {
                parse_antigravity_usage_response(&live_payload, now)
            })
            .await;
        assert_eq!(live.status, "Normal");
        assert_eq!(live.remaining_pct, Some(94.0));

        // Cache hit without force
        let hit = monitor
            .read_usage_with_runner(false, || async {
                panic!("runner should not run while 5m cache is valid");
            })
            .await;
        assert_eq!(hit.status, "Normal");

        // Failure degrades to Cached
        let degraded = monitor
            .read_usage_with_runner(true, || async {
                classify_agy_process_result(Some(1), "", "network error", now + 300_000)
            })
            .await;
        assert_eq!(degraded.status, "Cached");
        assert_eq!(degraded.source, "antigravity-cli-cache");
        assert_eq!(degraded.remaining_pct, Some(94.0));
    }

    #[tokio::test]
    async fn returns_unconfigured_when_agy_exits_with_code_2() {
        let monitor = AntigravityMonitor::new();
        let now = parse_iso_ms("2026-12-03T11:30:00Z").unwrap();

        let usage = monitor
            .read_usage_with_runner(true, || async {
                classify_agy_process_result(Some(2), "", "No account quota for GEMINI_API_KEY", now)
            })
            .await;
        assert_eq!(usage.status, "Unconfigured");
        assert_eq!(usage.remaining_pct, None);
    }

    #[test]
    fn sums_input_cache_read_and_output_tokens_per_model_step() {
        let now = parse_iso_ms("2026-12-03T15:30:00Z").unwrap();
        let lines = vec![
            serde_json::json!({
                "step_index": 1,
                "source": "MODEL",
                "type": "PLANNER_RESPONSE",
                "created_at": "2026-12-03T14:10:00Z",
                "input_tokens": 1000,
                "cache_read_tokens": 500,
                "output_tokens": 200
            })
            .to_string(),
            serde_json::json!({
                "step_index": 3,
                "source": "MODEL",
                "type": "PLANNER_RESPONSE",
                "created_at": "2026-12-03T14:40:00Z",
                "input_tokens": 300,
                "cache_read_tokens": 0,
                "output_tokens": 100
            })
            .to_string(),
            serde_json::json!({
                "step_index": 2,
                "source": "USER",
                "created_at": "2026-12-03T14:09:00Z",
                "content": "hello"
            })
            .to_string(),
        ];

        let usage = parse_antigravity_token_lines(&lines, 0, now);
        assert!(usage.is_available);
        assert_eq!(usage.total_tokens, 2100);
        assert!(usage.hourly.len() >= 2);
        assert_eq!(usage.daily.len(), 1);
        assert_eq!(usage.daily[0].tokens, 2100);
    }

    #[test]
    fn respects_cutoff_ms_and_skips_malformed_lines() {
        let now = parse_iso_ms("2026-12-03T15:30:00Z").unwrap();
        let cutoff_ms = parse_iso_ms("2026-12-02T00:00:00Z").unwrap();
        let lines = vec![
            "not json".to_string(),
            serde_json::json!({
                "created_at": "2026-12-01T10:00:00Z",
                "input_tokens": 5000,
                "output_tokens": 100
            })
            .to_string(),
            serde_json::json!({
                "created_at": "2026-12-03T12:00:00Z",
                "input_tokens": 400,
                "cache_read_tokens": 100,
                "output_tokens": 50
            })
            .to_string(),
        ];

        let usage = parse_antigravity_token_lines(&lines, cutoff_ms, now);
        assert!(usage.is_available);
        assert_eq!(usage.total_tokens, 550);
    }

    #[test]
    fn returns_unavailable_when_no_transcript_entries_match() {
        let now = parse_iso_ms("2026-12-03T15:30:00Z").unwrap();
        let usage = parse_antigravity_token_lines::<String>(&[], 0, now);
        assert!(!usage.is_available);
        assert_eq!(usage.total_tokens, 0);
    }

    #[test]
    fn enforces_max_48_files_limit_when_reading_transcripts() {
        let dir = TempDir::new().unwrap();
        let now = now_millis();

        for idx in 0..55 {
            let log_dir = dir
                .path()
                .join("brain")
                .join(format!("conv-{idx:02}"))
                .join(".system_generated")
                .join("logs");
            fs::create_dir_all(&log_dir).unwrap();
            let line = serde_json::json!({
                "created_at": now / 1000,
                "input_tokens": 10,
                "output_tokens": 0
            })
            .to_string();
            fs::write(log_dir.join("transcript.jsonl"), format!("{line}\n")).unwrap();
        }

        let usage = read_antigravity_token_usage_from_home(dir.path(), now);
        assert!(usage.is_available);
        // Only MAX_FILES (48) should be read: 48 * 10 = 480 tokens
        assert_eq!(usage.total_tokens, 480);
    }

    #[test]
    fn handles_zero_time_budget_gracefully() {
        let dir = TempDir::new().unwrap();
        let now = now_millis();
        let log_dir = dir
            .path()
            .join("brain")
            .join("conv-00")
            .join(".system_generated")
            .join("logs");
        fs::create_dir_all(&log_dir).unwrap();
        fs::write(
            log_dir.join("transcript.jsonl"),
            format!(
                "{{\"created_at\": {}, \"input_tokens\": 100}}\n",
                now / 1000
            ),
        )
        .unwrap();

        let usage =
            read_antigravity_token_usage_with_limits(dir.path(), now, MAX_FILES, Duration::ZERO);
        assert!(!usage.is_available);
    }
}
