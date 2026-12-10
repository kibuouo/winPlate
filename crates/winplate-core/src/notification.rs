use crate::taxonomy::{
    canonical_alert_color, is_resolved_lifecycle_value, is_upgraded_lifecycle_value,
    normalize_level, normalize_severity, normalize_source, weather_color_from_title,
    weather_display_severity, weather_storage_level, DisplaySeverity, NotificationLevel,
    NotificationSource, WeatherAlertColor, WeatherLifecycle,
};
use regex::Regex;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::sync::OnceLock;

pub const FOUR_HOURS_MS: i64 = 4 * 60 * 60 * 1000;

static WEATHER_RESOLVED_RE: OnceLock<Regex> = OnceLock::new();
static WEATHER_UPGRADED_RE: OnceLock<Regex> = OnceLock::new();
static TASK_FAILURE_RE: OnceLock<Regex> = OnceLock::new();
static CORE_FAILURE_RE: OnceLock<Regex> = OnceLock::new();
static SEVERE_SYSTEM_RE: OnceLock<Regex> = OnceLock::new();

fn weather_resolved_re() -> &'static Regex {
    WEATHER_RESOLVED_RE.get_or_init(|| {
        Regex::new(r"(?i)解除|取消|撤销|终止|结束|失效|expired|cancel(?:led|ed)?|resolved|cleared")
            .unwrap()
    })
}

fn weather_upgraded_re() -> &'static Regex {
    WEATHER_UPGRADED_RE.get_or_init(|| Regex::new(r"(?i)升级|提升为|升为|upgrade").unwrap())
}

pub(crate) fn task_failure_re() -> &'static Regex {
    TASK_FAILURE_RE
        .get_or_init(|| Regex::new(r"(?i)失败|错误|异常|崩溃|failed|failure|error|crash").unwrap())
}

pub(crate) fn core_failure_re() -> &'static Regex {
    CORE_FAILURE_RE.get_or_init(|| {
        Regex::new(
            r"(?i)(?:API|接口).*(?:连续|多次|反复).*(?:失败|错误|不可用)|(?:连续|多次|反复).*(?:API|接口).*(?:失败|错误|不可用)|核心模块.*(?:不可用|故障|失败)|core module.*(?:unavailable|failure|failed)|service unavailable",
        )
        .unwrap()
    })
}

pub(crate) fn severe_system_re() -> &'static Regex {
    SEVERE_SYSTEM_RE.get_or_init(|| {
        Regex::new(r"(?i)严重错误|致命错误|系统崩溃|critical error|fatal error|system crash")
            .unwrap()
    })
}

fn deserialize_opt_i64_flexible<'de, D>(deserializer: D) -> Result<Option<i64>, D::Error>
where
    D: Deserializer<'de>,
{
    let opt: Option<Value> = Option::deserialize(deserializer)?;
    match opt {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(num)) => {
            if let Some(i) = num.as_i64() {
                Ok(Some(i))
            } else if let Some(u) = num.as_u64() {
                Ok(i64::try_from(u).ok())
            } else if let Some(f) = num.as_f64() {
                if f.is_finite() {
                    Ok(Some(f.trunc() as i64))
                } else {
                    Ok(None)
                }
            } else {
                Ok(None)
            }
        }
        Some(Value::String(s)) => Ok(s
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|f| f.is_finite())
            .map(|f| f.trunc() as i64)),
        _ => Ok(None),
    }
}

