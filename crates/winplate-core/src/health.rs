use chrono::{DateTime, NaiveDate, NaiveDateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use thiserror::Error;

pub const HEART_RATE_HISTORY_WINDOW_MS: i64 = 7 * 24 * 60 * 60 * 1000;
pub const DAY_WINDOW_MS: i64 = 24 * 60 * 60 * 1000;
pub const MAX_HEART_RATE_HISTORY_POINTS: usize = 2048;
pub const SWIFT_REFERENCE_DATE_OFFSET_SECONDS: i64 = 978_307_200;
pub const MIN_HEART_RATE: f64 = 0.0;
pub const MAX_HEART_RATE: f64 = 300.0;
pub const CSV_HEADERS: [&str; 2] = ["采样时间", "心率 (BPM)"];

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum HealthError {
    #[error("{0} is required")]
    Required(String),
    #[error("{0} is invalid")]
    Invalid(String),
    #[error("heartRateSamples is invalid")]
    InvalidSamples,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HeartRatePoint {
    pub sample_at: String,
    pub heart_rate: f64,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RawHeartRatePoint {
    pub sample_at: Option<Value>,
    pub heart_rate_sample_at: Option<Value>,
    pub date: Option<Value>,
    pub heart_rate: Option<Value>,
    pub bpm: Option<Value>,
    pub value: Option<Value>,
}

impl From<HeartRatePoint> for RawHeartRatePoint {
    fn from(point: HeartRatePoint) -> Self {
        Self {
            sample_at: Some(Value::String(point.sample_at)),
            heart_rate: serde_json::Number::from_f64(point.heart_rate).map(Value::Number),
            ..Default::default()
        }
    }
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HeartRateSnapshotInput {
    pub heart_rate_samples: Option<Value>,
    pub heart_rate: Option<Value>,
    pub heart_rate_sample_at: Option<Value>,
    pub health_updated_at: Option<Value>,
    pub sent_at: Option<Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeartRateRangeConfig {
    pub key: &'static str,
    pub label: &'static str,
    pub window_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HeartRateStats {
    pub count: usize,
    pub average: f64,
    pub minimum: f64,
    pub maximum: f64,
}

fn parse_string_timestamp_ms(raw: &str) -> Option<i64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        return Some(dt.timestamp_millis());
    }
    for fmt in [
        "%Y-%m-%dT%H:%M:%S%.f%z",
        "%Y-%m-%dT%H:%M:%S%z",
        "%Y-%m-%d %H:%M:%S%.f%z",
        "%Y-%m-%d %H:%M:%S%z",
    ] {
        if let Ok(dt) = DateTime::parse_from_str(trimmed, fmt) {
            return Some(dt.timestamp_millis());
        }
    }
    for fmt in [
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S",
    ] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(trimmed, fmt) {
            return Some(naive.and_utc().timestamp_millis());
        }
    }
    if let Ok(date) = NaiveDate::parse_from_str(trimmed, "%Y-%m-%d") {
        if let Some(naive) = date.and_hms_opt(0, 0, 0) {
            return Some(naive.and_utc().timestamp_millis());
        }
    }
    None
}

/// Formats epoch milliseconds as an ISO-8601 UTC string with millisecond precision (`.000Z`).
pub fn format_iso_millis(timestamp_ms: i64) -> Option<String> {
    DateTime::<Utc>::from_timestamp_millis(timestamp_ms)
        .map(|dt| dt.to_rfc3339_opts(SecondsFormat::Millis, true))
}

/// Parses an ISO-8601 string, Unix milliseconds (`>= 10_000_000_000`), or Swift Reference Date seconds.
pub fn parse_health_timestamp(value: &Value) -> Option<i64> {
    match value {
        Value::Null => None,
        Value::Number(num) => {
            let n = num.as_f64()?;
            if !n.is_finite() {
                return None;
            }
            let ms = if n < 10_000_000_000.0 {
                (n + SWIFT_REFERENCE_DATE_OFFSET_SECONDS as f64) * 1000.0
            } else {
                n
            };
            if ms.is_finite() {
                Some(ms.round() as i64)
            } else {
                None
            }
        }
        Value::String(s) => {
            if s.is_empty() {
                None
            } else {
                parse_string_timestamp_ms(s)
            }
        }
        _ => None,
    }
}

/// Parses and validates a health timestamp into canonical ISO-8601 `.000Z` format.
pub fn parse_health_date(
    value: Option<&Value>,
    field_name: &str,
    required: bool,
) -> Result<Option<String>, HealthError> {
    let is_empty = match value {
        None | Some(Value::Null) => true,
        Some(Value::String(s)) if s.is_empty() => true,
        _ => false,
    };
    if is_empty {
        if required {
            return Err(HealthError::Required(field_name.to_string()));
        }
        return Ok(None);
    }

    let val = value.expect("checked non-empty");
    let ts =
        parse_health_timestamp(val).ok_or_else(|| HealthError::Invalid(field_name.to_string()))?;
    let iso = format_iso_millis(ts).ok_or_else(|| HealthError::Invalid(field_name.to_string()))?;
    Ok(Some(iso))
}

/// Parses a heart-rate BPM reading within `[0, 300]`.
pub fn read_heart_rate(value: Option<&Value>) -> Option<f64> {
    let value = value?;
    let hr = match value {
        Value::Null => return None,
        Value::Number(num) => num.as_f64()?,
        Value::String(s) => {
            if s.is_empty() {
                return None;
            }
            s.trim().parse::<f64>().ok()?
        }
        _ => return None,
    };
    if !hr.is_finite() || !(MIN_HEART_RATE..=MAX_HEART_RATE).contains(&hr) {
        return None;
    }
    Some(hr)
}

fn first_present_value<'a>(candidates: &[Option<&'a Value>]) -> Option<&'a Value> {
    candidates
        .iter()
        .flatten()
        .copied()
        .find(|v| !matches!(v, Value::Null))
}

