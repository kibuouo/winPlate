use std::fmt;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use reqwest::header::{ACCEPT, AUTHORIZATION};
use serde_json::Value;
use winplate_core::usage::{UsageBalance, UsageSummary};

use crate::common::{now_millis, SingleFlight};

pub const DEFAULT_BASE_URL: &str = "https://api.deepseek.com";
pub const READ_TIMEOUT: Duration = Duration::from_secs(10);
pub const CACHE_TTL: Duration = Duration::from_secs(5 * 60);

/// Configuration passed into DeepSeek balance queries.
#[derive(Clone, Default)]
pub struct DeepSeekConfig {
    pub api_key: String,
    pub base_url: String,
}

impl fmt::Debug for DeepSeekConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeepSeekConfig")
            .field("has_api_key", &(!self.api_key.trim().is_empty()))
            .field("base_url", &self.base_url)
            .finish()
    }
}

impl DeepSeekConfig {
    pub fn new(api_key: impl Into<String>, base_url: impl Into<String>) -> Self {
        Self {
            api_key: api_key.into(),
            base_url: base_url.into(),
        }
    }
}

/// Trims and strips trailing slashes from a DeepSeek base URL, defaulting to [`DEFAULT_BASE_URL`].
pub fn normalize_base_url(value: &str) -> String {
    let trimmed = value.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        DEFAULT_BASE_URL.to_string()
    } else {
        trimmed.to_string()
    }
}

pub fn unavailable_usage(
    message: impl Into<String>,
    configured: bool,
    now_ms: i64,
) -> UsageSummary {
    UsageSummary {
        schema_version: 1,
        source: "deepseek-api".to_string(),
        status: if configured {
            "Unavailable".to_string()
        } else {
            "Unconfigured".to_string()
        },
        configured: Some(configured),
        available: Some(false),
        remaining_pct: None,
        used_pct: None,
        reset_text: None,
        reset_clock: None,
        updated_at: Some(now_ms),
        raw: Some(message.into()),
        windows: None,
        token_usage: None,
        balances: Some(Vec::new()),
    }
}

fn json_balance_str(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(s)) => {
            if s.is_empty() {
                "0".to_string()
            } else {
                s.clone()
            }
        }
        Some(Value::Number(n)) => n.to_string(),
        _ => "0".to_string(),
    }
}

