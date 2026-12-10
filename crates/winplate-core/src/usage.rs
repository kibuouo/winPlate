use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageWindow {
    pub remaining_pct: Option<f64>,
    pub used_pct: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reset_text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reset_clock: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageWindows {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub five_hour: Option<UsageWindow>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seven_day: Option<UsageWindow>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageBalance {
    pub currency: String,
    pub total_balance: String,
    pub granted_balance: String,
    pub topped_up_balance: String,
}

/// Canonical usage summary matching `packages/shared-types/schemas/usage.v1.schema.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageSummary {
    pub schema_version: u32,
    pub source: String,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub configured: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub available: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remaining_pct: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub used_pct: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reset_text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reset_clock: Option<String>,
    pub updated_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub windows: Option<UsageWindows>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_usage: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub balances: Option<Vec<UsageBalance>>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serializes_usage_summary_matching_v1_schema() {
        let summary = UsageSummary {
            schema_version: 1,
            source: "codex-app-server".to_string(),
            status: "Normal".to_string(),
            configured: None,
            available: None,
            remaining_pct: Some(82.0),
            used_pct: Some(18.0),
            reset_text: Some("4h".to_string()),
            reset_clock: None,
            updated_at: Some(1_718_000_000_000),
            raw: None,
            windows: Some(UsageWindows {
                five_hour: Some(UsageWindow {
                    remaining_pct: Some(82.0),
                    used_pct: Some(18.0),
                    reset_text: Some("4h".to_string()),
                    reset_clock: Some("18:00".to_string()),
                }),
                seven_day: Some(UsageWindow {
                    remaining_pct: Some(64.0),
                    used_pct: Some(36.0),
                    reset_text: Some("6d".to_string()),
                    reset_clock: None,
                }),
            }),
            token_usage: None,
            balances: None,
        };

        let val = serde_json::to_value(&summary).unwrap();
        let obj = val.as_object().unwrap();
        assert_eq!(obj.get("schemaVersion").unwrap(), 1);
        assert_eq!(obj.get("source").unwrap(), "codex-app-server");
        assert_eq!(obj.get("status").unwrap(), "Normal");
        assert!(!obj.contains_key("raw"));
        assert!(!obj.contains_key("balances"));
    }
}
