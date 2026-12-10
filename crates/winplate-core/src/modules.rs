use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ModuleView {
    Dashboard,
    Detail,
    Floating,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusModule {
    pub schema_version: u32,
    pub id: &'static str,
    pub title: &'static str,
    pub section: Option<&'static str>,
    pub views: &'static [ModuleView],
    pub default_enabled: bool,
    pub default_order: u32,
    pub default_refresh_seconds: u32,
    pub min_refresh_seconds: u32,
    pub max_refresh_seconds: u32,
    pub configurable: bool,
}

pub const MODULES: [StatusModule; 7] = [
    StatusModule {
        schema_version: 1,
        id: "github",
        title: "GitHub",
        section: Some("GitHub"),
        views: &[
            ModuleView::Dashboard,
            ModuleView::Detail,
            ModuleView::Floating,
        ],
        default_enabled: true,
        default_order: 10,
        default_refresh_seconds: 300,
        min_refresh_seconds: 30,
        max_refresh_seconds: 3600,
        configurable: true,
    },
    StatusModule {
        schema_version: 1,
        id: "codex",
        title: "Agent",
        section: Some("Agent"),
        views: &[
            ModuleView::Dashboard,
            ModuleView::Detail,
            ModuleView::Floating,
        ],
        default_enabled: true,
        default_order: 20,
        default_refresh_seconds: 30,
        min_refresh_seconds: 15,
        max_refresh_seconds: 600,
        configurable: true,
    },
    StatusModule {
        schema_version: 1,
        id: "notifications",
        title: "通知",
        section: Some("Notifications"),
        views: &[ModuleView::Detail, ModuleView::Floating],
        default_enabled: true,
        default_order: 40,
        default_refresh_seconds: 60,
        min_refresh_seconds: 30,
        max_refresh_seconds: 1800,
        configurable: true,
    },
    StatusModule {
        schema_version: 1,
        id: "mail",
        title: "邮件",
        section: Some("Mail"),
        views: &[ModuleView::Detail],
        default_enabled: true,
        default_order: 30,
        default_refresh_seconds: 30,
        min_refresh_seconds: 15,
        max_refresh_seconds: 1800,
        configurable: true,
    },
    StatusModule {
        schema_version: 1,
        id: "weather",
        title: "天气",
        section: Some("QWeather"),
        views: &[
            ModuleView::Dashboard,
            ModuleView::Detail,
            ModuleView::Floating,
        ],
        default_enabled: true,
        default_order: 60,
        default_refresh_seconds: 600,
        min_refresh_seconds: 60,
        max_refresh_seconds: 3600,
        configurable: true,
    },
    StatusModule {
        schema_version: 1,
        id: "heart",
        title: "健康",
        section: Some("Heart"),
        views: &[
            ModuleView::Dashboard,
            ModuleView::Detail,
            ModuleView::Floating,
        ],
        default_enabled: true,
        default_order: 50,
        default_refresh_seconds: 60,
        min_refresh_seconds: 30,
        max_refresh_seconds: 3600,
        configurable: true,
    },
    StatusModule {
        schema_version: 1,
        id: "network",
        title: "Network",
        section: None,
        views: &[ModuleView::Floating],
        default_enabled: true,
        default_order: 70,
        default_refresh_seconds: 2,
        min_refresh_seconds: 1,
        max_refresh_seconds: 60,
        configurable: true,
    },
];

/// Looks up canonical module metadata by exact module ID.
pub fn get_module_meta(id: &str) -> Option<&'static StatusModule> {
    MODULES.iter().find(|module| module.id == id)
}

/// Returns all canonical modules sorted according to `order`, falling back to `defaultOrder`.
pub fn ordered_modules<S: AsRef<str>>(order: &[S]) -> Vec<&'static StatusModule> {
    let mut rank: HashMap<&str, usize> = HashMap::with_capacity(order.len());
    for (index, id) in order.iter().enumerate() {
        rank.insert(id.as_ref(), index);
    }
    let mut modules: Vec<&'static StatusModule> = MODULES.iter().collect();
    modules.sort_by_key(|module| {
        rank.get(module.id)
            .copied()
            .unwrap_or_else(|| order.len() + module.default_order as usize)
    });
    modules
}

/// Returns enabled modules that participate in `view`, ordered by `order` + `defaultOrder`.
pub fn modules_for_view<S: AsRef<str>>(
    view: ModuleView,
    order: &[S],
    enabled: &HashMap<String, bool>,
) -> Vec<&'static StatusModule> {
    ordered_modules(order)
        .into_iter()
        .filter(|module| module.views.contains(&view))
        .filter(|module| enabled.get(module.id).copied().unwrap_or(true))
        .collect()
}