fn deserialize_opt_bool_flexible<'de, D>(deserializer: D) -> Result<Option<bool>, D::Error>
where
    D: Deserializer<'de>,
{
    let opt: Option<Value> = Option::deserialize(deserializer)?;
    match opt {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(b)),
        Some(Value::Number(num)) => Ok(Some(num.as_i64().unwrap_or(0) != 0)),
        _ => Ok(None),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotificationRoute {
    pub module_id: String,
    pub section: String,
    pub source_id: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotificationAction {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub label: String,
    pub payload: Map<String, Value>,
}

/// Normalized notification contract matching `packages/shared-types/schemas/notification.v1.schema.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Notification {
    pub schema_version: u32,
    pub id: String,
    pub source: NotificationSource,
    pub source_id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub title: String,
    pub body: String,
    pub level: NotificationLevel,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub severity: Option<DisplaySeverity>,
    pub created_at: i64,
    pub unread: bool,
    pub dedupe_key: String,
    pub meta: Map<String, Value>,
    pub actions: Vec<NotificationAction>,
}

/// Flexible raw notification input accepted from SQLite rows, external APIs, or local importers.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RawNotificationInput {
    pub id: Option<String>,
    pub uid: Option<String>,
    pub source: Option<String>,
    pub source_id: Option<String>,
    #[serde(rename = "type")]
    pub kind: Option<String>,
    pub title: Option<String>,
    pub subject: Option<String>,
    pub body: Option<String>,
    pub message: Option<String>,
    pub summary: Option<String>,
    pub snippet: Option<String>,
    pub level: Option<String>,
    pub severity: Option<String>,
    pub display_severity: Option<String>,
    #[serde(default, deserialize_with = "deserialize_opt_i64_flexible")]
    pub created_at: Option<i64>,
    #[serde(default, deserialize_with = "deserialize_opt_i64_flexible")]
    pub sent_at: Option<i64>,
    #[serde(default, deserialize_with = "deserialize_opt_i64_flexible")]
    pub updated_at: Option<i64>,
    #[serde(default, deserialize_with = "deserialize_opt_bool_flexible")]
    pub unread: Option<bool>,
    pub dedupe_key: Option<String>,
    #[serde(alias = "externalURL")]
    pub external_url: Option<String>,
    pub message_id: Option<String>,
    pub alert_id: Option<String>,
    pub thread_id: Option<String>,
    pub status: Option<String>,
    pub meta: Option<Map<String, Value>>,
    pub metadata: Option<Map<String, Value>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WeatherAlertClassification {
    pub alert_color: Option<WeatherAlertColor>,
    pub level: Option<NotificationLevel>,
    pub severity: Option<DisplaySeverity>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotificationConversation {
    #[serde(flatten)]
    pub latest: Notification,
    pub conversation_key: Option<String>,
    pub member_ids: Vec<String>,
    pub update_count: usize,
    pub updates: Vec<Notification>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotificationSummary {
    pub conversations: Vec<NotificationConversation>,
    pub items: Vec<Notification>,
    pub latest: Option<Notification>,
    pub unread_count: usize,
    pub updated_at: i64,
}

#[derive(Debug, Default, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RawNotificationSummary {
    #[serde(default)]
    pub items: Vec<RawNotificationInput>,
    pub latest: Option<RawLatestRef>,
    pub unread_count: Option<i64>,
    #[serde(default, deserialize_with = "deserialize_opt_i64_flexible")]
    pub updated_at: Option<i64>,
}

#[derive(Debug, Default, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RawLatestRef {
    pub id: Option<String>,
}

fn truncate_chars(value: &str, limit: usize) -> String {
    value.chars().take(limit).collect()
}

pub(crate) fn trim_id(value: Option<&str>, limit: usize) -> String {
    let trimmed = value.unwrap_or("").trim();
    truncate_chars(trimmed, limit)
}

pub(crate) fn collapse_text(value: Option<&str>, limit: usize) -> String {
    let raw = value.unwrap_or("");
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate_chars(&collapsed, limit)
}

fn first_non_empty<'a>(candidates: &[Option<&'a str>]) -> Option<&'a str> {
    candidates.iter().flatten().copied().find(|s| !s.is_empty())
}

fn meta_str<'a>(meta: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    meta.get(key).and_then(Value::as_str)
}

fn value_as_non_empty_str(meta: &Map<String, Value>, key: &str) -> Option<String> {
    match meta.get(key) {
        Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
        Some(Value::Number(n)) => Some(n.to_string()),
        _ => None,
    }
}

/// Determines the lifecycle state (`issued`, `upgraded`, `resolved`) of a weather alert.
pub fn weather_lifecycle(
    meta: &Map<String, Value>,
    item_status: Option<&str>,
    combined_text: &str,
) -> WeatherLifecycle {
    let explicit_raw = first_non_empty(&[
        meta_str(meta, "lifecycle"),
        meta_str(meta, "status"),
        item_status,
    ]);
    let explicit = collapse_text(explicit_raw, 40).to_ascii_lowercase();
    if is_resolved_lifecycle_value(&explicit) || weather_resolved_re().is_match(combined_text) {
        return WeatherLifecycle::Resolved;
    }
    if is_upgraded_lifecycle_value(&explicit) || weather_upgraded_re().is_match(combined_text) {
        return WeatherLifecycle::Upgraded;
    }
    WeatherLifecycle::Issued
}