/// Normalizes, deduplicates by timestamp, prunes to 7 days, and caps at 2048 points.
pub fn normalize_heart_rate_history(
    points: &[RawHeartRatePoint],
    now_timestamp_ms: i64,
) -> Vec<HeartRatePoint> {
    let cutoff = now_timestamp_ms - HEART_RATE_HISTORY_WINDOW_MS;
    let mut by_sample_timestamp: BTreeMap<i64, HeartRatePoint> = BTreeMap::new();

    for point in points {
        let ts_val = first_present_value(&[
            point.sample_at.as_ref(),
            point.heart_rate_sample_at.as_ref(),
            point.date.as_ref(),
        ]);
        let hr_val = first_present_value(&[
            point.heart_rate.as_ref(),
            point.bpm.as_ref(),
            point.value.as_ref(),
        ]);

        let Some(ts) = ts_val.and_then(parse_health_timestamp) else {
            continue;
        };
        if ts < cutoff {
            continue;
        }
        let Some(heart_rate) = read_heart_rate(hr_val) else {
            continue;
        };
        let Some(sample_at) = format_iso_millis(ts) else {
            continue;
        };

        by_sample_timestamp.insert(
            ts,
            HeartRatePoint {
                sample_at,
                heart_rate,
            },
        );
    }

    let mut normalized: Vec<HeartRatePoint> = by_sample_timestamp.into_values().collect();
    if normalized.len() > MAX_HEART_RATE_HISTORY_POINTS {
        let excess = normalized.len() - MAX_HEART_RATE_HISTORY_POINTS;
        normalized.drain(..excess);
    }
    normalized
}

/// Validates and normalizes incoming `heartRateSamples` array from a health sync payload.
pub fn normalize_incoming_heart_rate_samples(
    samples: Option<&Value>,
) -> Result<Vec<HeartRatePoint>, HealthError> {
    match samples {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::String(s)) if s.is_empty() => return Ok(Vec::new()),
        Some(Value::Array(_)) => {}
        _ => return Err(HealthError::InvalidSamples),
    }

    let arr = samples.and_then(Value::as_array).expect("checked array");
    let start = arr.len().saturating_sub(MAX_HEART_RATE_HISTORY_POINTS);
    let mut normalized = Vec::with_capacity(arr.len() - start);

    for raw in &arr[start..] {
        let Ok(point) = serde_json::from_value::<RawHeartRatePoint>(raw.clone()) else {
            continue;
        };
        let ts_val = first_present_value(&[point.sample_at.as_ref(), point.date.as_ref()]);
        let Ok(Some(sample_at)) = parse_health_date(ts_val, "heartRateSamples.sampleAt", false)
        else {
            continue;
        };
        let hr_val = first_present_value(&[
            point.heart_rate.as_ref(),
            point.bpm.as_ref(),
            point.value.as_ref(),
        ]);
        let Some(heart_rate) = read_heart_rate(hr_val) else {
            continue;
        };
        normalized.push(HeartRatePoint {
            sample_at,
            heart_rate,
        });
    }

    Ok(normalized)
}

