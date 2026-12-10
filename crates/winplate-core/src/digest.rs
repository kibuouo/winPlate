use crate::notification::{
    core_failure_re, fold_notification_conversations, severe_system_re, task_failure_re,
    weather_alert_color, Notification, FOUR_HOURS_MS,
};
use crate::taxonomy::{
    canonical_alert_color, weather_display_severity, DisplaySeverity, NotificationLevel,
    NotificationSource, WeatherAlertColor,
};
use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::OnceLock;

static DIGEST_FAILURE_RE: OnceLock<Regex> = OnceLock::new();

fn digest_failure_re() -> &'static Regex {
    DIGEST_FAILURE_RE.get_or_init(|| Regex::new(r"(?i)失败|错误|异常|failed|error").unwrap())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DigestGroupDefinition {
    pub key: &'static str,
    pub label: &'static str,
    pub sources: &'static [NotificationSource],
}

pub const GROUPS: [DigestGroupDefinition; 6] = [
    DigestGroupDefinition {
        key: "weather",
        label: "Weather",
        sources: &[NotificationSource::QWeather],
    },
    DigestGroupDefinition {
        key: "codex-work",
        label: "Codex",
        sources: &[NotificationSource::Codex],
    },
    DigestGroupDefinition {
        key: "chatgpt-chat",
        label: "ChatGPT",
        sources: &[NotificationSource::ChatGpt],
    },
    DigestGroupDefinition {
        key: "mail",
        label: "Mail",
        sources: &[NotificationSource::Mail],
    },
    DigestGroupDefinition {
        key: "github",
        label: "GitHub",
        sources: &[NotificationSource::GitHub],
    },
    DigestGroupDefinition {
        key: "system",
        label: "系统",
        sources: &[NotificationSource::System],
    },
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DigestPriority {
    Critical,
    High,
    Normal,
    Low,
    None,
}

impl DigestPriority {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Critical => "critical",
            Self::High => "high",
            Self::Normal => "normal",
            Self::Low => "low",
            Self::None => "none",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DigestGroup {
    pub key: String,
    pub label: String,
    pub count: usize,
    pub unread_count: usize,
    pub priority: DigestPriority,
    pub severity: DisplaySeverity,
    pub summary: String,
    pub source_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalDigest {
    pub title: String,
    pub headline: String,
    pub summary: String,
    pub priority: DigestPriority,
    pub severity: DisplaySeverity,
    pub category: String,
    pub icon_key: String,
    pub primary_source: NotificationSource,
    pub alert_color: Option<WeatherAlertColor>,
    pub unread_count: usize,
    pub groups: Vec<DigestGroup>,
    pub spoken_text: String,
    pub source_ids: Vec<String>,
}

fn priority_from_score(score: i64) -> DigestPriority {
    if score >= 400 {
        DigestPriority::Critical
    } else if score >= 300 {
        DigestPriority::High
    } else if score >= 200 {
        DigestPriority::Normal
    } else {
        DigestPriority::Low
    }
}

/// Computes the display severity (`info | warning | danger`) for a notification.
pub fn severity_for_notification(item: &Notification) -> DisplaySeverity {
    // Prefer API-authored severity when present so clients share one rule set.
    if let Some(provided) = item.severity {
        return provided;
    }

    let content = format!("{} {}", item.title, item.body);
    if item.source == NotificationSource::QWeather {
        if item
            .meta
            .get("lifecycle")
            .and_then(|v| v.as_str())
            .is_some_and(|lc| lc == "resolved")
        {
            return DisplaySeverity::Info;
        }
        let inferred_color = weather_alert_color(
            Some(item.source.as_str()),
            &item.title,
            &item.body,
            &item.meta,
            None,
        );
        if let Some(weather_sev) = inferred_color.and_then(weather_display_severity) {
            return weather_sev;
        }
        return match item.level {
            NotificationLevel::Critical => DisplaySeverity::Danger,
            NotificationLevel::Warning => DisplaySeverity::Warning,
            _ => DisplaySeverity::Info,
        };
    }

    if core_failure_re().is_match(&content) {
        return DisplaySeverity::Danger;
    }
    if item.source == NotificationSource::Mail {
        return DisplaySeverity::Info;
    }
    if matches!(
        item.source,
        NotificationSource::Codex | NotificationSource::ChatGpt
    ) {
        return if task_failure_re().is_match(&content) {
            DisplaySeverity::Warning
        } else {
            DisplaySeverity::Info
        };
    }
    if item.source == NotificationSource::System {
        if item.level == NotificationLevel::Critical || severe_system_re().is_match(&content) {
            return DisplaySeverity::Danger;
        }
        if item.level == NotificationLevel::Warning || task_failure_re().is_match(&content) {
            return DisplaySeverity::Warning;
        }
        return DisplaySeverity::Info;
    }

    match item.level {
        NotificationLevel::Critical => DisplaySeverity::Danger,
        NotificationLevel::Warning => DisplaySeverity::Warning,
        _ => DisplaySeverity::Info,
    }
}

/// Returns the highest semantic display severity across a list of severities.
pub fn highest_severity_values(severities: &[DisplaySeverity]) -> DisplaySeverity {
    severities
        .iter()
        .copied()
        .max_by_key(|s| s.rank())
        .unwrap_or(DisplaySeverity::Info)
}

/// Returns the highest semantic display severity across a slice of notifications.
pub fn highest_severity(items: &[&Notification]) -> DisplaySeverity {
    items
        .iter()
        .map(|item| severity_for_notification(item))
        .max_by_key(|s| s.rank())
        .unwrap_or(DisplaySeverity::Info)
}

/// Scores a notification for digest ranking and group priority.
pub fn score_notification(item: &Notification, now: i64) -> i64 {
    let mut score: i64 = match item.level {
        NotificationLevel::Critical => 400,
        NotificationLevel::Warning => 300,
        NotificationLevel::Info => 200,
        NotificationLevel::Success => 100,
    };

    let lifecycle = item.meta.get("lifecycle").and_then(|v| v.as_str());
    if item.source == NotificationSource::QWeather && lifecycle == Some("resolved") {
        score = 80;
    } else if item.source == NotificationSource::QWeather && lifecycle == Some("upgraded") {
        score += 160;
    } else if item.source == NotificationSource::QWeather {
        score += 80;
    }

    if matches!(
        item.source,
        NotificationSource::Codex | NotificationSource::ChatGpt
    ) {
        let combined = format!("{} {}", item.title, item.body);
        if digest_failure_re().is_match(&combined) {
            score += 90;
        }
    }

    if item.source == NotificationSource::Mail && item.unread {
        score += 30;
    }

    if now - item.created_at < 10 * 60_000 {
        score += 20;
    }

    score
}

/// Deduplicates notifications by `{source}:{dedupeKey || id}`, keeping the newest `createdAt`.
pub fn dedupe_notifications(items: &[Notification]) -> Vec<Notification> {
    let mut deduped: Vec<Notification> = Vec::with_capacity(items.len());
    let mut index_by_key: HashMap<String, usize> = HashMap::with_capacity(items.len());

    for item in items {
        let dedupe_part = if item.dedupe_key.is_empty() {
            item.id.as_str()
        } else {
            item.dedupe_key.as_str()
        };
        let key = format!("{}:{dedupe_part}", item.source.as_str());
        if let Some(&idx) = index_by_key.get(&key) {
            if item.created_at >= deduped[idx].created_at {
                deduped[idx] = item.clone();
            }
        } else {
            index_by_key.insert(key, deduped.len());
            deduped.push(item.clone());
        }
    }

    deduped
}

fn group_for_source(source: NotificationSource) -> &'static DigestGroupDefinition {
    GROUPS
        .iter()
        .find(|group| group.sources.contains(&source))
        .unwrap_or(&GROUPS[GROUPS.len() - 1])
}

/// Maps a notification source to its digest category key (`weather`, `codex-work`, `chatgpt-chat`, `mail`, `github`, `system`).
pub fn category_for_source(source: NotificationSource) -> &'static str {
    group_for_source(source).key
}

/// Extracts the canonical `alertColor` from `item.meta` if valid.
pub fn weather_alert_color_from_meta(item: &Notification) -> Option<WeatherAlertColor> {
    let raw = item.meta.get("alertColor").and_then(|v| v.as_str())?;
    let lower = raw.to_ascii_lowercase();
    WeatherAlertColor::from_canonical_str(&lower).or_else(|| canonical_alert_color(Some(&lower)))
}

fn group_summary(definition: &DigestGroupDefinition, items: &[&Notification]) -> String {
    let resolved_weather = definition.key == "weather"
        && items.iter().all(|item| {
            item.meta
                .get("lifecycle")
                .and_then(|v| v.as_str())
                .is_some_and(|lc| lc == "resolved")
        });
    if resolved_weather {
        return format!("{} 条预警已解除，风险降低", items.len());
    }
    let unread = items.iter().filter(|item| item.unread).count();
    let top = items[0];
    if items.len() == 1 {
        return if !top.body.is_empty() {
            top.body.clone()
        } else {
            top.title.clone()
        };
    }
    let unread_part = if unread > 0 {
        format!("，{unread} 条未读")
    } else {
        String::new()
    };
    format!("{} 条动态{unread_part}；重点：{}", items.len(), top.title)
}

/// Builds priority-sorted digest groups for the given notifications.
pub fn build_groups(items: &[&Notification], now: i64) -> Vec<DigestGroup> {
    struct ScoredItem<'a> {
        item: &'a Notification,
        score: i64,
    }

    let mut grouped: HashMap<&'static str, Vec<ScoredItem<'_>>> = HashMap::new();
    for &item in items {
        let group = group_for_source(item.source);
        grouped.entry(group.key).or_default().push(ScoredItem {
            item,
            score: score_notification(item, now),
        });
    }

    let mut result: Vec<(i64, DigestGroup)> = Vec::new();
    for definition in &GROUPS {
        let Some(mut scored_group_items) = grouped.remove(definition.key) else {
            continue;
        };
        scored_group_items.sort_by(|a, b| {
            b.score
                .cmp(&a.score)
                .then_with(|| b.item.created_at.cmp(&a.item.created_at))
        });
        let top_score = scored_group_items[0].score;
        let group_items: Vec<&Notification> = scored_group_items.iter().map(|s| s.item).collect();
        let digest_group = DigestGroup {
            key: definition.key.to_string(),
            label: definition.label.to_string(),
            count: group_items.len(),
            unread_count: group_items.iter().filter(|i| i.unread).count(),
            priority: priority_from_score(top_score),
            severity: highest_severity(&group_items),
            summary: group_summary(definition, &group_items),
            source_ids: group_items.iter().map(|i| i.id.clone()).collect(),
        };
        result.push((top_score, digest_group));
    }

    result.sort_by_key(|a| std::cmp::Reverse(a.0));
    result.into_iter().map(|(_, group)| group).collect()
}

