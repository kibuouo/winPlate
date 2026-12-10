use std::collections::HashMap;

use chrono::{Days, Local, NaiveTime, TimeZone, Timelike};
use serde::{Deserialize, Serialize};

const HOUR_MS: i64 = 60 * 60 * 1000;

/// Single token usage sample prior to bucketing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TokenUsageEntry {
    pub date_ms: i64,
    pub tokens: u64,
}

/// One hourly or daily aggregated token usage bucket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenUsageBucket {
    pub start: i64,
    pub tokens: u64,
}

/// Aggregated 30-day hourly and daily token usage payload matching `agentTokenUsageAggregator.js`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenUsageSummary {
    pub available: bool,
    pub is_available: bool,
    pub hourly: Vec<TokenUsageBucket>,
    pub daily: Vec<TokenUsageBucket>,
    pub total_tokens: u64,
    pub hourly_total_tokens: u64,
    pub updated_at: i64,
}

/// Constructs an unavailable token usage summary with empty hourly and daily arrays.
pub fn unavailable_token_usage(now_ms: i64) -> TokenUsageSummary {
    TokenUsageSummary {
        available: false,
        is_available: false,
        hourly: Vec::new(),
        daily: Vec::new(),
        total_tokens: 0,
        hourly_total_tokens: 0,
        updated_at: now_ms,
    }
}

/// Truncates a Unix millisecond timestamp to the start of its local hour.
pub fn start_of_hour_ms(ms: i64) -> i64 {
    if let Some(dt) = Local.timestamp_millis_opt(ms).single() {
        let naive = dt.date_naive().and_hms_opt(dt.hour(), 0, 0);
        if let Some(naive_dt) = naive {
            if let Some(local_dt) = Local.from_local_datetime(&naive_dt).earliest() {
                return local_dt.timestamp_millis();
            }
        }
    }
    ms.div_euclid(HOUR_MS) * HOUR_MS
}

/// Truncates a Unix millisecond timestamp to local midnight (`00:00:00.000`).
pub fn start_of_day_ms(ms: i64) -> i64 {
    if let Some(dt) = Local.timestamp_millis_opt(ms).single() {
        let naive = dt.date_naive().and_time(NaiveTime::MIN);
        if let Some(local_dt) = Local.from_local_datetime(&naive).earliest() {
            return local_dt.timestamp_millis();
        }
    }
    const DAY_MS: i64 = 24 * HOUR_MS;
    ms.div_euclid(DAY_MS) * DAY_MS
}

/// Advances a local-midnight timestamp by one calendar day while handling DST boundaries.
fn next_day_ms(day_start_ms: i64) -> i64 {
    if let Some(dt) = Local.timestamp_millis_opt(day_start_ms).single() {
        if let Some(next_date) = dt.date_naive().succ_opt() {
            let naive = next_date.and_time(NaiveTime::MIN);
            if let Some(local_dt) = Local.from_local_datetime(&naive).earliest() {
                return local_dt.timestamp_millis();
            }
        }
    }
    day_start_ms + 24 * HOUR_MS
}

/// Computes local midnight `horizon_days` prior to `now_ms`.
pub fn earliest_day_cutoff_ms(now_ms: i64, horizon_days: u32) -> i64 {
    if let Some(dt) = Local.timestamp_millis_opt(now_ms).single() {
        if let Some(target_date) = dt
            .date_naive()
            .checked_sub_days(Days::new(u64::from(horizon_days)))
        {
            let naive = target_date.and_time(NaiveTime::MIN);
            if let Some(local_dt) = Local.from_local_datetime(&naive).earliest() {
                return local_dt.timestamp_millis();
            }
        }
    }
    start_of_day_ms(now_ms) - i64::from(horizon_days) * 24 * HOUR_MS
}

fn bucket_starts(is_hour: bool, first: i64, last: i64) -> Vec<i64> {
    let mut result = Vec::new();
    let mut cursor = first;
    while cursor <= last {
        result.push(cursor);
        let next = if is_hour {
            cursor.saturating_add(HOUR_MS)
        } else {
            next_day_ms(cursor)
        };
        if next <= cursor {
            break;
        }
        cursor = next;
    }
    result
}