/// Resolves the canonical weather alert color from lifecycle, title/body cues, and metadata.
pub fn weather_alert_color(
    source: Option<&str>,
    title: &str,
    body: &str,
    meta: &Map<String, Value>,
    item_severity: Option<&str>,
) -> Option<WeatherAlertColor> {
    let src = source.unwrap_or("").trim().to_ascii_lowercase();
    if !src.is_empty() && src != "qweather" && src != "weather" {
        return None;
    }
    if let Some(lifecycle) = meta_str(meta, "lifecycle") {
        if lifecycle.eq_ignore_ascii_case("resolved") {
            return Some(WeatherAlertColor::Green);
        }
    }
    let combined = format!("{title} {body}");
    if let Some(title_color) = weather_color_from_title(&combined) {
        return Some(title_color);
    }
    let fallback_token = first_non_empty(&[
        meta_str(meta, "alertColor"),
        meta_str(meta, "severity"),
        meta_str(meta, "color"),
        item_severity,
    ]);
    canonical_alert_color(fallback_token)
}

/// Classifies a weather alert input into canonical color, storage level, and display severity.
pub fn classify_weather_alert(input: &RawNotificationInput) -> WeatherAlertClassification {
    let empty_meta = Map::new();
    let meta = input
        .meta
        .as_ref()
        .or(input.metadata.as_ref())
        .unwrap_or(&empty_meta);
    let title = input.title.as_deref().unwrap_or("");
    let body = first_non_empty(&[input.body.as_deref(), input.message.as_deref()]).unwrap_or("");
    let color = weather_alert_color(
        input.source.as_deref(),
        title,
        body,
        meta,
        input.severity.as_deref(),
    );
    WeatherAlertClassification {
        alert_color: color,
        level: color.and_then(weather_storage_level),
        severity: color.and_then(weather_display_severity),
    }
}

fn derive_source_id(
    item: &RawNotificationInput,
    source: NotificationSource,
    id: &str,
    meta: &Map<String, Value>,
) -> String {
    let meta_candidates = [
        value_as_non_empty_str(meta, "sourceId"),
        value_as_non_empty_str(meta, "messageId"),
        value_as_non_empty_str(meta, "uid"),
        value_as_non_empty_str(meta, "alertId"),
        value_as_non_empty_str(meta, "threadId"),
    ];
    for candidate in meta_candidates.into_iter().flatten() {
        let trimmed = trim_id(Some(&candidate), 180);
        if !trimmed.is_empty() {
            return trimmed;
        }
    }

    let item_candidates = [
        item.source_id.as_deref(),
        item.message_id.as_deref(),
        item.uid.as_deref(),
        item.alert_id.as_deref(),
        item.thread_id.as_deref(),
    ];
    for candidate in item_candidates.into_iter().flatten() {
        let trimmed = trim_id(Some(candidate), 180);
        if !trimmed.is_empty() {
            return trimmed;
        }
    }

    let prefix = match source {
        NotificationSource::Mail => Some("mail:"),
        NotificationSource::QWeather => Some("qweather:"),
        NotificationSource::Codex => Some("codex:"),
        NotificationSource::ChatGpt => Some("chatgpt:"),
        NotificationSource::GitHub => Some("github:"),
        _ => None,
    };
    if let Some(prefix) = prefix {
        if let Some(stripped) = id.strip_prefix(prefix) {
            return trim_id(Some(stripped), 180);
        }
    }

    let fallback = first_non_empty(&[
        item.external_url.as_deref(),
        meta_str(meta, "externalUrl"),
        Some(id),
    ]);
    trim_id(fallback, 180)
}

/// Returns the target module route for a notification source/sourceId, if navigable.
pub fn notification_route(
    source: NotificationSource,
    source_id: &str,
) -> Option<NotificationRoute> {
    if source_id.is_empty() {
        return None;
    }
    match source {
        NotificationSource::Mail => Some(NotificationRoute {
            module_id: "mail".to_string(),
            section: "Mail".to_string(),
            source_id: source_id.to_string(),
        }),
        NotificationSource::QWeather => Some(NotificationRoute {
            module_id: "weather".to_string(),
            section: "QWeather".to_string(),
            source_id: source_id.to_string(),
        }),
        _ => None,
    }
}

/// Builds the clipboard copy string for a notification (`title\n\nbody`).
pub fn build_copy_text(title: &str, body: &str) -> String {
    let parts: Vec<&str> = [title, body]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect();
    parts.join("\n\n").trim().to_string()
}