fn local_headline(items: &[&Notification]) -> &'static str {
    if items.is_empty() {
        return "暂无新通知";
    }
    let top = items[0];
    let lifecycle = top.meta.get("lifecycle").and_then(|v| v.as_str());
    if top.source == NotificationSource::QWeather && lifecycle == Some("resolved") {
        return "天气预警已解除，风险降低";
    }
    if top.source == NotificationSource::QWeather && lifecycle == Some("upgraded") {
        return "天气预警升级，请注意防范";
    }
    if top.source == NotificationSource::QWeather {
        return "有新的天气预警需要关注";
    }
    let combined = format!("{} {}", top.title, top.body);
    if top.source == NotificationSource::Codex && digest_failure_re().is_match(&combined) {
        return "开发任务出现异常，需要检查";
    }
    if top.source == NotificationSource::ChatGpt && digest_failure_re().is_match(&combined) {
        return "ChatGPT 任务出现异常，需要检查";
    }
    if top.source == NotificationSource::Codex {
        return "开发任务有新进展";
    }
    if top.source == NotificationSource::ChatGpt {
        return "ChatGPT 任务有新进展";
    }
    if top.source == NotificationSource::Mail {
        return "有新邮件需要查看";
    }
    if top.source == NotificationSource::GitHub {
        return "GitHub 有新的动态";
    }
    "系统状态有新的变化"
}