/// Returns default module IDs sorted ascending by `defaultOrder`.
pub fn default_module_order() -> Vec<&'static str> {
    let mut modules: Vec<&'static StatusModule> = MODULES.iter().collect();
    modules.sort_by_key(|module| module.default_order);
    modules.into_iter().map(|module| module.id).collect()
}

/// Normalizes a configured module order list, keeping known unique IDs and appending missing ones.
pub fn normalize_module_order<S: AsRef<str>>(order: &[S]) -> Vec<String> {
    let known: HashSet<&'static str> = MODULES.iter().map(|module| module.id).collect();
    let mut seen: HashSet<&'static str> = HashSet::with_capacity(MODULES.len());
    let mut normalized = Vec::with_capacity(MODULES.len());

    for entry in order {
        let id = entry.as_ref();
        if let Some(&canonical) = known.get(id) {
            if seen.insert(canonical) {
                normalized.push(canonical.to_string());
            }
        }
    }
    for module in &MODULES {
        if seen.insert(module.id) {
            normalized.push(module.id.to_string());
        }
    }
    normalized
}

/// Clamps a refresh interval against a module's `[minRefreshSeconds, maxRefreshSeconds]`.
pub fn clamp_refresh_seconds(module: &StatusModule, value: Option<f64>, fallback: u32) -> u32 {
    let candidate = match value {
        Some(v) if v.is_finite() => v.round(),
        _ => fallback as f64,
    };
    let clamped = candidate
        .max(module.min_refresh_seconds as f64)
        .min(module.max_refresh_seconds as f64);
    clamped as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registers_each_module_with_complete_scheduling_contract() {
        let ids: Vec<&str> = MODULES.iter().map(|m| m.id).collect();
        assert_eq!(
            ids,
            vec![
                "github",
                "codex",
                "notifications",
                "mail",
                "weather",
                "heart",
                "network"
            ]
        );
        for module in &MODULES {
            assert_eq!(module.schema_version, 1);
            assert!(!module.title.is_empty());
            assert!(!module.views.is_empty());
            assert!(module.default_refresh_seconds >= module.min_refresh_seconds);
            assert!(module.default_refresh_seconds <= module.max_refresh_seconds);
            assert_eq!(get_module_meta(module.id), Some(module));
        }
    }

    #[test]
    fn filters_disabled_modules_and_respects_configured_order_per_view() {
        let order = ["weather", "codex", "github"];
        let mut enabled = HashMap::new();
        enabled.insert("codex".to_string(), false);

        let dashboard_ids: Vec<&str> = modules_for_view(ModuleView::Dashboard, &order, &enabled)
            .into_iter()
            .map(|m| m.id)
            .collect();
        assert_eq!(dashboard_ids, vec!["weather", "github", "heart"]);
        assert_eq!(ordered_modules(&order)[0].id, "weather");
    }

    #[test]
    fn presents_localized_titles_and_preserves_section_names() {
        let heart = get_module_meta("heart").unwrap();
        assert_eq!(heart.title, "健康");
        assert_eq!(heart.section, Some("Heart"));

        let titles: Vec<&str> = ["notifications", "mail", "weather", "heart"]
            .iter()
            .map(|id| get_module_meta(id).unwrap().title)
            .collect();
        assert_eq!(titles, vec!["通知", "邮件", "天气", "健康"]);
    }

    #[test]
    fn serializes_module_matching_status_module_v1_schema() {
        let network = get_module_meta("network").unwrap();
        let json = serde_json::to_value(network).unwrap();
        let obj = json.as_object().unwrap();
        assert_eq!(obj.len(), 11);
        assert_eq!(obj.get("schemaVersion").unwrap(), 1);
        assert!(obj.get("section").unwrap().is_null());
        assert_eq!(obj.get("views").unwrap(), &serde_json::json!(["floating"]));
    }

    #[test]
    fn normalizes_module_order_and_clamps_refresh_seconds() {
        assert_eq!(
            default_module_order(),
            vec![
                "github",
                "codex",
                "mail",
                "notifications",
                "heart",
                "weather",
                "network"
            ]
        );
        assert_eq!(
            normalize_module_order(&["weather", "unknown", "weather", "mail"]),
            vec![
                "weather",
                "mail",
                "github",
                "codex",
                "notifications",
                "heart",
                "network"
            ]
        );
        let codex = get_module_meta("codex").unwrap();
        assert_eq!(clamp_refresh_seconds(codex, Some(1.0), 30), 15);
        assert_eq!(clamp_refresh_seconds(codex, Some(9999.0), 30), 600);
        assert_eq!(clamp_refresh_seconds(codex, Some(f64::NAN), 30), 30);
    }
}