/// Generates the standard `view`, optional `navigate`, optional `copy`, and `markRead` actions.
pub fn get_actions_for_notification(
    id: &str,
    source: NotificationSource,
    source_id: &str,
    title: &str,
    body: &str,
    unread: bool,
) -> Vec<NotificationAction> {
    let notification_id = trim_id(Some(id), 180);
    let trimmed_source_id = trim_id(Some(source_id), 180);
    let mut actions = Vec::with_capacity(4);

    let mut view_payload = Map::new();
    view_payload.insert(
        "notificationId".to_string(),
        Value::String(notification_id.clone()),
    );
    actions.push(NotificationAction {
        id: format!("{notification_id}:view"),
        kind: "view".to_string(),
        label: "查看详情".to_string(),
        payload: view_payload,
    });

    if let Some(route) = notification_route(source, &trimmed_source_id) {
        let mut nav_payload = Map::new();
        nav_payload.insert("moduleId".to_string(), Value::String(route.module_id));
        nav_payload.insert("section".to_string(), Value::String(route.section));
        nav_payload.insert("sourceId".to_string(), Value::String(route.source_id));
        nav_payload.insert(
            "notificationId".to_string(),
            Value::String(notification_id.clone()),
        );
        actions.push(NotificationAction {
            id: format!("{notification_id}:navigate"),
            kind: "navigate".to_string(),
            label: "查看源模块".to_string(),
            payload: nav_payload,
        });
    }

    let copy_text = build_copy_text(title, body);
    if !copy_text.is_empty() {
        let mut copy_payload = Map::new();
        copy_payload.insert("text".to_string(), Value::String(copy_text));
        actions.push(NotificationAction {
            id: format!("{notification_id}:copy"),
            kind: "copy".to_string(),
            label: "复制内容".to_string(),
            payload: copy_payload,
        });
    }

    let mut read_payload = Map::new();
    read_payload.insert(
        "notificationId".to_string(),
        Value::String(notification_id.clone()),
    );
    actions.push(NotificationAction {
        id: format!("{notification_id}:markRead"),
        kind: "markRead".to_string(),
        label: if unread { "标记已读" } else { "已读" }.to_string(),
        payload: read_payload,
    });

    actions
}

fn fallback_type_for_source(source: NotificationSource) -> &'static str {
    match source {
        NotificationSource::QWeather => "weather-alert",
        NotificationSource::Codex => "task-status",
        NotificationSource::ChatGpt => "task-status",
        NotificationSource::GitHub => "github-activity",
        NotificationSource::Mail => "mail",
        NotificationSource::System => "system-status",
        NotificationSource::External => "external",
    }
}