/// Builds the localized Chinese notification digest over folded, deduplicated unread items.
pub fn create_local_digest(raw_items: &[Notification], now: i64) -> LocalDigest {
    let folded: Vec<Notification> = fold_notification_conversations(raw_items, FOUR_HOURS_MS)
        .into_iter()
        .map(|conv| conv.latest)
        .collect();
    let mut items = dedupe_notifications(&folded);
    items.sort_by(|a, b| {
        score_notification(b, now)
            .cmp(&score_notification(a, now))
            .then_with(|| b.created_at.cmp(&a.created_at))
    });

    let unread_items: Vec<&Notification> = items.iter().filter(|item| item.unread).collect();
    if unread_items.is_empty() {
        return LocalDigest {
            title: "暂无新通知".to_string(),
            headline: "暂无新通知".to_string(),
            summary: "当前没有需要关注的新通知。".to_string(),
            priority: DigestPriority::None,
            severity: DisplaySeverity::Info,
            category: "system".to_string(),
            icon_key: "bell".to_string(),
            primary_source: NotificationSource::System,
            alert_color: None,
            unread_count: 0,
            groups: Vec::new(),
            spoken_text: "当前没有需要关注的新通知。".to_string(),
            source_ids: Vec::new(),
        };
    }

    let groups = build_groups(&unread_items, now);
    let headline = local_headline(&unread_items).to_string();
    let summary = groups
        .iter()
        .map(|group| format!("{}：{}", group.label, group.summary))
        .collect::<Vec<_>>()
        .join("；");
    let top_score = score_notification(unread_items[0], now);

    LocalDigest {
        title: headline.clone(),
        headline: headline.clone(),
        summary: summary.clone(),
        priority: priority_from_score(top_score),
        severity: highest_severity(&unread_items),
        category: category_for_source(unread_items[0].source).to_string(),
        icon_key: "bell".to_string(),
        primary_source: unread_items[0].source,
        alert_color: weather_alert_color_from_meta(unread_items[0]),
        unread_count: unread_items.len(),
        groups,
        spoken_text: format!("{headline}。{summary}"),
        source_ids: unread_items.iter().map(|item| item.id.clone()).collect(),
    }
}