/// Merges existing heart-rate history with an incoming sync snapshot.
pub fn merge_heart_rate_history(
    history: &[HeartRatePoint],
    snapshot: &HeartRateSnapshotInput,
    now_timestamp_ms: i64,
) -> Vec<HeartRatePoint> {
    let mut combined: Vec<RawHeartRatePoint> = history
        .iter()
        .cloned()
        .map(RawHeartRatePoint::from)
        .collect();
    let mut has_incoming = false;

    if let Some(Value::Array(samples)) = &snapshot.heart_rate_samples {
        for raw in samples {
            if let Ok(point) = serde_json::from_value::<RawHeartRatePoint>(raw.clone()) {
                combined.push(point);
                has_incoming = true;
            }
        }
    }

    if let Some(hr) = snapshot.heart_rate.as_ref().filter(|v| !v.is_null()) {
        let sample_at = first_present_value(&[
            snapshot.heart_rate_sample_at.as_ref(),
            snapshot.health_updated_at.as_ref(),
            snapshot.sent_at.as_ref(),
        ])
        .cloned();
        combined.push(RawHeartRatePoint {
            sample_at,
            heart_rate: Some(hr.clone()),
            ..Default::default()
        });
        has_incoming = true;
    }

    if !has_incoming {
        let existing: Vec<RawHeartRatePoint> = history
            .iter()
            .cloned()
            .map(RawHeartRatePoint::from)
            .collect();
        return normalize_heart_rate_history(&existing, now_timestamp_ms);
    }

    normalize_heart_rate_history(&combined, now_timestamp_ms)
}

/// Returns the chart range configuration for `"week"` (7 days) or `"day"` (24 hours).
pub fn heart_rate_range(range_key: &str) -> HeartRateRangeConfig {
    if range_key == "week" {
        HeartRateRangeConfig {
            key: "week",
            label: "7 天",
            window_ms: HEART_RATE_HISTORY_WINDOW_MS,
        }
    } else {
        HeartRateRangeConfig {
            key: "day",
            label: "24 小时",
            window_ms: DAY_WINDOW_MS,
        }
    }
}

/// Filters heart-rate history points for `"day"` or `"week"` chart windows.
pub fn filter_heart_rate_history(
    points: &[RawHeartRatePoint],
    range: &str,
    now_timestamp_ms: i64,
) -> Vec<HeartRatePoint> {
    let range_config = heart_rate_range(range);
    let start = now_timestamp_ms - range_config.window_ms;
    let end = now_timestamp_ms + 60 * 1000;

    normalize_heart_rate_history(points, now_timestamp_ms)
        .into_iter()
        .filter(|point| {
            parse_string_timestamp_ms(&point.sample_at).is_some_and(|ts| ts >= start && ts <= end)
        })
        .collect()
}

/// Computes count, average, minimum, and maximum BPM over a slice of samples.
pub fn heart_rate_stats(samples: &[HeartRatePoint]) -> Option<HeartRateStats> {
    let values: Vec<f64> = samples
        .iter()
        .map(|point| point.heart_rate)
        .filter(|v| v.is_finite())
        .collect();
    if values.is_empty() {
        return None;
    }

    let count = values.len();
    let sum: f64 = values.iter().sum();
    let minimum = values.iter().copied().fold(f64::INFINITY, f64::min);
    let maximum = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);

    Some(HeartRateStats {
        count,
        average: sum / count as f64,
        minimum,
        maximum,
    })
}

/// Escapes a CSV field per RFC 4180 when it contains quotes, commas, or newlines.
pub fn escape_csv_field(value: &str) -> String {
    if value.contains(['"', ',', '\r', '\n']) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_string()
    }
}

/// Formats an export timestamp for filenames (`YYYY-MM-DDTHH-MM-SS-MMMZ`), or `"unknown-time"`.
pub fn format_export_timestamp(timestamp_ms: Option<i64>) -> String {
    match timestamp_ms.and_then(format_iso_millis) {
        Some(iso) => iso.replace([':', '.'], "-"),
        None => "unknown-time".to_string(),
    }
}

/// Builds the localized CSV export filename for `"day"` (`24h`) or `"week"` (`7d`).
pub fn build_heart_rate_export_filename(range_key: &str, exported_at_ms: Option<i64>) -> String {
    let range_label = if range_key == "week" { "7d" } else { "24h" };
    format!(
        "winplate-heart-rate-{range_label}-{}.csv",
        format_export_timestamp(exported_at_ms)
    )
}

