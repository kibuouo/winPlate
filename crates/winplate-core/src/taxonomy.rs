use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;
use std::sync::OnceLock;

/// Canonical notification taxonomy JSON shared across JS, Python, Swift, and Rust.
pub const NOTIFICATION_TAXONOMY_JSON: &str =
    include_str!("../../../packages/shared-types/notification-taxonomy.v1.json");

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WeatherLifecycleTaxonomy {
    pub resolved_values: Vec<String>,
    pub upgraded_values: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WeatherTaxonomy {
    pub lifecycle: WeatherLifecycleTaxonomy,
    pub alert_colors: BTreeMap<String, Vec<String>>,
    pub alert_color_levels: BTreeMap<String, String>,
    pub alert_color_severities: BTreeMap<String, String>,
    pub title_cues: BTreeMap<String, Vec<String>>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct NotificationTaxonomy {
    pub schema_version: u32,
    pub unknown_source: String,
    pub canonical_sources: Vec<String>,
    pub source_aliases: BTreeMap<String, String>,
    pub levels: Vec<String>,
    pub weather: WeatherTaxonomy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum NotificationSource {
    #[serde(rename = "qweather")]
    QWeather,
    #[serde(rename = "codex")]
    Codex,
    #[serde(rename = "chatgpt")]
    ChatGpt,
    #[serde(rename = "github")]
    GitHub,
    #[serde(rename = "mail")]
    Mail,
    #[serde(rename = "system")]
    System,
    #[serde(rename = "external")]
    External,
}

impl NotificationSource {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::QWeather => "qweather",
            Self::Codex => "codex",
            Self::ChatGpt => "chatgpt",
            Self::GitHub => "github",
            Self::Mail => "mail",
            Self::System => "system",
            Self::External => "external",
        }
    }

    pub fn from_canonical_str(value: &str) -> Option<Self> {
        match value {
            "qweather" => Some(Self::QWeather),
            "codex" => Some(Self::Codex),
            "chatgpt" => Some(Self::ChatGpt),
            "github" => Some(Self::GitHub),
            "mail" => Some(Self::Mail),
            "system" => Some(Self::System),
            "external" => Some(Self::External),
            _ => None,
        }
    }
}

impl fmt::Display for NotificationSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for NotificationSource {
    type Err = ();

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(normalize_source(Some(s)))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NotificationLevel {
    Info,
    Success,
    Warning,
    Critical,
}

impl NotificationLevel {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Success => "success",
            Self::Warning => "warning",
            Self::Critical => "critical",
        }
    }

    pub fn from_canonical_str(value: &str) -> Option<Self> {
        match value {
            "info" => Some(Self::Info),
            "success" => Some(Self::Success),
            "warning" => Some(Self::Warning),
            "critical" => Some(Self::Critical),
            _ => None,
        }
    }
}

impl fmt::Display for NotificationLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DisplaySeverity {
    Info,
    Warning,
    Danger,
}

impl DisplaySeverity {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Warning => "warning",
            Self::Danger => "danger",
        }
    }

    pub const fn rank(self) -> u8 {
        match self {
            Self::Info => 0,
            Self::Warning => 1,
            Self::Danger => 2,
        }
    }

    pub fn from_canonical_str(value: &str) -> Option<Self> {
        match value {
            "info" => Some(Self::Info),
            "warning" => Some(Self::Warning),
            "danger" => Some(Self::Danger),
            _ => None,
        }
    }
}

impl fmt::Display for DisplaySeverity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WeatherAlertColor {
    Red,
    Yellow,
    Blue,
    Green,
}

impl WeatherAlertColor {
    pub const ALL: [Self; 4] = [Self::Red, Self::Yellow, Self::Blue, Self::Green];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Red => "red",
            Self::Yellow => "yellow",
            Self::Blue => "blue",
            Self::Green => "green",
        }
    }

    pub fn from_canonical_str(value: &str) -> Option<Self> {
        match value {
            "red" => Some(Self::Red),
            "yellow" => Some(Self::Yellow),
            "blue" => Some(Self::Blue),
            "green" => Some(Self::Green),
            _ => None,
        }
    }
}

impl fmt::Display for WeatherAlertColor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WeatherLifecycle {
    Issued,
    Upgraded,
    Resolved,
}

impl WeatherLifecycle {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Issued => "issued",
            Self::Upgraded => "upgraded",
            Self::Resolved => "resolved",
        }
    }
}

impl fmt::Display for WeatherLifecycle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

static TAXONOMY: OnceLock<NotificationTaxonomy> = OnceLock::new();
static ALERT_COLOR_ALIASES: OnceLock<BTreeMap<String, WeatherAlertColor>> = OnceLock::new();
static TITLE_CUE_PATTERNS: OnceLock<Vec<(WeatherAlertColor, Regex)>> = OnceLock::new();