fn meta_field_for_hash(item: &Notification, key: &str) -> String {
    match item.meta.get(key) {
        Some(serde_json::Value::String(s)) => s.clone(),
        Some(serde_json::Value::Number(n)) => n.to_string(),
        Some(serde_json::Value::Bool(b)) => b.to_string(),
        _ => String::new(),
    }
}

/// Computes the deterministic SHA-256 digest hash matching JS `digestEngine.digestHash`.
pub fn digest_hash(items: &[Notification]) -> String {
    let payload = items
        .iter()
        .map(|item| {
            [
                item.id.as_str(),
                item.source.as_str(),
                item.kind.as_str(),
                item.title.as_str(),
                item.body.as_str(),
                item.level.as_str(),
                &item.created_at.to_string(),
                if item.unread { "true" } else { "false" },
                item.dedupe_key.as_str(),
                &meta_field_for_hash(item, "lifecycle"),
                &meta_field_for_hash(item, "alertColor"),
            ]
            .join("\u{001f}")
        })
        .collect::<Vec<_>>()
        .join("\u{001e}");

    let digest = Sha256::digest(payload.as_bytes());
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notification::{normalize_raw_notification, RawNotificationInput};
    use serde_json::{Map, Value};
    use std::collections::HashSet;

    fn norm(
        source: &str,
        title: &str,
        level: Option<&str>,
        metadata: Option<Map<String, Value>>,
    ) -> Notification {
        normalize_raw_notification(
            &RawNotificationInput {
                source: Some(source.into()),
                title: Some(title.into()),
                level: level.map(str::to_string),
                metadata,
                ..Default::default()
            },
            1_000,
        )
    }

    #[test]
    fn weather_resolution_is_decreased_risk_never_high_risk() {
        let resolved = normalize_raw_notification(
            &RawNotificationInput {
                id: Some("qweather:a1".into()),
                source: Some("qweather".into()),
                title: Some("暴雨红色预警解除".into()),
                message: Some("本轮强降雨过程结束".into()),
                level: Some("critical".into()),
                unread: Some(true),
                created_at: Some(200),
                ..Default::default()
            },
            300,
        );
        let digest = create_local_digest(std::slice::from_ref(&resolved), 300);
        assert_eq!(resolved.kind, "weather-alert-resolved");
        assert_eq!(resolved.level, NotificationLevel::Success);
        assert_eq!(resolved.meta.get("riskDelta").unwrap(), "decreased");
        assert_eq!(digest.priority, DigestPriority::Low);
        assert_eq!(digest.severity, DisplaySeverity::Info);
        assert!(digest.headline.contains("解除") || digest.headline.contains("风险降低"));
        assert!(!digest.headline.contains("高危") && !digest.headline.contains("紧急"));
    }

    #[test]
    fn maps_source_semantics_to_requested_severity_tiers() {
        assert_eq!(
            severity_for_notification(&norm("qweather", "暴雨红色预警", None, None)),
            DisplaySeverity::Danger
        );
        assert_eq!(
            severity_for_notification(&norm("qweather", "暴雨橙色预警", None, None)),
            DisplaySeverity::Warning
        );
        assert_eq!(
            severity_for_notification(&norm("qweather", "高温黄色预警", None, None)),
            DisplaySeverity::Warning
        );
        assert_eq!(
            severity_for_notification(&norm("qweather", "大风蓝色预警", None, None)),
            DisplaySeverity::Info
        );
        assert_eq!(
            severity_for_notification(&norm("qweather", "天气转多云", None, None)),
            DisplaySeverity::Info
        );

        let mut orange_meta = Map::new();
        orange_meta.insert("severity".into(), Value::String("orange".into()));
        orange_meta.insert("lifecycle".into(), Value::String("issued".into()));
        assert_eq!(
            severity_for_notification(&norm(
                "qweather",
                "暴雨橙色预警",
                Some("warning"),
                Some(orange_meta)
            )),
            DisplaySeverity::Warning
        );

        let mut severe_meta = Map::new();
        severe_meta.insert("severity".into(), Value::String("severe".into()));
        severe_meta.insert("lifecycle".into(), Value::String("issued".into()));
        assert_eq!(
            severity_for_notification(&norm(
                "qweather",
                "高温橙色预警",
                Some("critical"),
                Some(severe_meta.clone())
            )),
            DisplaySeverity::Warning
        );

        // Direct Notification without normalization
        let direct_severe = Notification {
            schema_version: 1,
            id: "qw:1".into(),
            source: NotificationSource::QWeather,
            source_id: "1".into(),
            kind: "weather-alert".into(),
            title: "高温预警".into(),
            body: "".into(),
            level: NotificationLevel::Critical,
            severity: None,
            created_at: 100,
            unread: true,
            dedupe_key: "qw:1".into(),
            meta: severe_meta,
            actions: vec![],
        };
        assert_eq!(
            severity_for_notification(&direct_severe),
            DisplaySeverity::Warning
        );

        let mut minor_meta = Map::new();
        minor_meta.insert("severity".into(), Value::String("minor".into()));
        minor_meta.insert("lifecycle".into(), Value::String("issued".into()));
        let direct_minor = Notification {
            title: "大风预警".into(),
            level: NotificationLevel::Warning,
            meta: minor_meta,
            ..direct_severe.clone()
        };
        assert_eq!(
            severity_for_notification(&direct_minor),
            DisplaySeverity::Info
        );

        assert_eq!(
            severity_for_notification(&norm("mail", "新邮件：Launch", None, None)),
            DisplaySeverity::Info
        );
        assert_eq!(
            severity_for_notification(&norm("codex", "Codex 任务完成", None, None)),
            DisplaySeverity::Info
        );
        assert_eq!(
            severity_for_notification(&norm("chatgpt", "ChatGPT 任务完成", None, None)),
            DisplaySeverity::Info
        );
        assert_eq!(
            severity_for_notification(&norm("codex", "Codex 任务失败", None, None)),
            DisplaySeverity::Warning
        );
        assert_eq!(
            severity_for_notification(&norm("chatgpt", "ChatGPT 任务失败", None, None)),
            DisplaySeverity::Warning
        );
        assert_eq!(
            severity_for_notification(&norm("system", "系统发生严重错误", None, None)),
            DisplaySeverity::Danger
        );
        assert_eq!(
            severity_for_notification(&norm("system", "API 连续失败", None, None)),
            DisplaySeverity::Danger
        );
        assert_eq!(
            severity_for_notification(&norm("system", "核心模块不可用", None, None)),
            DisplaySeverity::Danger
        );
    }

    #[test]
    fn prefers_api_authored_severity_over_local_heuristics() {
        let authored = Notification {
            schema_version: 1,
            id: "qw:authored".into(),
            source: NotificationSource::QWeather,
            source_id: "authored".into(),
            kind: "weather-alert".into(),
            title: "暴雨红色预警".into(),
            body: "".into(),
            level: NotificationLevel::Critical,
            severity: Some(DisplaySeverity::Warning),
            created_at: 100,
            unread: true,
            dedupe_key: "qw:authored".into(),
            meta: Map::new(),
            actions: vec![],
        };
        assert_eq!(
            severity_for_notification(&authored),
            DisplaySeverity::Warning
        );

        let mut meta = Map::new();
        meta.insert("lifecycle".into(), Value::String("resolved".into()));
        meta.insert("severity".into(), Value::String("red".into()));
        let normalized = normalize_raw_notification(
            &RawNotificationInput {
                id: Some("qweather:a1".into()),
                source: Some("qweather".into()),
                title: Some("暴雨红色预警解除".into()),
                message: Some("本轮强降雨过程结束".into()),
                level: Some("success".into()),
                severity: Some("info".into()),
                metadata: Some(meta),
                unread: Some(true),
                created_at: Some(200),
                ..Default::default()
            },
            300,
        );
        assert_eq!(normalized.severity, Some(DisplaySeverity::Info));
        assert_eq!(normalized.meta.get("lifecycle").unwrap(), "resolved");
        assert_eq!(
            severity_for_notification(&normalized),
            DisplaySeverity::Info
        );
    }

    #[test]
    fn aggregates_highest_semantic_severity_and_unread_count() {
        assert_eq!(
            highest_severity_values(&[DisplaySeverity::Info, DisplaySeverity::Warning]),
            DisplaySeverity::Warning
        );
        assert_eq!(
            highest_severity_values(&[
                DisplaySeverity::Warning,
                DisplaySeverity::Danger,
                DisplaySeverity::Info
            ]),
            DisplaySeverity::Danger
        );

        let mail = normalize_raw_notification(
            &RawNotificationInput {
                id: Some("mail:1".into()),
                source: Some("mail".into()),
                title: Some("新邮件".into()),
                created_at: Some(2),
                unread: Some(true),
                dedupe_key: Some("mail:1".into()),
                level: Some("info".into()),
                ..Default::default()
            },
            3,
        );
        let mut weather_meta = Map::new();
        weather_meta.insert("lifecycle".into(), Value::String("issued".into()));
        let weather = normalize_raw_notification(
            &RawNotificationInput {
                id: Some("weather:1".into()),
                source: Some("qweather".into()),
                title: Some("暴雨红色预警".into()),
                created_at: Some(1),
                unread: Some(true),
                dedupe_key: Some("weather:1".into()),
                level: Some("critical".into()),
                meta: Some(weather_meta),
                ..Default::default()
            },
            3,
        );
        let digest = create_local_digest(&[mail, weather], 3);
        assert_eq!(digest.severity, DisplaySeverity::Danger);
        assert_eq!(digest.unread_count, 2);
    }

    #[test]
    fn newly_issued_orange_alert_is_not_misclassified_as_upgraded() {
        let issued = normalize_raw_notification(
            &RawNotificationInput {
                id: Some("qweather:a2".into()),
                source: Some("qweather".into()),
                title: Some("发布暴雨橙色预警".into()),
                level: Some("critical".into()),
                unread: Some(true),
                created_at: Some(200),
                ..Default::default()
            },
            300,
        );
        assert_eq!(issued.meta.get("lifecycle").unwrap(), "issued");
        assert_eq!(
            create_local_digest(&[issued], 300).headline,
            "有新的天气预警需要关注"
        );
    }

    #[test]
    fn preserves_qweather_alert_color_for_renderer() {
        let mut meta = Map::new();
        meta.insert("severity".into(), Value::String("yellow".into()));
        let weather = normalize_raw_notification(
            &RawNotificationInput {
                id: Some("qweather:yellow".into()),
                source: Some("qweather".into()),
                title: Some("暴雨预警".into()),
                level: Some("warning".into()),
                unread: Some(true),
                created_at: Some(200),
                metadata: Some(meta),
                ..Default::default()
            },
            300,
        );
        assert_eq!(weather.meta.get("severity").unwrap(), "yellow");
        assert_eq!(
            create_local_digest(std::slice::from_ref(&weather), 300).alert_color,
            Some(WeatherAlertColor::Yellow)
        );

        let mut resolved_weather = weather;
        resolved_weather.level = NotificationLevel::Success;
        resolved_weather
            .meta
            .insert("lifecycle".into(), Value::String("resolved".into()));
        resolved_weather
            .meta
            .insert("alertColor".into(), Value::String("green".into()));
        assert_eq!(
            create_local_digest(&[resolved_weather], 300).alert_color,
            Some(WeatherAlertColor::Green)
        );
    }

    #[test]
    fn normalizes_qweather_alert_colors_into_tiers() {
        let cases = [
            ("red", "red", NotificationLevel::Critical),
            ("orange", "yellow", NotificationLevel::Warning),
            ("yellow", "yellow", NotificationLevel::Warning),
            ("blue", "blue", NotificationLevel::Info),
            ("green", "green", NotificationLevel::Success),
        ];
        for (sev, expected_color, expected_level) in cases {
            let mut meta = Map::new();
            meta.insert("severity".into(), Value::String(sev.into()));
            let item = normalize_raw_notification(
                &RawNotificationInput {
                    id: Some(format!("qweather:{sev}")),
                    source: Some("qweather".into()),
                    title: Some(format!("{sev} alert")),
                    level: Some("critical".into()),
                    unread: Some(true),
                    metadata: Some(meta),
                    ..Default::default()
                },
                1000,
            );
            assert_eq!(item.meta.get("alertColor").unwrap(), expected_color);
            assert_eq!(item.level, expected_level);
        }

        let mail = norm("mail", "New mail", Some("critical"), None);
        assert_eq!(mail.meta.get("alertColor").unwrap(), "blue");
        assert_eq!(mail.level, NotificationLevel::Info);

        assert_eq!(
            norm("codex", "Done", Some("success"), None)
                .meta
                .get("alertColor")
                .unwrap(),
            "green"
        );
        assert_eq!(
            norm("chatgpt", "Reply", Some("info"), None)
                .meta
                .get("alertColor")
                .unwrap(),
            "green"
        );
        assert_eq!(
            norm("system", "Failure", Some("warning"), None)
                .meta
                .get("alertColor")
                .unwrap(),
            "yellow"
        );
    }

    #[test]
    fn deduplicates_and_builds_groups_and_folds_codex_conversations() {
        let values = vec![
            normalize_raw_notification(
                &RawNotificationInput {
                    id: Some("1".into()),
                    source: Some("codex".into()),
                    title: Some("old".into()),
                    created_at: Some(1),
                    unread: Some(true),
                    dedupe_key: Some("task".into()),
                    level: Some("info".into()),
                    ..Default::default()
                },
                10,
            ),
            normalize_raw_notification(
                &RawNotificationInput {
                    id: Some("2".into()),
                    source: Some("codex".into()),
                    title: Some("done".into()),
                    created_at: Some(2),
                    unread: Some(true),
                    dedupe_key: Some("task".into()),
                    level: Some("success".into()),
                    ..Default::default()
                },
                10,
            ),
            normalize_raw_notification(
                &RawNotificationInput {
                    id: Some("3".into()),
                    source: Some("chatgpt".into()),
                    title: Some("chat reply".into()),
                    created_at: Some(3),
                    unread: Some(true),
                    dedupe_key: Some("chat".into()),
                    level: Some("info".into()),
                    ..Default::default()
                },
                10,
            ),
            normalize_raw_notification(
                &RawNotificationInput {
                    id: Some("4".into()),
                    source: Some("github".into()),
                    title: Some("PR review".into()),
                    created_at: Some(4),
                    unread: Some(true),
                    dedupe_key: Some("pr".into()),
                    level: Some("info".into()),
                    ..Default::default()
                },
                10,
            ),
        ];

        let deduped_ids: Vec<String> = dedupe_notifications(&values)
            .into_iter()
            .map(|item| item.id)
            .collect();
        assert_eq!(deduped_ids, vec!["2", "3", "4"]);

        let digest = create_local_digest(&values, 10);
        let group_labels: HashSet<&str> = digest.groups.iter().map(|g| g.label.as_str()).collect();
        assert_eq!(group_labels, HashSet::from(["Codex", "ChatGPT", "GitHub"]));
        let source_ids: HashSet<&str> = digest.source_ids.iter().map(String::as_str).collect();
        assert_eq!(source_ids, HashSet::from(["2", "3", "4"]));

        // Conversation folding inside digest counts 1 unread conversation for multiple Codex replies
        let codex_replies = vec![
            normalize_raw_notification(
                &RawNotificationInput {
                    id: Some("codex:1".into()),
                    source: Some("codex".into()),
                    title: Some("精简测试".into()),
                    body: Some("first".into()),
                    level: Some("info".into()),
                    unread: Some(true),
                    created_at: Some(1_000),
                    ..Default::default()
                },
                3_000,
            ),
            normalize_raw_notification(
                &RawNotificationInput {
                    id: Some("codex:2".into()),
                    source: Some("codex".into()),
                    title: Some("精简测试".into()),
                    body: Some("latest".into()),
                    level: Some("success".into()),
                    unread: Some(true),
                    created_at: Some(2_000),
                    ..Default::default()
                },
                3_000,
            ),
        ];
        let conv_digest = create_local_digest(&codex_replies, 3_000);
        assert_eq!(conv_digest.unread_count, 1);
        assert_eq!(conv_digest.source_ids, vec!["codex:2"]);
    }

    #[test]
    fn groups_unknown_external_source_under_system_and_handles_empty_unread() {
        let external = normalize_raw_notification(
            &RawNotificationInput {
                id: Some("vendor:1".into()),
                source: Some("vendor-alerts".into()),
                title: Some("Vendor alert".into()),
                unread: Some(true),
                ..Default::default()
            },
            2_000,
        );
        let mail = normalize_raw_notification(
            &RawNotificationInput {
                id: Some("email:1".into()),
                source: Some("email".into()),
                title: Some("Mail".into()),
                unread: Some(true),
                ..Default::default()
            },
            2_000,
        );
        let digest = create_local_digest(&[mail, external], 2_000);
        let keys: Vec<&str> = digest.groups.iter().map(|g| g.key.as_str()).collect();
        assert_eq!(keys, vec!["mail", "system"]);

        let read_only = normalize_raw_notification(
            &RawNotificationInput {
                id: Some("mail:1".into()),
                source: Some("mail".into()),
                title: Some("新邮件".into()),
                created_at: Some(2),
                unread: Some(false),
                dedupe_key: Some("mail:1".into()),
                ..Default::default()
            },
            3,
        );
        let empty_digest = create_local_digest(&[read_only], 3);
        assert_eq!(empty_digest.unread_count, 0);
        assert_eq!(empty_digest.headline, "暂无新通知");
        assert_eq!(empty_digest.summary, "当前没有需要关注的新通知。");
        assert!(empty_digest.groups.is_empty());
        assert!(empty_digest.source_ids.is_empty());
        assert_eq!(empty_digest.priority, DigestPriority::None);
        assert!(empty_digest.alert_color.is_none());
    }

    #[test]
    fn computes_deterministic_sha256_digest_hash() {
        let empty = digest_hash(&[]);
        assert_eq!(
            empty,
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );

        let item = normalize_raw_notification(
            &RawNotificationInput {
                id: Some("mail:1".into()),
                source: Some("mail".into()),
                title: Some("Hello".into()),
                body: Some("World".into()),
                created_at: Some(1_718_000_000_000),
                unread: Some(true),
                dedupe_key: Some("mail:1".into()),
                ..Default::default()
            },
            1_718_000_000_000,
        );
        let h1 = digest_hash(std::slice::from_ref(&item));
        let h2 = digest_hash(&[item]);
        assert_eq!(h1.len(), 64);
        assert_eq!(h1, h2);
        assert_eq!(
            h1,
            "0b8db8e5d69954c46516a6bfa7388c133e356cb88c870f706a41446486c8ed49"
        );
    }
}