/// Normalizes a raw notification input into the canonical `notification.v1` contract.
pub fn normalize_raw_notification(item: &RawNotificationInput, now: i64) -> Notification {
    let source = normalize_source(item.source.as_deref());
    let title = collapse_text(
        first_non_empty(&[item.title.as_deref(), item.subject.as_deref()]),
        180,
    );
    let body = collapse_text(
        first_non_empty(&[
            item.body.as_deref(),
            item.message.as_deref(),
            item.summary.as_deref(),
            item.snippet.as_deref(),
        ]),
        500,
    );
    let created_at = item
        .created_at
        .filter(|&v| v != 0)
        .or_else(|| item.sent_at.filter(|&v| v != 0))
        .or_else(|| item.updated_at.filter(|&v| v != 0))
        .unwrap_or(now);

    let combined_text = format!("{title} {body}");
    let mut meta = item
        .meta
        .as_ref()
        .or(item.metadata.as_ref())
        .cloned()
        .unwrap_or_default();

    let lifecycle = if source == NotificationSource::QWeather {
        Some(weather_lifecycle(
            &meta,
            item.status.as_deref(),
            &combined_text,
        ))
    } else {
        None
    };

    let external_url = collapse_text(
        first_non_empty(&[item.external_url.as_deref(), meta_str(&meta, "externalUrl")]),
        500,
    );
    if !external_url.is_empty() {
        meta.insert("externalUrl".to_string(), Value::String(external_url));
    }

    if let Some(lc) = lifecycle {
        meta.insert(
            "lifecycle".to_string(),
            Value::String(lc.as_str().to_string()),
        );
        let risk_delta = match lc {
            WeatherLifecycle::Resolved => "decreased",
            WeatherLifecycle::Upgraded => "increased",
            WeatherLifecycle::Issued => "active",
        };
        meta.insert(
            "riskDelta".to_string(),
            Value::String(risk_delta.to_string()),
        );
    }

    let kind = if lifecycle == Some(WeatherLifecycle::Resolved) {
        "weather-alert-resolved".to_string()
    } else {
        let fallback_type = fallback_type_for_source(source);
        collapse_text(
            first_non_empty(&[item.kind.as_deref(), Some(fallback_type)]),
            80,
        )
    };

    let generated_id = format!("{}:{created_at}:{title}", source.as_str());
    let id = collapse_text(
        first_non_empty(&[
            item.id.as_deref(),
            item.uid.as_deref(),
            Some(generated_id.as_str()),
        ]),
        180,
    );

    let source_id = derive_source_id(item, source, &id, &meta);

    let meta_alert_id = value_as_non_empty_str(&meta, "alertId");
    let meta_thread_id = value_as_non_empty_str(&meta, "threadId");
    let dedupe_key = collapse_text(
        first_non_empty(&[
            item.dedupe_key.as_deref(),
            meta_alert_id.as_deref(),
            meta_thread_id.as_deref(),
            if source_id.is_empty() {
                None
            } else {
                Some(source_id.as_str())
            },
            Some(id.as_str()),
        ]),
        180,
    );

    let mut level = normalize_level(item.level.as_deref());
    if lifecycle == Some(WeatherLifecycle::Resolved) {
        level = NotificationLevel::Success;
    }

    // Prefer local-api severity when present; otherwise leave unset for digest fallback.
    let mut severity = normalize_severity(first_non_empty(&[
        item.severity.as_deref(),
        item.display_severity.as_deref(),
        meta_str(&meta, "severity"),
    ]));
    if lifecycle == Some(WeatherLifecycle::Resolved) {
        severity = Some(DisplaySeverity::Info);
    }

    let mut alert_color = weather_alert_color(Some(source.as_str()), &title, &body, &meta, None);
    if let Some(color) = alert_color {
        meta.insert(
            "alertColor".to_string(),
            Value::String(color.as_str().to_string()),
        );
    }

    if source == NotificationSource::QWeather {
        if let Some(color) = alert_color {
            if let Some(wl) = weather_storage_level(color) {
                level = wl;
            } else if lifecycle == Some(WeatherLifecycle::Resolved) {
                level = NotificationLevel::Success;
            }
        } else if lifecycle == Some(WeatherLifecycle::Resolved) {
            level = NotificationLevel::Success;
        }
        if severity.is_none() {
            severity = alert_color.and_then(weather_display_severity);
        }
        if alert_color.is_none() {
            let inferred = match level {
                NotificationLevel::Critical => WeatherAlertColor::Red,
                NotificationLevel::Warning => WeatherAlertColor::Yellow,
                NotificationLevel::Success => WeatherAlertColor::Green,
                NotificationLevel::Info => WeatherAlertColor::Blue,
            };
            alert_color = Some(inferred);
            meta.insert(
                "alertColor".to_string(),
                Value::String(inferred.as_str().to_string()),
            );
        }
        let _ = alert_color;
    } else if source == NotificationSource::Mail {
        level = NotificationLevel::Info;
        meta.insert(
            "alertColor".to_string(),
            Value::String(WeatherAlertColor::Blue.as_str().to_string()),
        );
    } else {
        if matches!(
            source,
            NotificationSource::Codex | NotificationSource::ChatGpt
        ) && task_failure_re().is_match(&combined_text)
            && level != NotificationLevel::Critical
        {
            level = NotificationLevel::Warning;
        }
        if source == NotificationSource::System {
            if core_failure_re().is_match(&combined_text)
                || severe_system_re().is_match(&combined_text)
            {
                level = NotificationLevel::Critical;
            } else if task_failure_re().is_match(&combined_text) && level == NotificationLevel::Info
            {
                level = NotificationLevel::Warning;
            }
        }
        let inferred = match level {
            NotificationLevel::Critical => "red",
            NotificationLevel::Warning => "yellow",
            _ => "green",
        };
        meta.insert(
            "alertColor".to_string(),
            Value::String(inferred.to_string()),
        );
    }

    let final_title = if title.is_empty() {
        "WinPlate 通知".to_string()
    } else {
        title
    };
    let unread = item.unread.unwrap_or(false);
    let actions =
        get_actions_for_notification(&id, source, &source_id, &final_title, &body, unread);

    Notification {
        schema_version: 1,
        id,
        source,
        source_id,
        kind,
        title: final_title,
        body,
        level,
        severity,
        created_at,
        unread,
        dedupe_key,
        meta,
        actions,
    }
}