/// Returns the parsed embedded notification taxonomy v1 contract.
pub fn notification_taxonomy() -> &'static NotificationTaxonomy {
    TAXONOMY.get_or_init(|| {
        let parsed: NotificationTaxonomy = serde_json::from_str(NOTIFICATION_TAXONOMY_JSON)
            .expect("embedded notification-taxonomy.v1.json must be valid JSON");
        assert_eq!(
            parsed.schema_version, 1,
            "notification taxonomy schemaVersion must be 1"
        );
        parsed
    })
}

fn alert_color_aliases() -> &'static BTreeMap<String, WeatherAlertColor> {
    ALERT_COLOR_ALIASES.get_or_init(|| {
        let mut map = BTreeMap::new();
        for (color_key, aliases) in &notification_taxonomy().weather.alert_colors {
            let normalized_key = color_key.trim().to_ascii_lowercase();
            if let Some(color) = WeatherAlertColor::from_canonical_str(&normalized_key) {
                map.insert(normalized_key, color);
                for alias in aliases {
                    map.insert(alias.trim().to_ascii_lowercase(), color);
                }
            }
        }
        map
    })
}

fn title_cue_patterns() -> &'static [(WeatherAlertColor, Regex)] {
    TITLE_CUE_PATTERNS.get_or_init(|| {
        let cues_map = &notification_taxonomy().weather.title_cues;
        let mut compiled = Vec::new();
        for color in WeatherAlertColor::ALL {
            if let Some(cues) = cues_map.get(color.as_str()) {
                let alternatives: Vec<String> = cues
                    .iter()
                    .map(|cue| cue.trim())
                    .filter(|cue| !cue.is_empty())
                    .map(regex::escape)
                    .collect();
                if !alternatives.is_empty() {
                    let pattern = format!("(?i){}", alternatives.join("|"));
                    let regex =
                        Regex::new(&pattern).expect("title cue regex from taxonomy must compile");
                    compiled.push((color, regex));
                }
            }
        }
        compiled
    })
}

/// Normalizes a notification source string using taxonomy `sourceAliases` and `unknownSource`.
pub fn normalize_source(value: Option<&str>) -> NotificationSource {
    let taxonomy = notification_taxonomy();
    let token = value.unwrap_or("").trim().to_ascii_lowercase();
    let mapped = taxonomy
        .source_aliases
        .get(&token)
        .map(String::as_str)
        .unwrap_or(taxonomy.unknown_source.as_str());
    NotificationSource::from_canonical_str(mapped).unwrap_or(NotificationSource::External)
}

/// Normalizes a storage notification level against taxonomy `levels`, defaulting to `"info"`.
pub fn normalize_level(value: Option<&str>) -> NotificationLevel {
    let token = value.unwrap_or("info").trim().to_ascii_lowercase();
    let taxonomy = notification_taxonomy();
    if taxonomy.levels.iter().any(|lvl| lvl == &token) {
        NotificationLevel::from_canonical_str(&token).unwrap_or(NotificationLevel::Info)
    } else {
        NotificationLevel::Info
    }
}

/// Normalizes an optional display severity (`"info" | "warning" | "danger"`).
pub fn normalize_severity(value: Option<&str>) -> Option<DisplaySeverity> {
    let token = value?.trim().to_ascii_lowercase();
    DisplaySeverity::from_canonical_str(&token)
}

/// Maps a raw weather color or severity alias token to its canonical alert color.
pub fn canonical_alert_color(value: Option<&str>) -> Option<WeatherAlertColor> {
    let token = value?.trim().to_ascii_lowercase();
    if token.is_empty() {
        return None;
    }
    alert_color_aliases().get(&token).copied()
}

/// Returns the storage notification level mapped to a canonical weather alert color.
pub fn weather_storage_level(color: WeatherAlertColor) -> Option<NotificationLevel> {
    notification_taxonomy()
        .weather
        .alert_color_levels
        .get(color.as_str())
        .and_then(|s| NotificationLevel::from_canonical_str(s))
}

/// Returns the display severity mapped to a canonical weather alert color.
pub fn weather_display_severity(color: WeatherAlertColor) -> Option<DisplaySeverity> {
    notification_taxonomy()
        .weather
        .alert_color_severities
        .get(color.as_str())
        .and_then(|s| DisplaySeverity::from_canonical_str(s))
}

/// Detects a canonical weather alert color from title/message text cues.
pub fn weather_color_from_title(content: &str) -> Option<WeatherAlertColor> {
    if content.trim().is_empty() {
        return None;
    }
    for (color, regex) in title_cue_patterns() {
        if regex.is_match(content) {
            return Some(*color);
        }
    }
    None
}