/// Maps DeepSeek `/user/balance` JSON into a canonical `UsageSummary`.
pub fn parse_deep_seek_balance(payload: &Value, now_ms: i64) -> UsageSummary {
    let balances: Vec<UsageBalance> = payload
        .get("balance_infos")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let currency = item
                        .get("currency")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    if currency.is_empty() {
                        return None;
                    }
                    Some(UsageBalance {
                        currency,
                        total_balance: json_balance_str(item.get("total_balance")),
                        granted_balance: json_balance_str(item.get("granted_balance")),
                        topped_up_balance: json_balance_str(item.get("topped_up_balance")),
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    let is_available = payload
        .get("is_available")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let status = if balances.is_empty() {
        "Unavailable"
    } else if is_available {
        "Normal"
    } else {
        "Insufficient"
    };

    UsageSummary {
        schema_version: 1,
        source: "deepseek-api".to_string(),
        status: status.to_string(),
        configured: Some(true),
        available: Some(is_available),
        remaining_pct: None,
        used_pct: None,
        reset_text: None,
        reset_clock: None,
        updated_at: Some(now_ms),
        raw: Some(String::new()),
        windows: None,
        token_usage: None,
        balances: Some(balances),
    }
}

/// Executes a single uncached `GET {base_url}/user/balance` request with `Bearer <api_key>`.
pub async fn fetch_deep_seek_usage(
    client: &reqwest::Client,
    config: &DeepSeekConfig,
) -> UsageSummary {
    let api_key = config.api_key.trim();
    if api_key.is_empty() {
        return unavailable_usage("DeepSeek API Key is not configured", false, now_millis());
    }

    let endpoint = format!("{}/user/balance", normalize_base_url(&config.base_url));
    let response = match client
        .get(&endpoint)
        .timeout(READ_TIMEOUT)
        .header(ACCEPT, "application/json")
        .header(AUTHORIZATION, format!("Bearer {api_key}"))
        .send()
        .await
    {
        Ok(resp) => resp,
        Err(err) => {
            let msg = if err.is_timeout() {
                "Timed out reading DeepSeek balance".to_string()
            } else {
                err.without_url().to_string()
            };
            return unavailable_usage(msg, true, now_millis());
        }
    };

    if !response.status().is_success() {
        return unavailable_usage(
            format!(
                "DeepSeek balance request failed: HTTP {}",
                response.status().as_u16()
            ),
            true,
            now_millis(),
        );
    }

    match response.json::<Value>().await {
        Ok(payload) => parse_deep_seek_balance(&payload, now_millis()),
        Err(err) => unavailable_usage(err.without_url().to_string(), true, now_millis()),
    }
}

#[derive(Default)]
struct DeepSeekCache {
    cache_key: Option<(String, String)>,
    cached_usage: Option<UsageSummary>,
    cached_at: Option<Instant>,
}

/// Stateful DeepSeek balance monitor with 5-minute TTL cache and single-flight coalescing.
pub struct DeepSeekMonitor {
    client: reqwest::Client,
    cache: Mutex<DeepSeekCache>,
    flight: SingleFlight<UsageSummary>,
}

impl Default for DeepSeekMonitor {
    fn default() -> Self {
        Self::new()
    }
}

impl DeepSeekMonitor {
    pub fn new() -> Self {
        let client = reqwest::Client::builder()
            .timeout(READ_TIMEOUT)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            client,
            cache: Mutex::new(DeepSeekCache::default()),
            flight: SingleFlight::new(),
        }
    }

    pub fn with_client(client: reqwest::Client) -> Self {
        Self {
            client,
            cache: Mutex::new(DeepSeekCache::default()),
            flight: SingleFlight::new(),
        }
    }

    /// Reads DeepSeek balance using a 5-minute cache keyed by `(api_key, normalized_base_url)`.
    pub async fn read_usage(&self, config: &DeepSeekConfig, force: bool) -> UsageSummary {
        let key = (
            config.api_key.trim().to_string(),
            normalize_base_url(&config.base_url),
        );

        if !force {
            let guard = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            if guard.cache_key.as_ref() == Some(&key) {
                if let (Some(cached), Some(cached_at)) = (&guard.cached_usage, guard.cached_at) {
                    if cached_at.elapsed() < CACHE_TTL {
                        return cached.clone();
                    }
                }
            }
        }

        let cfg = config.clone();
        self.flight
            .run(|| async move {
                let usage = fetch_deep_seek_usage(&self.client, &cfg).await;
                let mut guard = self.cache.lock().unwrap_or_else(|e| e.into_inner());
                guard.cache_key = Some(key);
                guard.cached_at = Some(Instant::now());
                guard.cached_usage = Some(usage.clone());
                usage
            })
            .await
    }

    pub async fn clear_cache(&self) {
        let mut guard = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        *guard = DeepSeekCache::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn maps_deep_seek_balance_response_without_fake_quota() {
        let payload = serde_json::json!({
            "is_available": true,
            "balance_infos": [{
                "currency": "CNY",
                "total_balance": "110.00",
                "granted_balance": "10.00",
                "topped_up_balance": "100.00"
            }]
        });
        let usage = parse_deep_seek_balance(&payload, 123);

        assert_eq!(usage.available, Some(true));
        let balances = usage.balances.as_ref().unwrap();
        assert_eq!(balances[0].total_balance, "110.00");
        assert_eq!(balances[0].granted_balance, "10.00");
        assert_eq!(balances[0].topped_up_balance, "100.00");
        assert_eq!(usage.updated_at, Some(123));
        assert_eq!(usage.status, "Normal");
    }

    #[test]
    fn normalizes_configurable_base_url() {
        assert_eq!(
            normalize_base_url("https://api.deepseek.com///"),
            "https://api.deepseek.com"
        );
        assert_eq!(normalize_base_url("   "), DEFAULT_BASE_URL);
    }

    #[tokio::test]
    async fn does_not_issue_request_when_api_key_is_missing() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_bg = Arc::clone(&hits);

        let server = tokio::spawn(async move {
            while let Ok((_sock, _)) = listener.accept().await {
                hits_bg.fetch_add(1, Ordering::SeqCst);
            }
        });

        let client = reqwest::Client::new();
        let cfg = DeepSeekConfig::new("", format!("http://{addr}"));
        let usage = fetch_deep_seek_usage(&client, &cfg).await;

        server.abort();
        assert_eq!(hits.load(Ordering::SeqCst), 0);
        assert_eq!(usage.status, "Unconfigured");
        assert_eq!(usage.configured, Some(false));
    }

    #[tokio::test]
    async fn sends_api_key_only_in_authorization_header_and_caches() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let captured = Arc::new(Mutex::new(String::new()));
        let hits_bg = Arc::clone(&hits);
        let captured_bg = Arc::clone(&captured);

        let server = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                hits_bg.fetch_add(1, Ordering::SeqCst);
                let mut buf = [0u8; 4096];
                let n = socket.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).into_owned();
                *captured_bg.lock().unwrap() = req;

                let body = r#"{"is_available":false,"balance_infos":[]}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = socket.write_all(resp.as_bytes()).await;
            }
        });

        let monitor = DeepSeekMonitor::new();
        let cfg = DeepSeekConfig::new("secret-key", format!("http://{addr}/"));

        let usage = monitor.read_usage(&cfg, false).await;
        assert_eq!(usage.status, "Unavailable");
        assert_eq!(usage.configured, Some(true));

        // Second call within 5m uses cache
        let cached = monitor.read_usage(&cfg, false).await;
        assert_eq!(cached.status, "Unavailable");
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // Changing API key invalidates cache key cleanly
        let cfg2 = DeepSeekConfig::new("another-key", format!("http://{addr}/"));
        let _ = monitor.read_usage(&cfg2, false).await;
        assert_eq!(hits.load(Ordering::SeqCst), 2);

        let req_text = captured.lock().unwrap().clone();
        assert!(req_text.starts_with("GET /user/balance HTTP/1.1"));
        assert!(req_text
            .to_ascii_lowercase()
            .contains("authorization: bearer another-key"));

        server.abort();
    }

    #[tokio::test]
    async fn handles_insufficient_balance_and_http_errors() {
        let insufficient = parse_deep_seek_balance(
            &serde_json::json!({
                "is_available": false,
                "balance_infos": [{
                    "currency": "CNY",
                    "total_balance": "0.00",
                    "granted_balance": "0.00",
                    "topped_up_balance": "0.00"
                }]
            }),
            456,
        );
        assert_eq!(insufficient.status, "Insufficient");
        assert_eq!(insufficient.available, Some(false));

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            if let Ok((mut socket, _)) = listener.accept().await {
                let mut buf = [0u8; 2048];
                let _ = socket.read(&mut buf).await;
                let resp = "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                let _ = socket.write_all(resp.as_bytes()).await;
            }
        });

        let client = reqwest::Client::new();
        let cfg = DeepSeekConfig::new("secret-key", format!("http://{addr}"));
        let usage = fetch_deep_seek_usage(&client, &cfg).await;
        server.abort();

        assert_eq!(usage.status, "Unavailable");
        assert_eq!(usage.configured, Some(true));
        assert_eq!(
            usage.raw.as_deref(),
            Some("DeepSeek balance request failed: HTTP 500")
        );
    }
}