/// Normalizes a notification title for conversation grouping.
pub fn normalized_conversation_title(value: &str) -> String {
    value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim()
        .to_lowercase()
}

fn valid_created_at(value: i64) -> Option<i64> {
    if value > 0 {
        Some(value)
    } else {
        None
    }
}

/// Folds `codex` and `chatgpt` notifications sharing a normalized title within `continuity_ms` (4h default).
pub fn fold_notification_conversations(
    items: &[Notification],
    continuity_ms: i64,
) -> Vec<NotificationConversation> {
    let mut sorted: Vec<Notification> = items.to_vec();
    sorted.sort_by_key(|left| std::cmp::Reverse(left.created_at));

    struct Group {
        key: Option<String>,
        created_at: Option<i64>,
        updates: Vec<Notification>,
    }

    let mut groups: Vec<Group> = Vec::new();
    for item in sorted {
        let title = normalized_conversation_title(&item.title);
        let created_at = valid_created_at(item.created_at);
        let is_dev_source = matches!(
            item.source,
            NotificationSource::Codex | NotificationSource::ChatGpt
        );
        let key = if is_dev_source && !title.is_empty() && created_at.is_some() {
            Some(format!("{}\u{001f}{}", item.source.as_str(), title))
        } else {
            None
        };

        let existing_idx = if let (Some(k), Some(ts)) = (&key, created_at) {
            groups.iter().position(|candidate| {
                candidate.key.as_ref() == Some(k)
                    && candidate
                        .created_at
                        .map(|newest_ts| newest_ts - ts <= continuity_ms)
                        .unwrap_or(false)
            })
        } else {
            None
        };

        if let Some(idx) = existing_idx {
            groups[idx].updates.push(item);
        } else {
            groups.push(Group {
                key,
                created_at,
                updates: vec![item],
            });
        }
    }

    groups
        .into_iter()
        .map(|group| {
            let mut latest = group.updates[0].clone();
            latest.unread = group.updates.iter().any(|u| u.unread);
            let member_ids = group.updates.iter().map(|u| u.id.clone()).collect();
            let update_count = group.updates.len();
            NotificationConversation {
                latest,
                conversation_key: group.key,
                member_ids,
                update_count,
                updates: group.updates,
            }
        })
        .collect()
}

/// Finds the conversation containing `notification_id` (either as latest or as a folded member).
pub fn conversation_for_notification_id<'a>(
    conversations: &'a [NotificationConversation],
    notification_id: &str,
) -> Option<&'a NotificationConversation> {
    let id = notification_id.trim();
    if id.is_empty() {
        return None;
    }
    conversations.iter().find(|conv| {
        conv.latest.id == id || conv.member_ids.iter().any(|member_id| member_id == id)
    })
}