/// Aggregates token usage entries into contiguous local hourly and daily buckets.
pub fn aggregate_token_usage(entries: &[TokenUsageEntry], now_ms: i64) -> TokenUsageSummary {
    if entries.is_empty() {
        return unavailable_token_usage(now_ms);
    }

    let first_entry_date = entries.iter().map(|e| e.date_ms).min().unwrap_or(now_ms);
    let last_entry_date = entries.iter().map(|e| e.date_ms).max().unwrap_or(now_ms);
    let last_visible_date = now_ms.max(last_entry_date);

    let first_hour = start_of_hour_ms(first_entry_date);
    let last_hour = start_of_hour_ms(last_visible_date);
    let first_day = start_of_day_ms(first_entry_date);
    let last_day = start_of_day_ms(last_visible_date);

    let hour_starts = bucket_starts(true, first_hour, last_hour);
    let day_starts = bucket_starts(false, first_day, last_day);

    let mut hourly_totals: HashMap<i64, u64> = hour_starts.iter().map(|&s| (s, 0)).collect();
    let mut daily_totals: HashMap<i64, u64> = day_starts.iter().map(|&s| (s, 0)).collect();

    for entry in entries {
        if entry.date_ms >= first_hour {
            let hour = start_of_hour_ms(entry.date_ms);
            if let Some(total) = hourly_totals.get_mut(&hour) {
                *total = total.saturating_add(entry.tokens);
            }
        }
        if entry.date_ms >= first_day {
            let day = start_of_day_ms(entry.date_ms);
            if let Some(total) = daily_totals.get_mut(&day) {
                *total = total.saturating_add(entry.tokens);
            }
        }
    }

    let hourly: Vec<TokenUsageBucket> = hour_starts
        .into_iter()
        .map(|start| TokenUsageBucket {
            start,
            tokens: hourly_totals.get(&start).copied().unwrap_or(0),
        })
        .collect();
    let daily: Vec<TokenUsageBucket> = day_starts
        .into_iter()
        .map(|start| TokenUsageBucket {
            start,
            tokens: daily_totals.get(&start).copied().unwrap_or(0),
        })
        .collect();

    let total_tokens = daily
        .iter()
        .map(|b| b.tokens)
        .fold(0u64, u64::saturating_add);
    let hourly_total_tokens = hourly
        .iter()
        .map(|b| b.tokens)
        .fold(0u64, u64::saturating_add);

    TokenUsageSummary {
        available: true,
        is_available: true,
        hourly,
        daily,
        total_tokens,
        hourly_total_tokens,
        updated_at: now_ms,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::parse_iso_ms;

    #[test]
    fn aggregates_entries_into_contiguous_hourly_and_daily_buckets() {
        let now = parse_iso_ms("2026-08-05T15:30:00").unwrap();
        let usage = aggregate_token_usage(
            &[
                TokenUsageEntry {
                    date_ms: parse_iso_ms("2026-08-04T23:15:00").unwrap(),
                    tokens: 250,
                },
                TokenUsageEntry {
                    date_ms: parse_iso_ms("2026-08-05T15:00:00").unwrap(),
                    tokens: 80,
                },
            ],
            now,
        );

        assert!(usage.available);
        assert!(usage.is_available);
        assert!(usage.hourly.len() >= 2);
        assert_eq!(usage.daily.len(), 2);
        assert_eq!(usage.hourly.first().unwrap().tokens, 250);
        assert_eq!(usage.hourly.last().unwrap().tokens, 80);
        assert_eq!(usage.total_tokens, 330);
        assert_eq!(usage.hourly_total_tokens, 330);
        assert_eq!(usage.updated_at, now);
    }

    #[test]
    fn returns_unavailable_when_there_are_no_entries() {
        let now = parse_iso_ms("2026-08-05T15:30:00").unwrap();
        let usage = aggregate_token_usage(&[], now);
        assert!(!usage.available);
        assert!(!usage.is_available);
        assert!(usage.hourly.is_empty());
        assert!(usage.daily.is_empty());
        assert_eq!(usage.total_tokens, 0);
        assert_eq!(usage.hourly_total_tokens, 0);
        assert_eq!(usage.updated_at, now);
    }
}