/// Builds a CRLF-delimited CSV export with Chinese header comment and rounded BPM values.
pub fn build_heart_rate_csv(samples: &[HeartRatePoint], range_label: &str) -> String {
    let rows: Vec<[String; 2]> = samples
        .iter()
        .filter_map(|sample| {
            let sample_at = sample.sample_at.trim();
            if sample_at.is_empty() || !sample.heart_rate.is_finite() {
                return None;
            }
            let bpm = sample.heart_rate.round() as i64;
            Some([sample_at.to_string(), bpm.to_string()])
        })
        .collect();

    let mut lines = Vec::with_capacity(rows.len() + 2);
    lines.push(format!(
        "# WinPlate 心率导出 · {range_label} · {} 条采样",
        rows.len()
    ));
    lines.push(
        CSV_HEADERS
            .iter()
            .map(|header| escape_csv_field(header))
            .collect::<Vec<_>>()
            .join(","),
    );
    for row in rows {
        lines.push(
            row.iter()
                .map(|field| escape_csv_field(field))
                .collect::<Vec<_>>()
                .join(","),
        );
    }

    format!("{}\r\n", lines.join("\r\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_iso_unix_ms_and_swift_reference_date_seconds() {
        let iso = "2026-08-07T01:00:00.000Z";
        let unix_ms = parse_string_timestamp_ms(iso).unwrap();
        let swift_seconds = (unix_ms as f64) / 1000.0 - SWIFT_REFERENCE_DATE_OFFSET_SECONDS as f64;

        assert_eq!(
            parse_health_date(Some(&json!(iso)), "sampleAt", false).unwrap(),
            Some(iso.to_string())
        );
        assert_eq!(
            parse_health_date(Some(&json!(unix_ms)), "sampleAt", false).unwrap(),
            Some(iso.to_string())
        );
        assert_eq!(
            parse_health_date(Some(&json!(swift_seconds)), "sampleAt", false).unwrap(),
            Some(iso.to_string())
        );
        assert_eq!(parse_health_timestamp(&json!(iso)), Some(unix_ms));
        assert_eq!(
            parse_health_date(Some(&Value::Null), "sampleAt", false).unwrap(),
            None
        );
        assert_eq!(
            parse_health_date(Some(&Value::Null), "sentAt", true)
                .unwrap_err()
                .to_string(),
            "sentAt is required"
        );
        assert_eq!(
            parse_health_date(Some(&json!("not-a-date")), "sentAt", false)
                .unwrap_err()
                .to_string(),
            "sentAt is invalid"
        );
    }

    #[test]
    fn normalizes_deduplicates_and_prunes_heart_rate_history() {
        let now = parse_string_timestamp_ms("2026-08-08T00:00:00.000Z").unwrap();
        let raw_points = vec![
            RawHeartRatePoint {
                sample_at: Some(json!("2026-08-07T00:00:00.000Z")),
                heart_rate: Some(json!(76)),
                ..Default::default()
            },
            RawHeartRatePoint {
                sample_at: Some(json!("2026-08-07T01:00:00.000Z")),
                heart_rate: Some(json!(82)),
                ..Default::default()
            },
            RawHeartRatePoint {
                sample_at: Some(json!("2026-08-07T01:00:00.000Z")),
                bpm: Some(json!(84)),
                ..Default::default()
            },
            RawHeartRatePoint {
                sample_at: Some(json!("2026-07-30T00:00:00.000Z")),
                heart_rate: Some(json!(60)),
                ..Default::default()
            },
            RawHeartRatePoint {
                sample_at: Some(json!("2026-08-07T02:00:00.000Z")),
                heart_rate: Some(json!(400)),
                ..Default::default()
            },
        ];

        let history = normalize_heart_rate_history(&raw_points, now);
        assert_eq!(
            history,
            vec![
                HeartRatePoint {
                    sample_at: "2026-08-07T00:00:00.000Z".into(),
                    heart_rate: 76.0,
                },
                HeartRatePoint {
                    sample_at: "2026-08-07T01:00:00.000Z".into(),
                    heart_rate: 84.0,
                },
            ]
        );
        assert_eq!(HEART_RATE_HISTORY_WINDOW_MS, 7 * 24 * 60 * 60 * 1000);
        assert_eq!(MAX_HEART_RATE_HISTORY_POINTS, 2048);
    }

    #[test]
    fn merges_snapshot_series_and_latest_sample() {
        let now = parse_string_timestamp_ms("2026-08-08T00:00:00.000Z").unwrap();
        let samples = json!([
            { "sampleAt": "2026-08-07T22:00:00.000Z", "heartRate": 72 },
            { "sampleAt": "2026-08-07T23:00:00.000Z", "bpm": 80 },
            { "sampleAt": "2026-08-07T23:50:00.000Z", "heartRate": 90 }
        ]);
        let parsed_incoming = normalize_incoming_heart_rate_samples(Some(&samples)).unwrap();
        let bpms: Vec<f64> = parsed_incoming.iter().map(|p| p.heart_rate).collect();
        assert_eq!(bpms, vec![72.0, 80.0, 90.0]);

        let snapshot = HeartRateSnapshotInput {
            heart_rate: Some(json!(90)),
            heart_rate_sample_at: Some(json!("2026-08-07T23:50:00.000Z")),
            heart_rate_samples: Some(samples),
            ..Default::default()
        };
        assert_eq!(
            merge_heart_rate_history(&[], &snapshot, now),
            vec![
                HeartRatePoint {
                    sample_at: "2026-08-07T22:00:00.000Z".into(),
                    heart_rate: 72.0,
                },
                HeartRatePoint {
                    sample_at: "2026-08-07T23:00:00.000Z".into(),
                    heart_rate: 80.0,
                },
                HeartRatePoint {
                    sample_at: "2026-08-07T23:50:00.000Z".into(),
                    heart_rate: 90.0,
                },
            ]
        );
    }

    #[test]
    fn caps_history_at_2048_points_keeping_newest() {
        let now = parse_string_timestamp_ms("2026-08-08T00:00:00.000Z").unwrap();
        let raw_points: Vec<RawHeartRatePoint> = (0..2500)
            .map(|i| RawHeartRatePoint {
                sample_at: Some(json!(now - (2500 - i) * 1_000)),
                heart_rate: Some(json!(60 + (i % 40))),
                ..Default::default()
            })
            .collect();

        let history = normalize_heart_rate_history(&raw_points, now);
        assert_eq!(history.len(), MAX_HEART_RATE_HISTORY_POINTS);
        assert_eq!(
            history.last().unwrap().sample_at,
            format_iso_millis(now - 1_000).unwrap()
        );
    }

    #[test]
    fn filters_chart_window_and_computes_stats() {
        let now = parse_string_timestamp_ms("2026-08-08T00:00:00.000Z").unwrap();
        let points = vec![
            HeartRatePoint {
                sample_at: "2026-08-06T12:00:00.000Z".into(),
                heart_rate: 70.0,
            },
            HeartRatePoint {
                sample_at: "2026-08-07T12:00:00.000Z".into(),
                heart_rate: 80.0,
            },
            HeartRatePoint {
                sample_at: "2026-08-07T18:00:00.000Z".into(),
                heart_rate: 90.0,
            },
        ];
        let raw: Vec<RawHeartRatePoint> = points.iter().cloned().map(Into::into).collect();

        assert_eq!(heart_rate_range("week").label, "7 天");
        let day_rates: Vec<f64> = filter_heart_rate_history(&raw, "day", now)
            .into_iter()
            .map(|p| p.heart_rate)
            .collect();
        assert_eq!(day_rates, vec![80.0, 90.0]);

        assert_eq!(
            heart_rate_stats(&points),
            Some(HeartRateStats {
                count: 3,
                average: 80.0,
                minimum: 70.0,
                maximum: 90.0,
            })
        );
        assert_eq!(heart_rate_stats(&[]), None);
    }

    #[test]
    fn builds_csv_export_and_filename() {
        let csv = build_heart_rate_csv(
            &[
                HeartRatePoint {
                    sample_at: "2026-08-16T04:00:00.000Z".into(),
                    heart_rate: 72.4,
                },
                HeartRatePoint {
                    sample_at: "".into(),
                    heart_rate: 90.0,
                },
            ],
            "7 天",
        );

        assert!(csv.starts_with("# WinPlate 心率导出 · 7 天 · 1 条采样\r\n"));
        assert!(csv.contains("采样时间,心率 (BPM)\r\n"));
        assert!(csv.contains("2026-08-16T04:00:00.000Z,72\r\n"));

        let export_ms = parse_string_timestamp_ms("2026-08-16T05:30:00.000Z");
        assert_eq!(
            build_heart_rate_export_filename("week", export_ms),
            "winplate-heart-rate-7d-2026-08-16T05-30-00-000Z.csv"
        );
    }
}