/// Normalizes a raw notification summary payload (single normalization boundary).
pub fn normalize_notification_summary(
    payload: &RawNotificationSummary,
    now: i64,
) -> NotificationSummary {
    let items: Vec<Notification> = payload
        .items
        .iter()
        .map(|raw| normalize_raw_notification(raw, now))
        .filter(|item| !item.id.is_empty() && (!item.title.is_empty() || !item.body.is_empty()))
        .collect();

    let conversations = fold_notification_conversations(&items, FOUR_HOURS_MS);
    let by_id: HashMap<&str, &Notification> =
        items.iter().map(|item| (item.id.as_str(), item)).collect();

    let latest = match payload.latest.as_ref().and_then(|l| l.id.as_deref()) {
        Some(requested_id) => by_id.get(requested_id).copied().cloned(),
        None => items
            .iter()
            .find(|item| item.unread)
            .or_else(|| items.first())
            .cloned(),
    };

    let unread_count = match payload.unread_count {
        Some(count) if count >= 0 => count as usize,
        _ => items.iter().filter(|item| item.unread).count(),
    };

    let updated_at = payload.updated_at.filter(|&v| v > 0).unwrap_or(now);

    NotificationSummary {
        conversations,
        items,
        latest,
        unread_count,
        updated_at,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_supported_sources_into_notification_v1_contract() {
        let item = normalize_raw_notification(
            &RawNotificationInput {
                id: Some("mail:1".into()),
                source: Some("email".into()),
                subject: Some("Launch".into()),
                message: Some("Please review".into()),
                unread: Some(true),
                created_at: Some(123),
                ..Default::default()
            },
            1000,
        );
        let serialized = serde_json::to_value(&item).unwrap();
        let keys: std::collections::BTreeSet<&str> = serialized
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        let expected: std::collections::BTreeSet<&str> = [
            "schemaVersion",
            "id",
            "source",
            "sourceId",
            "type",
            "title",
            "body",
            "level",
            "createdAt",
            "unread",
            "dedupeKey",
            "meta",
            "actions",
        ]
        .into_iter()
        .collect();
        assert_eq!(keys, expected);
        assert!(item.severity.is_none());
        assert_eq!(item.schema_version, 1);
        assert_eq!(item.source, NotificationSource::Mail);
        assert_eq!(item.source_id, "1");
        assert_eq!(item.kind, "mail");
        let action_types: Vec<&str> = item.actions.iter().map(|a| a.kind.as_str()).collect();
        assert_eq!(action_types, vec!["view", "navigate", "copy", "markRead"]);

        let chatgpt = normalize_raw_notification(
            &RawNotificationInput {
                source: Some("chatgpt".into()),
                title: Some("Done".into()),
                ..Default::default()
            },
            1000,
        );
        assert_eq!(chatgpt.source, NotificationSource::ChatGpt);
    }

    #[test]
    fn folds_adjacent_codex_replies_with_one_normalized_title() {
        let old = normalize_raw_notification(
            &RawNotificationInput {
                id: Some("codex:old".into()),
                source: Some("codex".into()),
                title: Some("  精简测试  ".into()),
                body: Some("first".into()),
                unread: Some(true),
                created_at: Some(1_000),
                level: Some("info".into()),
                ..Default::default()
            },
            3_000,
        );
        let new = normalize_raw_notification(
            &RawNotificationInput {
                id: Some("codex:new".into()),
                source: Some("codex".into()),
                title: Some("精简测试".into()),
                body: Some("latest".into()),
                unread: Some(true),
                created_at: Some(2_000),
                level: Some("success".into()),
                ..Default::default()
            },
            3_000,
        );

        let conversations = fold_notification_conversations(&[old, new], FOUR_HOURS_MS);
        assert_eq!(conversations.len(), 1);
        assert_eq!(conversations[0].latest.id, "codex:new");
        assert_eq!(conversations[0].member_ids, vec!["codex:new", "codex:old"]);
        assert_eq!(conversations[0].update_count, 2);
        assert_eq!(
            conversation_for_notification_id(&conversations, "codex:old")
                .unwrap()
                .latest
                .id,
            "codex:new"
        );
    }

    #[test]
    fn keeps_unmatched_sources_blank_titles_and_gaps_beyond_four_hours_separate() {
        let items = vec![
            normalize_raw_notification(
                &RawNotificationInput {
                    id: Some("codex:1".into()),
                    source: Some("codex".into()),
                    title: Some("same".into()),
                    created_at: Some(1_000),
                    ..Default::default()
                },
                5_000,
            ),
            normalize_raw_notification(
                &RawNotificationInput {
                    id: Some("codex:2".into()),
                    source: Some("codex".into()),
                    title: Some("same".into()),
                    created_at: Some(1_000 + FOUR_HOURS_MS + 1),
                    ..Default::default()
                },
                5_000,
            ),
            normalize_raw_notification(
                &RawNotificationInput {
                    id: Some("chatgpt:1".into()),
                    source: Some("chatgpt".into()),
                    title: Some("same".into()),
                    created_at: Some(2_000),
                    ..Default::default()
                },
                5_000,
            ),
            normalize_raw_notification(
                &RawNotificationInput {
                    id: Some("mail:1".into()),
                    source: Some("mail".into()),
                    title: Some("same".into()),
                    created_at: Some(2_100),
                    ..Default::default()
                },
                5_000,
            ),
            // Raw title blank -> normalize sets "WinPlate 通知", so test raw conversation folding directly for blank title!
            Notification {
                schema_version: 1,
                id: "codex:blank".into(),
                source: NotificationSource::Codex,
                source_id: "blank".into(),
                kind: "task-status".into(),
                title: " ".into(),
                body: "".into(),
                level: NotificationLevel::Info,
                severity: None,
                created_at: 2_200,
                unread: false,
                dedupe_key: "codex:blank".into(),
                meta: Map::new(),
                actions: vec![],
            },
        ];

        let conversations = fold_notification_conversations(&items, FOUR_HOURS_MS);
        assert_eq!(conversations.len(), 5);
    }

    #[test]
    fn keeps_conversation_unread_while_any_older_reply_remains_unread() {
        let new = Notification {
            schema_version: 1,
            id: "codex:new".into(),
            source: NotificationSource::Codex,
            source_id: "new".into(),
            kind: "task-status".into(),
            title: "精简测试".into(),
            body: "".into(),
            level: NotificationLevel::Info,
            severity: None,
            created_at: 2_000,
            unread: false,
            dedupe_key: "codex:new".into(),
            meta: Map::new(),
            actions: vec![],
        };
        let old = Notification {
            id: "codex:old".into(),
            created_at: 1_000,
            unread: true,
            ..new.clone()
        };

        let conversations = fold_notification_conversations(&[new, old], FOUR_HOURS_MS);
        assert_eq!(conversations.len(), 1);
        assert!(conversations[0].latest.unread);
        // Verify flattened JSON serializes cleanly without duplicate `unread` keys.
        let json_str = serde_json::to_string(&conversations[0]).unwrap();
        let parsed: Value = serde_json::from_str(&json_str).unwrap();
        assert_eq!(parsed.get("unread").unwrap(), true);
        assert_eq!(parsed.get("updateCount").unwrap(), 2);
    }

    #[test]
    fn weather_classification_and_title_precedence_match_js_rules() {
        let mut orange_meta = Map::new();
        orange_meta.insert("severity".into(), Value::String("severe".into()));
        orange_meta.insert("lifecycle".into(), Value::String("issued".into()));
        let orange = classify_weather_alert(&RawNotificationInput {
            source: Some("qweather".into()),
            title: Some("高温橙色预警".into()),
            metadata: Some(orange_meta),
            ..Default::default()
        });
        assert_eq!(
            orange,
            WeatherAlertClassification {
                alert_color: Some(WeatherAlertColor::Yellow),
                level: Some(NotificationLevel::Warning),
                severity: Some(DisplaySeverity::Warning),
            }
        );

        let blue = classify_weather_alert(&RawNotificationInput {
            source: Some("qweather".into()),
            title: Some("大风蓝色预警".into()),
            level: Some("warning".into()),
            ..Default::default()
        });
        assert_eq!(
            blue,
            WeatherAlertClassification {
                alert_color: Some(WeatherAlertColor::Blue),
                level: Some(NotificationLevel::Info),
                severity: Some(DisplaySeverity::Info),
            }
        );

        let mut conflict_meta = Map::new();
        conflict_meta.insert("severity".into(), Value::String("moderate".into()));
        assert_eq!(
            weather_alert_color(Some("qweather"), "大风蓝色预警", "", &conflict_meta, None,),
            Some(WeatherAlertColor::Blue)
        );
        let mut severe_meta = Map::new();
        severe_meta.insert("severity".into(), Value::String("severe".into()));
        assert_eq!(
            weather_alert_color(Some("qweather"), "暴雨红色预警", "", &severe_meta, None,),
            Some(WeatherAlertColor::Red)
        );
    }

    #[test]
    fn normalizes_summary_boundary_matching_manager_contract() {
        let mut meta = Map::new();
        meta.insert("severity".into(), Value::String("severe".into()));
        let summary_input = RawNotificationSummary {
            items: vec![RawNotificationInput {
                id: Some("qweather:orange".into()),
                source: Some("qweather".into()),
                title: Some("强对流橙色预警".into()),
                message: Some("注意防范".into()),
                level: Some("critical".into()),
                unread: Some(true),
                created_at: Some(100),
                metadata: Some(meta),
                ..Default::default()
            }],
            latest: Some(RawLatestRef {
                id: Some("qweather:orange".into()),
            }),
            unread_count: Some(1),
            updated_at: Some(101),
        };

        let summary = normalize_notification_summary(&summary_input, 200);
        assert_eq!(summary.items[0].level, NotificationLevel::Warning);
        assert_eq!(summary.items[0].meta.get("alertColor").unwrap(), "yellow");
        assert_eq!(summary.items[0].body, "注意防范");
        assert_eq!(summary.latest.as_ref().unwrap(), &summary.items[0]);
        assert_eq!(summary.conversations.len(), 1);
        assert!(summary.conversations[0].conversation_key.is_none());
        assert_eq!(summary.conversations[0].update_count, 1);
        assert_eq!(summary.unread_count, 1);
        assert_eq!(summary.updated_at, 101);
    }
}