/// Returns true if an explicit lifecycle string represents a resolved weather alert.
pub fn is_resolved_lifecycle_value(value: &str) -> bool {
    let normalized = value.trim().to_ascii_lowercase();
    notification_taxonomy()
        .weather
        .lifecycle
        .resolved_values
        .iter()
        .any(|v| v == &normalized)
}

/// Returns true if an explicit lifecycle string represents an upgraded weather alert.
pub fn is_upgraded_lifecycle_value(value: &str) -> bool {
    let normalized = value.trim().to_ascii_lowercase();
    notification_taxonomy()
        .weather
        .lifecycle
        .upgraded_values
        .iter()
        .any(|v| v == &normalized)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_embedded_taxonomy_v1_contract() {
        let taxonomy = notification_taxonomy();
        assert_eq!(taxonomy.schema_version, 1);
        assert_eq!(taxonomy.unknown_source, "external");
        assert_eq!(
            taxonomy.canonical_sources,
            vec!["qweather", "codex", "chatgpt", "github", "mail", "system", "external"]
        );
        assert_eq!(
            taxonomy.levels,
            vec!["info", "success", "warning", "critical"]
        );
    }

    #[test]
    fn normalizes_source_aliases_and_unknown_sources() {
        assert_eq!(normalize_source(Some("email")), NotificationSource::Mail);
        assert_eq!(
            normalize_source(Some("openai")),
            NotificationSource::ChatGpt
        );
        assert_eq!(
            normalize_source(Some("weather")),
            NotificationSource::QWeather
        );
        assert_eq!(normalize_source(Some("local")), NotificationSource::System);
        assert_eq!(
            normalize_source(Some("external")),
            NotificationSource::External
        );
        assert_eq!(
            normalize_source(Some("vendor-alerts")),
            NotificationSource::External
        );
        assert_eq!(normalize_source(None), NotificationSource::External);
    }

    #[test]
    fn normalizes_levels_and_severities() {
        assert_eq!(normalize_level(Some("WARNING")), NotificationLevel::Warning);
        assert_eq!(
            normalize_level(Some("critical")),
            NotificationLevel::Critical
        );
        assert_eq!(normalize_level(Some("unknown")), NotificationLevel::Info);
        assert_eq!(normalize_level(None), NotificationLevel::Info);

        assert_eq!(
            normalize_severity(Some("danger")),
            Some(DisplaySeverity::Danger)
        );
        assert_eq!(
            normalize_severity(Some("WARNING")),
            Some(DisplaySeverity::Warning)
        );
        assert_eq!(normalize_severity(Some("extreme")), None);
    }

    #[test]
    fn maps_weather_alert_color_tokens_levels_and_severities() {
        assert_eq!(
            canonical_alert_color(Some("extreme")),
            Some(WeatherAlertColor::Red)
        );
        assert_eq!(
            canonical_alert_color(Some("red")),
            Some(WeatherAlertColor::Red)
        );
        assert_eq!(
            canonical_alert_color(Some("severe")),
            Some(WeatherAlertColor::Yellow)
        );
        assert_eq!(
            canonical_alert_color(Some("orange")),
            Some(WeatherAlertColor::Yellow)
        );
        assert_eq!(
            canonical_alert_color(Some("amber")),
            Some(WeatherAlertColor::Yellow)
        );
        assert_eq!(
            canonical_alert_color(Some("moderate")),
            Some(WeatherAlertColor::Yellow)
        );
        assert_eq!(
            canonical_alert_color(Some("yellow")),
            Some(WeatherAlertColor::Yellow)
        );
        assert_eq!(
            canonical_alert_color(Some("minor")),
            Some(WeatherAlertColor::Blue)
        );
        assert_eq!(
            canonical_alert_color(Some("blue")),
            Some(WeatherAlertColor::Blue)
        );
        assert_eq!(
            canonical_alert_color(Some("green")),
            Some(WeatherAlertColor::Green)
        );
        assert_eq!(
            canonical_alert_color(Some("white")),
            Some(WeatherAlertColor::Green)
        );
        assert_eq!(canonical_alert_color(Some("unknown")), None);

        assert_eq!(
            weather_storage_level(WeatherAlertColor::Yellow),
            Some(NotificationLevel::Warning)
        );
        assert_eq!(
            weather_display_severity(WeatherAlertColor::Red),
            Some(DisplaySeverity::Danger)
        );
        assert_eq!(
            weather_display_severity(WeatherAlertColor::Blue),
            Some(DisplaySeverity::Info)
        );
        assert_eq!(
            weather_display_severity(WeatherAlertColor::Yellow),
            Some(DisplaySeverity::Warning)
        );
    }
}
