use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use chrono::{DateTime, Datelike, NaiveDate, TimeZone, Utc};
use html_escape::decode_html_entities;
use regex::Regex;
use reqwest::Client;
use serde_json::{json, Map, Value};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tracing::warn;

use crate::config::{Clock, ConfigProvider};
use crate::db::Database;
use crate::error::LocalApiError;

pub const GITHUB_API_URL: &str = "https://api.github.com";
pub const GITHUB_CACHE_SECONDS: i64 = 300;
pub const GITHUB_CACHE_MS: i64 = GITHUB_CACHE_SECONDS * 1000;
pub const GITHUB_TIMEOUT_SECONDS: u64 = 4;

static PUBLIC_CONTRIB_TIP_RE: OnceLock<Regex> = OnceLock::new();
static PUBLIC_CONTRIB_COUNT_RE: OnceLock<Regex> = OnceLock::new();
static WHITESPACE_RE: OnceLock<Regex> = OnceLock::new();
static GITHUB_OWNER_RE: OnceLock<Regex> = OnceLock::new();
static GITHUB_REPO_RE: OnceLock<Regex> = OnceLock::new();
static CONTRIBUTION_DATE_RE: OnceLock<Regex> = OnceLock::new();
static CONTRIBUTION_MONTH_RE: OnceLock<Regex> = OnceLock::new();

fn public_contrib_tip_re() -> &'static Regex {
    PUBLIC_CONTRIB_TIP_RE.get_or_init(|| {
        Regex::new(
            r#"(?s)data-date="(?P<date>\d{4}-\d{2}-\d{2})"[^>]*></td>\s*<tool-tip[^>]*>(?P<label>.*?)</tool-tip>"#,
        )
        .expect("github contribution tooltip regex")
    })
}

fn public_contrib_count_re() -> &'static Regex {
    PUBLIC_CONTRIB_COUNT_RE
        .get_or_init(|| Regex::new(r"(\d+)\s+contributions?\s+on").expect("contrib count regex"))
}

fn whitespace_re() -> &'static Regex {
    WHITESPACE_RE.get_or_init(|| Regex::new(r"\s+").expect("whitespace regex"))
}

fn github_owner_re() -> &'static Regex {
    GITHUB_OWNER_RE.get_or_init(|| {
        Regex::new(r"^[A-Za-z0-9](?:[A-Za-z0-9-]{0,38})$").expect("github owner regex")
    })
}

fn github_repo_re() -> &'static Regex {
    GITHUB_REPO_RE
        .get_or_init(|| Regex::new(r"^[A-Za-z0-9._-]{1,100}$").expect("github repo regex"))
}

fn contribution_date_re() -> &'static Regex {
    CONTRIBUTION_DATE_RE
        .get_or_init(|| Regex::new(r"^\d{4}-\d{2}-\d{2}$").expect("contribution date regex"))
}

fn contribution_month_re() -> &'static Regex {
    CONTRIBUTION_MONTH_RE
        .get_or_init(|| Regex::new(r"^\d{4}-\d{2}$").expect("contribution month regex"))
}

pub fn parse_github_repository(raw: &str) -> Option<(&str, &str)> {
    let trimmed = raw.trim();
    let (owner, repo) = trimmed.split_once('/')?;
    if repo.contains('/') {
        return None;
    }
    if owner == "." || owner == ".." || repo == "." || repo == ".." {
        return None;
    }
    if !github_owner_re().is_match(owner) || !github_repo_re().is_match(repo) {
        return None;
    }
    Some((owner, repo))
}

#[derive(Debug, Clone)]
pub struct GitHubHttpResponse {
    pub status: u16,
    pub body: Vec<u8>,
}

#[derive(Debug, Clone)]
pub enum GitHubTransportError {
    Timeout(String),
    Network(String),
}

pub type BoxGitHubFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Transport abstraction allowing deterministic unit testing without live GitHub requests.
pub trait GitHubHttpTransport: Send + Sync {
    fn get<'a>(
        &'a self,
        url: &'a str,
        headers: &'a [(String, String)],
        timeout: Duration,
    ) -> BoxGitHubFuture<'a, Result<GitHubHttpResponse, GitHubTransportError>>;

    fn post_json<'a>(
        &'a self,
        url: &'a str,
        headers: &'a [(String, String)],
        body: &'a [u8],
        timeout: Duration,
    ) -> BoxGitHubFuture<'a, Result<GitHubHttpResponse, GitHubTransportError>>;
}

/// Live GitHub HTTP transport backed by `reqwest`.
#[derive(Debug, Clone)]
pub struct ReqwestGitHubTransport {
    client: Client,
}

impl ReqwestGitHubTransport {
    pub fn new() -> Result<Self, LocalApiError> {
        let client = Client::builder()
            .timeout(Duration::from_secs(GITHUB_TIMEOUT_SECONDS))
            .build()
            .map_err(|err| {
                LocalApiError::Internal(format!("Failed to build GitHub HTTP client: {err}"))
            })?;
        Ok(Self { client })
    }
}

impl Default for ReqwestGitHubTransport {
    fn default() -> Self {
        Self::new().unwrap_or_else(|_| Self {
            client: Client::new(),
        })
    }
}

impl GitHubHttpTransport for ReqwestGitHubTransport {
    fn get<'a>(
        &'a self,
        url: &'a str,
        headers: &'a [(String, String)],
        timeout: Duration,
    ) -> BoxGitHubFuture<'a, Result<GitHubHttpResponse, GitHubTransportError>> {
        Box::pin(async move {
            let mut req = self.client.get(url).timeout(timeout);
            for (k, v) in headers {
                req = req.header(k.as_str(), v.as_str());
            }
            let resp = req.send().await.map_err(|err| {
                if err.is_timeout() {
                    GitHubTransportError::Timeout(err.to_string())
                } else {
                    GitHubTransportError::Network(err.to_string())
                }
            })?;
            let status = resp.status().as_u16();
            let bytes = resp.bytes().await.map_err(|err| {
                if err.is_timeout() {
                    GitHubTransportError::Timeout(err.to_string())
                } else {
                    GitHubTransportError::Network(err.to_string())
                }
            })?;
            Ok(GitHubHttpResponse {
                status,
                body: bytes.to_vec(),
            })
        })
    }

    fn post_json<'a>(
        &'a self,
        url: &'a str,
        headers: &'a [(String, String)],
        body: &'a [u8],
        timeout: Duration,
    ) -> BoxGitHubFuture<'a, Result<GitHubHttpResponse, GitHubTransportError>> {
        Box::pin(async move {
            let mut req = self.client.post(url).timeout(timeout).body(body.to_vec());
            for (k, v) in headers {
                req = req.header(k.as_str(), v.as_str());
            }
            let resp = req.send().await.map_err(|err| {
                if err.is_timeout() {
                    GitHubTransportError::Timeout(err.to_string())
                } else {
                    GitHubTransportError::Network(err.to_string())
                }
            })?;
            let status = resp.status().as_u16();
            let bytes = resp.bytes().await.map_err(|err| {
                if err.is_timeout() {
                    GitHubTransportError::Timeout(err.to_string())
                } else {
                    GitHubTransportError::Network(err.to_string())
                }
            })?;
            Ok(GitHubHttpResponse {
                status,
                body: bytes.to_vec(),
            })
        })
    }
}

pub fn encode_uri_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(*byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

pub fn contribution_level(count: i64) -> i64 {
    if count <= 0 {
        0
    } else if count == 1 {
        1
    } else if count <= 3 {
        2
    } else if count <= 6 {
        3
    } else {
        4
    }
}

pub fn previous_month(year: i32, month: u32) -> (i32, u32) {
    if month == 1 {
        (year - 1, 12)
    } else {
        (year, month - 1)
    }
}

pub fn days_in_month(year: i32, month: u32) -> u32 {
    let (next_year, next_month) = if month == 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    };
    let start = NaiveDate::from_ymd_opt(year, month, 1).expect("valid start month");
    let next = NaiveDate::from_ymd_opt(next_year, next_month, 1).expect("valid next month");
    (next - start).num_days() as u32
}

pub fn contribution_window_start(now: DateTime<Utc>) -> DateTime<Utc> {
    let mut year = now.year();
    let mut month = now.month();
    for _ in 0..11 {
        (year, month) = previous_month(year, month);
    }
    Utc.with_ymd_and_hms(year, month, 1, 0, 0, 0)
        .single()
        .expect("valid contribution window start")
}

pub fn build_github_contribution_summary(
    contribution_days: &HashMap<String, i64>,
    now: DateTime<Utc>,
) -> Value {
    let mut daily_counts = vec![0i64; 30];
    let mut month_keys_desc: Vec<(String, NaiveDate)> = Vec::with_capacity(12);
    let mut monthly_counts: HashMap<String, Vec<i64>> = HashMap::new();
    let mut monthly_commits: HashMap<String, i64> = HashMap::new();

    let mut year = now.year();
    let mut month = now.month();
    for _ in 0..12 {
        let key = format!("{year:04}-{month:02}");
        let month_date = NaiveDate::from_ymd_opt(year, month, 1).expect("valid month date");
        let day_len = days_in_month(year, month) as usize;
        month_keys_desc.push((key.clone(), month_date));
        monthly_counts.insert(key.clone(), vec![0i64; day_len]);
        monthly_commits.insert(key, 0);
        (year, month) = previous_month(year, month);
    }

    let now_date = now.date_naive();
    for (date_text, &count) in contribution_days {
        let Some(created_date) = parse_contribution_date(date_text) else {
            continue;
        };
        let days_ago = (now_date - created_date).num_days();
        if (0..30).contains(&days_ago) {
            daily_counts[29 - days_ago as usize] = count;
        }
        let mkey = format!("{:04}-{:02}", created_date.year(), created_date.month());
        if let Some(counts) = monthly_counts.get_mut(&mkey) {
            let day_idx = (created_date.day() as usize).saturating_sub(1);
            if day_idx < counts.len() {
                counts[day_idx] = count;
            }
            if let Some(total) = monthly_commits.get_mut(&mkey) {
                *total += count;
            }
        }
    }

    let mut streak_days = 0i64;
    for &count in daily_counts.iter().rev() {
        if count == 0 {
            break;
        }
        streak_days += 1;
    }

    let mut contribution_months = Vec::with_capacity(12);
    for (key, month_date) in month_keys_desc.into_iter().rev() {
        let counts = monthly_counts.get(&key).cloned().unwrap_or_default();
        let levels: Vec<i64> = counts.iter().copied().map(contribution_level).collect();
        let commits = monthly_commits.get(&key).copied().unwrap_or(0);
        contribution_months.push(json!({
            "key": key,
            "label": month_date.format("%B %Y").to_string(),
            "commits": commits,
            "counts": counts,
            "levels": levels,
        }));
    }

    let commits_this_month = contribution_months
        .last()
        .and_then(|m| m.get("commits"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let levels_30d: Vec<i64> = daily_counts.into_iter().map(contribution_level).collect();

    json!({
        "commitsThisMonth": commits_this_month,
        "streakDays": streak_days,
        "contributions30d": levels_30d,
        "contributionMonth": now.format("%B").to_string(),
        "contributionMonths": contribution_months,
    })
}

pub fn map_github_commit_record(item: &Value, repository_name: &str) -> Option<Value> {
    let obj = item.as_object()?;
    let commit = obj.get("commit")?.as_object()?;
    let sha = obj.get("sha").and_then(Value::as_str)?.trim();
    if sha.is_empty() {
        return None;
    }
    let message = commit.get("message").and_then(Value::as_str)?;
    let title = message.lines().next().unwrap_or("").trim();
    if title.is_empty() {
        return None;
    }
    let commit_author = commit.get("author").and_then(Value::as_object);
    let github_author = obj.get("author").and_then(Value::as_object);
    let committed_at = commit_author
        .and_then(|a| a.get("date"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let url = obj.get("html_url").and_then(Value::as_str).unwrap_or("");
    let author = github_author
        .and_then(|a| a.get("login"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            commit_author
                .and_then(|a| a.get("name"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or("Unknown");
    Some(json!({
        "sha": sha,
        "message": title,
        "author": author,
        "committedAt": committed_at,
        "url": url,
        "repository": repository_name,
    }))
}

pub fn map_github_repository(repository: &Value) -> Option<Value> {
    let obj = repository.as_object()?;
    let name = obj.get("name").and_then(Value::as_str)?.trim();
    if name.is_empty() {
        return None;
    }
    let full_name = obj
        .get("full_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(name);
    let description = obj
        .get("description")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let language = obj
        .get("language")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Unknown");
    let stars = obj
        .get("stargazers_count")
        .and_then(Value::as_i64)
        .unwrap_or(0)
        .max(0);
    let forks = obj
        .get("forks_count")
        .and_then(Value::as_i64)
        .unwrap_or(0)
        .max(0);
    let url = obj.get("html_url").and_then(Value::as_str).unwrap_or("");
    let pushed_at = obj.get("pushed_at").and_then(Value::as_str).unwrap_or("");
    let is_private = obj.get("private").and_then(Value::as_bool).unwrap_or(false);
    let is_fork = obj.get("fork").and_then(Value::as_bool).unwrap_or(false);
    Some(json!({
        "name": name,
        "fullName": full_name,
        "description": description,
        "language": language,
        "stars": stars,
        "forks": forks,
        "url": url,
        "pushedAt": pushed_at,
        "isPrivate": is_private,
        "isFork": is_fork,
    }))
}

pub fn curated_github_repositories(repositories: &[Value]) -> Vec<Value> {
    let mut owned = Vec::new();
    let mut forks = Vec::new();
    for repository in repositories {
        let Some(mapped) = map_github_repository(repository) else {
            continue;
        };
        if mapped
            .get("isFork")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            forks.push(mapped);
        } else {
            owned.push(mapped);
        }
    }
    owned.extend(forks);
    owned.truncate(12);
    owned
}

pub fn github_failure_state(err_message: &str) -> (&'static str, &'static str) {
    let reason = err_message.split(':').next().unwrap_or("");
    match reason {
        "auth" => (
            "auth",
            "GitHub 身份验证不可用，当前显示最近一次成功同步的数据。",
        ),
        "rate-limit" => (
            "rate-limit",
            "GitHub 请求频率受限，当前显示最近一次成功同步的数据。",
        ),
        "slow" => ("slow", "GitHub 响应较慢，当前显示最近一次成功同步的数据。"),
        _ => (
            "unavailable",
            "GitHub 当前不可用，显示最近一次成功同步的数据。",
        ),
    }
}

fn github_unavailable_no_cache_message(reason: &str) -> &'static str {
    match reason {
        "auth" => "GitHub 身份验证不可用，且当前没有可回退的缓存数据。",
        "rate-limit" => "GitHub 请求频率受限，且当前没有可回退的缓存数据。",
        "slow" => "GitHub 响应较慢，且当前没有可回退的缓存数据。",
        _ => "GitHub 当前不可用，且当前没有可回退的缓存数据。",
    }
}

/// Service encapsulating GitHub REST, GraphQL, HTML contribution scraping, caching, and SQLite fallback.
#[derive(Clone)]
pub struct GitHubService {
    db: Database,
    config: Arc<dyn ConfigProvider>,
    clock: Arc<dyn Clock>,
    transport: Arc<dyn GitHubHttpTransport>,
    cache: Arc<Mutex<Option<(i64, Value)>>>,
}

impl GitHubService {
    pub fn new(
        db: Database,
        config: Arc<dyn ConfigProvider>,
        clock: Arc<dyn Clock>,
        transport: Arc<dyn GitHubHttpTransport>,
    ) -> Self {
        Self {
            db,
            config,
            clock,
            transport,
            cache: Arc::new(Mutex::new(None)),
        }
    }

    pub fn clear_cache(&self) {
        if let Ok(mut guard) = self.cache.lock() {
            *guard = None;
        }
    }

    fn github_token(&self) -> Option<String> {
        let settings = self.config.effective_service_settings();
        let trimmed = settings.github_token.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    }

    fn now_utc(&self) -> DateTime<Utc> {
        Utc.timestamp_millis_opt(self.clock.now_ms())
            .single()
            .unwrap_or_else(Utc::now)
    }

    pub async fn github_request(&self, path: &str) -> Result<Value, String> {
        let mut headers = vec![
            (
                "Accept".to_string(),
                "application/vnd.github+json".to_string(),
            ),
            ("User-Agent".to_string(), "WinPlate".to_string()),
            ("X-GitHub-Api-Version".to_string(), "2022-11-28".to_string()),
        ];
        if let Some(token) = self.github_token() {
            headers.push(("Authorization".to_string(), format!("Bearer {token}")));
        }
        let url = format!("{GITHUB_API_URL}{path}");
        let resp = self
            .transport
            .get(&url, &headers, Duration::from_secs(GITHUB_TIMEOUT_SECONDS))
            .await
            .map_err(map_transport_error_github_api)?;

        match resp.status {
            200..=299 => serde_json::from_slice::<Value>(&resp.body)
                .map_err(|_| "unavailable: GitHub API returned an invalid response".to_string()),
            401 => Err("auth: GitHub authentication was rejected".to_string()),
            403 => Err("rate-limit: GitHub API rate limit reached".to_string()),
            429 => Err("rate-limit: GitHub API is temporarily rate-limited".to_string()),
            code => Err(format!("unavailable: GitHub API returned HTTP {code}")),
        }
    }

    pub async fn github_graphql_request(
        &self,
        query: &str,
        variables: Value,
    ) -> Result<Value, String> {
        let Some(token) = self.github_token() else {
            return Err("auth: GitHub token is required for GraphQL requests".to_string());
        };
        let headers = vec![
            (
                "Accept".to_string(),
                "application/vnd.github+json".to_string(),
            ),
            ("Authorization".to_string(), format!("Bearer {token}")),
            ("Content-Type".to_string(), "application/json".to_string()),
            ("User-Agent".to_string(), "WinPlate".to_string()),
            ("X-GitHub-Api-Version".to_string(), "2022-11-28".to_string()),
        ];
        let body = serde_json::to_vec(&json!({
            "query": query,
            "variables": variables,
        }))
        .map_err(|err| format!("unavailable: {err}"))?;
        let resp = self
            .transport
            .post_json(
                "https://api.github.com/graphql",
                &headers,
                &body,
                Duration::from_secs(GITHUB_TIMEOUT_SECONDS),
            )
            .await
            .map_err(map_transport_error_github_api)?;

        match resp.status {
            200..=299 => {}
            401 => return Err("auth: GitHub authentication was rejected".to_string()),
            403 => return Err("rate-limit: GitHub API rate limit reached".to_string()),
            429 => return Err("rate-limit: GitHub API is temporarily rate-limited".to_string()),
            code => return Err(format!("unavailable: GitHub API returned HTTP {code}")),
        }

        let payload = serde_json::from_slice::<Value>(&resp.body)
            .map_err(|_| "unavailable: GitHub API returned an invalid response".to_string())?;
        if !payload.is_object() {
            return Err("unavailable: GitHub API returned an invalid response".to_string());
        }
        if let Some(errors) = payload.get("errors").and_then(Value::as_array) {
            if !errors.is_empty() {
                let msg = errors
                    .first()
                    .and_then(|e| e.get("message"))
                    .and_then(Value::as_str)
                    .unwrap_or("GitHub GraphQL query failed");
                return Err(format!("unavailable: {msg}"));
            }
        }
        Ok(payload)
    }

    pub async fn github_public_page(&self, path: &str) -> Result<String, String> {
        let headers = vec![
            (
                "Accept".to_string(),
                "text/html,application/xhtml+xml".to_string(),
            ),
            ("User-Agent".to_string(), "WinPlate".to_string()),
        ];
        let url = format!("https://github.com{path}");
        let resp = self
            .transport
            .get(&url, &headers, Duration::from_secs(GITHUB_TIMEOUT_SECONDS))
            .await
            .map_err(|err| match err {
                GitHubTransportError::Timeout(_) => "slow: GitHub unavailable".to_string(),
                GitHubTransportError::Network(_) => "unavailable: GitHub unavailable".to_string(),
            })?;
        match resp.status {
            200..=299 => Ok(String::from_utf8_lossy(&resp.body).into_owned()),
            404 => Err("unavailable: GitHub profile was not found".to_string()),
            429 => Err("rate-limit: GitHub is temporarily rate-limited".to_string()),
            code => Err(format!("unavailable: GitHub returned HTTP {code}")),
        }
    }

    pub async fn github_contribution_days_via_graphql(
        &self,
        username: &str,
        now: DateTime<Utc>,
    ) -> Result<HashMap<String, i64>, String> {
        if self.github_token().is_none() {
            return Ok(HashMap::new());
        }
        let query = r#"
        query($login: String!, $from: DateTime!, $to: DateTime!) {
          user(login: $login) {
            contributionsCollection(from: $from, to: $to) {
              contributionCalendar {
                weeks {
                  contributionDays {
                    date
                    contributionCount
                  }
                }
              }
            }
          }
        }
        "#;
        let from_date = format!("{}T00:00:00Z", contribution_window_start(now).date_naive());
        let to_date = format!("{}T23:59:59Z", now.date_naive());
        let payload = self
            .github_graphql_request(
                query,
                json!({
                    "login": username,
                    "from": from_date,
                    "to": to_date,
                }),
            )
            .await?;
        let mut days = HashMap::new();
        if let Some(weeks) = payload
            .get("data")
            .and_then(|d| d.get("user"))
            .and_then(|u| u.get("contributionsCollection"))
            .and_then(|c| c.get("contributionCalendar"))
            .and_then(|cal| cal.get("weeks"))
            .and_then(Value::as_array)
        {
            for week in weeks {
                let Some(contrib_days) = week.get("contributionDays").and_then(Value::as_array)
                else {
                    continue;
                };
                for day in contrib_days {
                    let Some(date) = day.get("date").and_then(Value::as_str) else {
                        continue;
                    };
                    let Some(count) = day.get("contributionCount").and_then(Value::as_i64) else {
                        continue;
                    };
                    days.insert(date.to_string(), count);
                }
            }
        }
        Ok(days)
    }

    pub async fn github_contribution_days_via_public_page(
        &self,
        username: &str,
        now: DateTime<Utc>,
    ) -> Result<HashMap<String, i64>, String> {
        let start = contribution_window_start(now).date_naive().to_string();
        let end = now.date_naive().to_string();
        let encoded_username = encode_uri_component(username);
        let html = self
            .github_public_page(&format!(
                "/users/{encoded_username}/contributions?from={start}&to={end}"
            ))
            .await?;
        let mut days = HashMap::new();
        for caps in public_contrib_tip_re().captures_iter(&html) {
            let date = &caps["date"];
            let raw_label = &caps["label"];
            let collapsed = whitespace_re().replace_all(raw_label, " ");
            let label = decode_html_entities(collapsed.trim());
            let count = public_contrib_count_re()
                .captures(label.as_ref())
                .and_then(|c| c.get(1))
                .and_then(|m| m.as_str().parse::<i64>().ok())
                .unwrap_or(0);
            days.insert(date.to_string(), count);
        }
        Ok(days)
    }

    pub async fn github_contribution_days(
        &self,
        username: &str,
        now: DateTime<Utc>,
    ) -> Result<HashMap<String, i64>, String> {
        if let Ok(days) = self
            .github_contribution_days_via_graphql(username, now)
            .await
        {
            if !days.is_empty() {
                return Ok(days);
            }
        }
        self.github_contribution_days_via_public_page(username, now)
            .await
    }

    pub fn cached_github_status(&self) -> Option<Map<String, Value>> {
        let val = self.db.get_status_module("github").ok().flatten()?;
        let obj = val.as_object()?;
        if obj.get("source").and_then(Value::as_str) == Some("github") {
            Some(obj.clone())
        } else {
            None
        }
    }

    pub fn persist_github_status(&self, data: &Value) -> Result<(), LocalApiError> {
        self.db.upsert_status_module("github", data)
    }

    pub fn cached_github_contribution_summary(&self, username: &str) -> Option<Value> {
        let cached = self.cached_github_status()?;
        if cached.get("username").and_then(Value::as_str) != Some(&format!("@{username}")) {
            return None;
        }
        let months = cached.get("contributionMonths").and_then(Value::as_array)?;
        if months.is_empty() {
            return None;
        }
        let safe_levels = match cached.get("contributions30d").and_then(Value::as_array) {
            Some(arr) => {
                let start = arr.len().saturating_sub(30);
                arr[start..].to_vec()
            }
            None => vec![json!(0); 30],
        };
        Some(json!({
            "commitsThisMonth": cached.get("commitsThisMonth").and_then(Value::as_i64).unwrap_or(0),
            "streakDays": cached.get("streakDays").and_then(Value::as_i64).unwrap_or(0),
            "contributions30d": safe_levels,
            "contributionMonth": cached.get("contributionMonth").and_then(Value::as_str).unwrap_or(""),
            "contributionMonths": months,
        }))
    }

    pub fn github_cached_range_total(
        &self,
        username: &str,
        range_type: &str,
        range_key: &str,
    ) -> i64 {
        let Some(cached) = self.cached_github_status() else {
            return 0;
        };
        if cached.get("username").and_then(Value::as_str) != Some(&format!("@{username}")) {
            return 0;
        }
        let Some(months) = cached.get("contributionMonths").and_then(Value::as_array) else {
            return 0;
        };
        let month_prefix: String = range_key.chars().take(7).collect();
        let Some(month) = months.iter().find_map(|item| {
            let obj = item.as_object()?;
            if obj.get("key").and_then(Value::as_str) == Some(month_prefix.as_str()) {
                Some(obj)
            } else {
                None
            }
        }) else {
            return 0;
        };
        if range_type == "month" {
            return month
                .get("commits")
                .and_then(Value::as_i64)
                .unwrap_or(0)
                .max(0);
        }
        let Ok(date) = NaiveDate::parse_from_str(range_key, "%Y-%m-%d") else {
            return 0;
        };
        let day_index = (date.day() as usize).saturating_sub(1);
        let Some(counts) = month.get("counts").and_then(Value::as_array) else {
            return 0;
        };
        counts
            .get(day_index)
            .and_then(Value::as_i64)
            .unwrap_or(0)
            .max(0)
    }

    async fn fetch_commit_records(
        &self,
        repositories: Vec<Map<String, Value>>,
        username: &str,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
    ) -> Vec<Map<String, Value>> {
        let max_repositories = 8usize;
        let max_commits_per_repo = 100i64;
        if repositories.is_empty() {
            return repositories;
        }

        let mut iter = repositories.into_iter();
        let candidates: Vec<Map<String, Value>> = iter.by_ref().take(max_repositories).collect();
        let remainder: Vec<Map<String, Value>> = iter
            .map(|mut repo| {
                repo.insert("commits".to_string(), Value::Array(Vec::new()));
                repo.insert("recordsAvailable".to_string(), Value::Bool(false));
                repo
            })
            .collect();

        let semaphore = Arc::new(Semaphore::new(4));
        let mut join_set = JoinSet::new();
        let since_str = start.format("%Y-%m-%dT%H:%M:%SZ").to_string();
        let until_str = end.format("%Y-%m-%dT%H:%M:%SZ").to_string();

        for (idx, repo) in candidates.into_iter().enumerate() {
            let service = self.clone();
            let sem = semaphore.clone();
            let uname = username.to_string();
            let since = since_str.clone();
            let until = until_str.clone();
            join_set.spawn(async move {
                let _permit = sem.acquire_owned().await.expect("semaphore open");
                let mut out_repo = repo;
                let name_with_owner = out_repo
                    .get("nameWithOwner")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let Some((owner, repo_name)) = parse_github_repository(&name_with_owner) else {
                    out_repo.insert("commits".to_string(), Value::Array(Vec::new()));
                    out_repo.insert("recordsAvailable".to_string(), Value::Bool(false));
                    return (idx, out_repo);
                };
                let count = out_repo
                    .get("count")
                    .and_then(Value::as_i64)
                    .unwrap_or(1)
                    .max(1)
                    .min(max_commits_per_repo);
                let path = build_repo_commits_path(owner, repo_name, &uname, &since, &until, count);
                match service.github_request(&path).await {
                    Ok(payload) => {
                        let mut commits: Vec<Value> = payload
                            .as_array()
                            .map(|items| {
                                items
                                    .iter()
                                    .filter_map(|item| {
                                        map_github_commit_record(item, &name_with_owner)
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                        commits.sort_by(|a, b| {
                            let ta = a.get("committedAt").and_then(Value::as_str).unwrap_or("");
                            let tb = b.get("committedAt").and_then(Value::as_str).unwrap_or("");
                            tb.cmp(ta)
                        });
                        out_repo.insert("commits".to_string(), Value::Array(commits));
                        out_repo.insert("recordsAvailable".to_string(), Value::Bool(true));
                    }
                    Err(_) => {
                        out_repo.insert("commits".to_string(), Value::Array(Vec::new()));
                        out_repo.insert("recordsAvailable".to_string(), Value::Bool(false));
                    }
                }
                (idx, out_repo)
            });
        }

        let mut indexed: Vec<(usize, Map<String, Value>)> = Vec::new();
        while let Some(res) = join_set.join_next().await {
            if let Ok(item) = res {
                indexed.push(item);
            }
        }
        indexed.sort_by_key(|(idx, _)| *idx);
        let mut results: Vec<Map<String, Value>> = indexed.into_iter().map(|(_, r)| r).collect();
        results.extend(remainder);
        results
    }

    async fn resolve_username(&self, username: Option<&str>) -> Result<String, LocalApiError> {
        if let Some(explicit) = username.map(str::trim).filter(|s| !s.is_empty()) {
            return Ok(explicit.to_string());
        }
        let config = Arc::clone(&self.config);
        tokio::task::spawn_blocking(move || config.github_username())
            .await
            .map_err(|e| LocalApiError::Internal(format!("GitHub config task panicked: {e}")))
    }

    pub async fn github_contribution_detail(
        &self,
        username: Option<&str>,
        date_text: Option<&str>,
        month_text: Option<&str>,
    ) -> Result<Value, LocalApiError> {
        let resolved_username = self.resolve_username(username).await?;

        let ContributionRange {
            range_type,
            range_key,
            label,
            start,
            end,
        } = parse_contribution_range(date_text, month_text)?;

        let this = self.clone();
        let uname_fb = resolved_username.clone();
        let rt_fb = range_type.clone();
        let rk_fb = range_key.clone();
        let fallback_total = tokio::task::spawn_blocking(move || {
            this.github_cached_range_total(&uname_fb, &rt_fb, &rk_fb)
        })
        .await
        .map_err(|e| LocalApiError::Internal(format!("GitHub cache task panicked: {e}")))?;
        let mut base = Map::new();
        base.insert("rangeType".to_string(), Value::String(range_type));
        base.insert("rangeKey".to_string(), Value::String(range_key));
        base.insert("label".to_string(), Value::String(label));
        base.insert("totalCount".to_string(), json!(fallback_total));
        base.insert("repositoryCount".to_string(), json!(0));
        base.insert("repositories".to_string(), Value::Array(Vec::new()));
        base.insert("commitRecordsAvailable".to_string(), Value::Bool(false));
        base.insert("commitRecordsTruncated".to_string(), Value::Bool(false));
        base.insert("detailsAvailable".to_string(), Value::Bool(false));

        if self.github_token().is_none() {
            base.insert(
                "message".to_string(),
                Value::String("Repository details require a GitHub Token.".to_string()),
            );
            return Ok(Value::Object(base));
        }

        let query = r#"
        query($login: String!, $from: DateTime!, $to: DateTime!) {
          user(login: $login) {
            contributionsCollection(from: $from, to: $to) {
              totalCommitContributions
              commitContributionsByRepository(maxRepositories: 100) {
                repository { nameWithOwner url }
                contributions { totalCount }
              }
            }
          }
        }
        "#;
        let variables = json!({
            "login": resolved_username,
            "from": start.format("%Y-%m-%dT%H:%M:%SZ").to_string(),
            "to": end.format("%Y-%m-%dT%H:%M:%SZ").to_string(),
        });

        let payload = match self.github_graphql_request(query, variables).await {
            Ok(p) => p,
            Err(_) => {
                base.insert(
                    "message".to_string(),
                    Value::String("Repository details are temporarily unavailable.".to_string()),
                );
                return Ok(Value::Object(base));
            }
        };

        let Some(collection) = payload
            .get("data")
            .and_then(|d| d.get("user"))
            .and_then(|u| u.get("contributionsCollection"))
            .and_then(Value::as_object)
        else {
            base.insert(
                "message".to_string(),
                Value::String("Repository details are temporarily unavailable.".to_string()),
            );
            return Ok(Value::Object(base));
        };

        let mut repositories: Vec<Map<String, Value>> = Vec::new();
        if let Some(entries) = collection
            .get("commitContributionsByRepository")
            .and_then(Value::as_array)
        {
            for item in entries {
                let Some(repo) = item.get("repository").and_then(Value::as_object) else {
                    continue;
                };
                let Some(contribs) = item.get("contributions").and_then(Value::as_object) else {
                    continue;
                };
                let Some(name) = repo.get("nameWithOwner").and_then(Value::as_str) else {
                    continue;
                };
                if parse_github_repository(name).is_none() {
                    continue;
                }
                let Some(url) = repo.get("url").and_then(Value::as_str) else {
                    continue;
                };
                let Some(count) = contribs.get("totalCount").and_then(Value::as_i64) else {
                    continue;
                };
                if count >= 0 {
                    let mut map = Map::new();
                    map.insert("nameWithOwner".to_string(), Value::String(name.to_string()));
                    map.insert("url".to_string(), Value::String(url.to_string()));
                    map.insert("count".to_string(), json!(count));
                    repositories.push(map);
                }
            }
        }

        repositories.sort_by(|a, b| {
            let ca = a.get("count").and_then(Value::as_i64).unwrap_or(0);
            let cb = b.get("count").and_then(Value::as_i64).unwrap_or(0);
            let na = a
                .get("nameWithOwner")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_lowercase();
            let nb = b
                .get("nameWithOwner")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_lowercase();
            cb.cmp(&ca).then_with(|| na.cmp(&nb))
        });

        let enriched = self
            .fetch_commit_records(repositories, &resolved_username, start, end)
            .await;

        let total_sum: i64 = enriched
            .iter()
            .map(|r| r.get("count").and_then(Value::as_i64).unwrap_or(0))
            .sum();
        let total = collection
            .get("totalCommitContributions")
            .and_then(Value::as_i64)
            .map(|n| n.max(0))
            .unwrap_or(total_sum);
        let fetched_commit_count: usize = enriched
            .iter()
            .filter_map(|r| r.get("commits").and_then(Value::as_array))
            .map(Vec::len)
            .sum();
        let commit_records_available = enriched
            .iter()
            .any(|r| r.get("recordsAvailable").and_then(Value::as_bool) == Some(true));
        let repo_len = enriched.len();
        let repo_values: Vec<Value> = enriched.into_iter().map(Value::Object).collect();
        let message = if commit_records_available || repo_len == 0 {
            ""
        } else {
            "Git commit records are temporarily unavailable."
        };

        base.insert("totalCount".to_string(), json!(total));
        base.insert("repositoryCount".to_string(), json!(repo_len));
        base.insert("repositories".to_string(), Value::Array(repo_values));
        base.insert(
            "commitRecordsAvailable".to_string(),
            Value::Bool(commit_records_available),
        );
        base.insert(
            "commitRecordsTruncated".to_string(),
            Value::Bool((fetched_commit_count as i64) < total_sum),
        );
        base.insert("detailsAvailable".to_string(), Value::Bool(true));
        base.insert("message".to_string(), Value::String(message.to_string()));
        Ok(Value::Object(base))
    }

    pub async fn github_repository_commits(
        &self,
        username: Option<&str>,
        repository_name: &str,
        date_text: Option<&str>,
        month_text: Option<&str>,
    ) -> Result<Value, LocalApiError> {
        let resolved_username = self.resolve_username(username).await?;

        let ContributionRange {
            range_type,
            range_key,
            label,
            start,
            end,
        } = parse_contribution_range(date_text, month_text)?;

        let trimmed_repo = repository_name.trim();
        let (owner, repo) = parse_github_repository(trimmed_repo)
            .ok_or_else(|| LocalApiError::BadRequest("invalid repository name".to_string()))?;

        let mut base = Map::new();
        base.insert("rangeType".to_string(), Value::String(range_type));
        base.insert("rangeKey".to_string(), Value::String(range_key));
        base.insert("label".to_string(), Value::String(label));
        base.insert(
            "repository".to_string(),
            Value::String(trimmed_repo.to_string()),
        );
        base.insert("commits".to_string(), Value::Array(Vec::new()));
        base.insert("hasMore".to_string(), Value::Bool(false));
        base.insert("detailsAvailable".to_string(), Value::Bool(false));

        if self.github_token().is_none() {
            base.insert(
                "message".to_string(),
                Value::String("仓库 Git 提交记录需要配置 GitHub Token。".to_string()),
            );
            return Ok(Value::Object(base));
        }

        let since = start.format("%Y-%m-%dT%H:%M:%SZ").to_string();
        let until = end.format("%Y-%m-%dT%H:%M:%SZ").to_string();
        let path = build_repo_commits_path(owner, repo, &resolved_username, &since, &until, 100);

        match self.github_request(&path).await {
            Ok(payload) => {
                let Some(entries) = payload.as_array() else {
                    base.insert(
                        "message".to_string(),
                        Value::String("GitHub 当前不可用，暂时无法读取提交记录。".to_string()),
                    );
                    return Ok(Value::Object(base));
                };
                let mut commits = Vec::new();
                for item in entries {
                    let Some(obj) = item.as_object() else {
                        continue;
                    };
                    let Some(commit) = obj.get("commit").and_then(Value::as_object) else {
                        continue;
                    };
                    let Some(sha) = obj
                        .get("sha")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    else {
                        continue;
                    };
                    let Some(message) = commit
                        .get("message")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    else {
                        continue;
                    };
                    let commit_author = commit.get("author").and_then(Value::as_object);
                    let github_author = obj.get("author").and_then(Value::as_object);
                    let author_name = commit_author
                        .and_then(|a| a.get("name"))
                        .and_then(Value::as_str)
                        .unwrap_or(&resolved_username);
                    let author_login = github_author
                        .and_then(|a| a.get("login"))
                        .and_then(Value::as_str)
                        .unwrap_or(&resolved_username);
                    let authored_at = commit_author
                        .and_then(|a| a.get("date"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let url = obj.get("html_url").and_then(Value::as_str).unwrap_or("");
                    commits.push(json!({
                        "sha": sha,
                        "message": message,
                        "url": url,
                        "authorName": author_name,
                        "authorLogin": author_login,
                        "authoredAt": authored_at,
                    }));
                }
                let has_more = entries.len() >= 100;
                let msg = if commits.is_empty() {
                    "该时段没有可读取的 Git 提交记录。"
                } else {
                    ""
                };
                base.insert("commits".to_string(), Value::Array(commits));
                base.insert("hasMore".to_string(), Value::Bool(has_more));
                base.insert("detailsAvailable".to_string(), Value::Bool(true));
                base.insert("message".to_string(), Value::String(msg.to_string()));
                Ok(Value::Object(base))
            }
            Err(err) => {
                let reason = err.split(':').next().unwrap_or("");
                let msg = match reason {
                    "auth" => "GitHub 身份验证失败，无法读取该仓库的提交记录。",
                    "rate-limit" => "GitHub 请求频率受限，暂时无法读取提交记录。",
                    "slow" => "GitHub 响应较慢，暂时无法读取提交记录。",
                    _ => "GitHub 当前不可用，暂时无法读取提交记录。",
                };
                base.insert("message".to_string(), Value::String(msg.to_string()));
                Ok(Value::Object(base))
            }
        }
    }

    pub async fn build_github_status(&self, username: &str) -> Result<Value, String> {
        let encoded_username = encode_uri_component(username);
        let profile_path = format!("/users/{encoded_username}");
        let repos_path =
            format!("/users/{encoded_username}/repos?sort=pushed&direction=desc&per_page=100");
        let now = self.now_utc();

        let (profile_res, repos_res, contribs_res) = tokio::join!(
            self.github_request(&profile_path),
            self.github_request(&repos_path),
            self.github_contribution_days(username, now),
        );

        let profile_val = profile_res?;
        let repos_val = repos_res?;
        let Some(profile) = profile_val.as_object() else {
            return Err("unavailable: GitHub API returned an unexpected response".to_string());
        };
        let Some(repositories) = repos_val.as_array() else {
            return Err("unavailable: GitHub API returned an unexpected response".to_string());
        };

        let mut contribution_error = false;
        let mut used_cached_contributions = false;
        let contribution_summary = match contribs_res {
            Ok(days) => build_github_contribution_summary(&days, now),
            Err(err) => {
                warn!(error = %err, "Failed to fetch GitHub contributions");
                contribution_error = true;
                let this = self.clone();
                let uname = username.to_string();
                let cached_summary = tokio::task::spawn_blocking(move || {
                    this.cached_github_contribution_summary(&uname)
                })
                .await
                .ok()
                .flatten();
                if let Some(cached) = cached_summary {
                    used_cached_contributions = true;
                    cached
                } else {
                    build_github_contribution_summary(&HashMap::new(), now)
                }
            }
        };

        let repository_cards = curated_github_repositories(repositories);
        let first_repo = repositories.first().and_then(Value::as_object);
        let login = profile
            .get("login")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(username);
        let display_name = profile
            .get("name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(login);

        let mut result = Map::new();
        result.insert("source".to_string(), Value::String("github".to_string()));
        result.insert("name".to_string(), Value::String(display_name.to_string()));
        result.insert("username".to_string(), Value::String(format!("@{login}")));
        result.insert(
            "profileUrl".to_string(),
            Value::String(
                profile
                    .get("html_url")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .unwrap_or_else(|| format!("https://github.com/{username}")),
            ),
        );
        result.insert(
            "avatarUrl".to_string(),
            Value::String(
                profile
                    .get("avatar_url")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
            ),
        );
        result.insert(
            "repos".to_string(),
            json!(profile
                .get("public_repos")
                .and_then(Value::as_i64)
                .unwrap_or(0)),
        );
        result.insert(
            "followers".to_string(),
            json!(profile
                .get("followers")
                .and_then(Value::as_i64)
                .unwrap_or(0)),
        );
        result.insert(
            "project".to_string(),
            Value::String(
                first_repo
                    .and_then(|r| r.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or("No public repositories")
                    .to_string(),
            ),
        );
        result.insert("status".to_string(), Value::String("Live".to_string()));
        result.insert(
            "language".to_string(),
            Value::String(
                first_repo
                    .and_then(|r| r.get("language"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("Unknown")
                    .to_string(),
            ),
        );
        result.insert(
            "stars".to_string(),
            json!(first_repo
                .and_then(|r| r.get("stargazers_count"))
                .and_then(Value::as_i64)
                .unwrap_or(0)),
        );
        result.insert(
            "updatedText".to_string(),
            Value::String(
                first_repo
                    .and_then(|r| r.get("pushed_at"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
            ),
        );
        result.insert("repositories".to_string(), Value::Array(repository_cards));
        if let Some(summary_obj) = contribution_summary.as_object() {
            for (k, v) in summary_obj {
                result.insert(k.clone(), v.clone());
            }
        }
        result.insert("updatedAt".to_string(), json!(self.clock.now_ms()));
        if contribution_error {
            let state_msg = if used_cached_contributions {
                "GitHub 贡献历史暂时不可用，当前显示最近一次成功同步的数据。"
            } else {
                "GitHub 贡献历史暂时不可用，当前统计可能不完整。"
            };
            result.insert(
                "stateMessage".to_string(),
                Value::String(state_msg.to_string()),
            );
        }
        Ok(Value::Object(result))
    }

    pub async fn github_status(&self, force: bool) -> Result<Value, LocalApiError> {
        let now_ms = self.clock.now_ms();
        let username = self.resolve_username(None).await?;
        let expected_handle = format!("@{username}");

        {
            let guard = self
                .cache
                .lock()
                .map_err(|_| LocalApiError::Internal("GitHub cache lock poisoned".to_string()))?;
            if !force {
                if let Some((cached_ms, ref cached_val)) = *guard {
                    if now_ms.saturating_sub(cached_ms) < GITHUB_CACHE_MS
                        && cached_val.get("username").and_then(Value::as_str)
                            == Some(expected_handle.as_str())
                    {
                        return Ok(cached_val.clone());
                    }
                }
            }
        }

        match self.build_github_status(&username).await {
            Ok(data) => {
                let this = self.clone();
                let data_db = data.clone();
                tokio::task::spawn_blocking(move || this.persist_github_status(&data_db))
                    .await
                    .map_err(|e| {
                        LocalApiError::Internal(format!("GitHub persist task panicked: {e}"))
                    })??;
                let mut guard = self.cache.lock().map_err(|_| {
                    LocalApiError::Internal("GitHub cache lock poisoned".to_string())
                })?;
                *guard = Some((now_ms, data.clone()));
                Ok(data)
            }
            Err(err) => {
                let (reason, message) = github_failure_state(&err);
                let this = self.clone();
                let cached_opt = tokio::task::spawn_blocking(move || this.cached_github_status())
                    .await
                    .map_err(|e| {
                        LocalApiError::Internal(format!("GitHub cache task panicked: {e}"))
                    })?;
                if let Some(mut cached) = cached_opt {
                    if cached.get("username").and_then(Value::as_str)
                        == Some(expected_handle.as_str())
                    {
                        cached.insert(
                            "source".to_string(),
                            Value::String("github-cache".to_string()),
                        );
                        cached.insert("status".to_string(), Value::String("Cached".to_string()));
                        cached.insert(
                            "availability".to_string(),
                            Value::String(reason.to_string()),
                        );
                        cached.insert(
                            "stateMessage".to_string(),
                            Value::String(message.to_string()),
                        );
                        return Ok(Value::Object(cached));
                    }
                }
                Ok(json!({
                    "source": "unavailable",
                    "name": username,
                    "username": expected_handle,
                    "profileUrl": format!("https://github.com/{username}"),
                    "status": "Unavailable",
                    "availability": reason,
                    "stateMessage": github_unavailable_no_cache_message(reason),
                }))
            }
        }
    }
}

fn build_repo_commits_path(
    owner: &str,
    repo: &str,
    author: &str,
    since: &str,
    until: &str,
    per_page: i64,
) -> String {
    let mut ser = url::form_urlencoded::Serializer::new(String::new());
    ser.append_pair("author", author);
    ser.append_pair("since", since);
    ser.append_pair("until", until);
    ser.append_pair("per_page", &per_page.to_string());
    format!(
        "/repos/{}/{}/commits?{}",
        encode_uri_component(owner),
        encode_uri_component(repo),
        ser.finish()
    )
}

fn map_transport_error_github_api(err: GitHubTransportError) -> String {
    match err {
        GitHubTransportError::Timeout(_) => "slow: GitHub API unavailable".to_string(),
        GitHubTransportError::Network(_) => "unavailable: GitHub API unavailable".to_string(),
    }
}

fn parse_contribution_date(raw: &str) -> Option<NaiveDate> {
    let trimmed = raw.trim();
    if let Ok(d) = NaiveDate::parse_from_str(trimmed, "%Y-%m-%d") {
        return Some(d);
    }
    DateTime::parse_from_rfc3339(trimmed)
        .ok()
        .map(|dt| dt.date_naive())
}

struct ContributionRange {
    range_type: String,
    range_key: String,
    label: String,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
}

fn parse_contribution_range(
    date_text: Option<&str>,
    month_text: Option<&str>,
) -> Result<ContributionRange, LocalApiError> {
    let date_opt = date_text.map(str::trim).filter(|s| !s.is_empty());
    let month_opt = month_text.map(str::trim).filter(|s| !s.is_empty());
    if date_opt.is_some() == month_opt.is_some() {
        return Err(LocalApiError::BadRequest(
            "exactly one contribution range is required".to_string(),
        ));
    }

    if let Some(d_str) = date_opt {
        if !contribution_date_re().is_match(d_str) {
            return Err(LocalApiError::BadRequest(
                "invalid contribution range".to_string(),
            ));
        }
        let parsed = NaiveDate::parse_from_str(d_str, "%Y-%m-%d")
            .map_err(|_| LocalApiError::BadRequest("invalid contribution range".to_string()))?;
        let midnight = parsed
            .and_hms_opt(0, 0, 0)
            .ok_or_else(|| LocalApiError::BadRequest("invalid contribution range".to_string()))?;
        let start = Utc.from_utc_datetime(&midnight);
        let end = start
            .checked_add_signed(chrono::Duration::days(1))
            .ok_or_else(|| LocalApiError::BadRequest("invalid contribution range".to_string()))?;
        let label = parsed.format("%B %-d, %Y").to_string();
        return Ok(ContributionRange {
            range_type: "date".to_string(),
            range_key: d_str.to_string(),
            label,
            start,
            end,
        });
    }

    let m_str = month_opt.expect("month present when date absent");
    if !contribution_month_re().is_match(m_str) {
        return Err(LocalApiError::BadRequest(
            "invalid contribution range".to_string(),
        ));
    }
    let first_day_str = format!("{m_str}-01");
    let parsed = NaiveDate::parse_from_str(&first_day_str, "%Y-%m-%d")
        .map_err(|_| LocalApiError::BadRequest("invalid contribution range".to_string()))?;
    let start_naive = parsed
        .and_hms_opt(0, 0, 0)
        .ok_or_else(|| LocalApiError::BadRequest("invalid contribution range".to_string()))?;
    let start = Utc.from_utc_datetime(&start_naive);
    let (next_year, next_month) = if parsed.month() == 12 {
        let y = parsed
            .year()
            .checked_add(1)
            .ok_or_else(|| LocalApiError::BadRequest("invalid contribution range".to_string()))?;
        (y, 1)
    } else {
        (parsed.year(), parsed.month() + 1)
    };
    let next_date = NaiveDate::from_ymd_opt(next_year, next_month, 1)
        .ok_or_else(|| LocalApiError::BadRequest("invalid contribution range".to_string()))?;
    let end_naive = next_date
        .and_hms_opt(0, 0, 0)
        .ok_or_else(|| LocalApiError::BadRequest("invalid contribution range".to_string()))?;
    let end = Utc.from_utc_datetime(&end_naive);
    let label = parsed.format("%B %Y").to_string();
    Ok(ContributionRange {
        range_type: "month".to_string(),
        range_key: m_str.to_string(),
        label,
        start,
        end,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::MemoryConfigProvider;
    use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
    use tempfile::TempDir;
    use winplate_settings::ServiceSettings;

    struct TestClock {
        now_ms: AtomicI64,
    }

    impl TestClock {
        fn new(ms: i64) -> Self {
            Self {
                now_ms: AtomicI64::new(ms),
            }
        }
    }

    impl Clock for TestClock {
        fn now_ms(&self) -> i64 {
            self.now_ms.load(Ordering::SeqCst)
        }
    }

    type MockGitHubResponder = Box<
        dyn Fn(
                &str,
                &[(String, String)],
                Option<&[u8]>,
            ) -> Result<GitHubHttpResponse, GitHubTransportError>
            + Send
            + Sync,
    >;

    struct MockGitHubTransport {
        responder: MockGitHubResponder,
    }

    impl MockGitHubTransport {
        fn new<F>(f: F) -> Self
        where
            F: Fn(
                    &str,
                    &[(String, String)],
                    Option<&[u8]>,
                ) -> Result<GitHubHttpResponse, GitHubTransportError>
                + Send
                + Sync
                + 'static,
        {
            Self {
                responder: Box::new(f),
            }
        }
    }

    impl GitHubHttpTransport for MockGitHubTransport {
        fn get<'a>(
            &'a self,
            url: &'a str,
            headers: &'a [(String, String)],
            _timeout: Duration,
        ) -> BoxGitHubFuture<'a, Result<GitHubHttpResponse, GitHubTransportError>> {
            Box::pin(async move { (self.responder)(url, headers, None) })
        }

        fn post_json<'a>(
            &'a self,
            url: &'a str,
            headers: &'a [(String, String)],
            body: &'a [u8],
            _timeout: Duration,
        ) -> BoxGitHubFuture<'a, Result<GitHubHttpResponse, GitHubTransportError>> {
            Box::pin(async move { (self.responder)(url, headers, Some(body)) })
        }
    }

    fn setup_github(
        transport: Arc<dyn GitHubHttpTransport>,
        settings: ServiceSettings,
    ) -> (
        TempDir,
        GitHubService,
        Arc<TestClock>,
        Arc<MemoryConfigProvider>,
    ) {
        let dir = TempDir::new().unwrap();
        let db = Database::new(dir.path().join("github.db"));
        db.initialize("").unwrap();
        // 2026-07-15T12:00:00Z
        let clock = Arc::new(TestClock::new(1_784_116_800_000));
        let config = Arc::new(MemoryConfigProvider::new(settings));
        config.set_github_username("kibuouo");
        let service = GitHubService::new(db, config.clone(), clock.clone(), transport);
        (dir, service, clock, config)
    }

    #[test]
    fn build_contribution_summary_computes_12_months_grid_and_streak() {
        let now = Utc.with_ymd_and_hms(2026, 7, 15, 12, 0, 0).unwrap();
        let mut days = HashMap::new();
        days.insert("2026-07-15".to_string(), 7);
        days.insert("2026-07-14".to_string(), 2);
        days.insert("2026-07-13".to_string(), 1);
        days.insert("2026-07-11".to_string(), 4);
        days.insert("2025-08-03".to_string(), 3);

        let summary = build_github_contribution_summary(&days, now);
        assert_eq!(summary["commitsThisMonth"], 14);
        assert_eq!(summary["streakDays"], 3);
        assert_eq!(summary["contributionMonth"], "July");

        let months = summary["contributionMonths"].as_array().unwrap();
        assert_eq!(months.len(), 12);
        assert_eq!(months[0]["key"], "2025-08");
        assert_eq!(months[0]["label"], "August 2025");
        assert_eq!(months[0]["commits"], 3);
        assert_eq!(months[11]["key"], "2026-07");
        assert_eq!(months[11]["label"], "July 2026");

        let levels = summary["contributions30d"].as_array().unwrap();
        assert_eq!(levels.len(), 30);
        assert_eq!(levels[29], 4);
        assert_eq!(levels[28], 2);
        assert_eq!(levels[27], 1);
        assert_eq!(levels[26], 0);
        assert_eq!(levels[25], 3);
    }

    #[test]
    fn curated_repositories_prioritizes_owned_before_forks_and_caps_at_12() {
        let mut repos: Vec<Value> = (0..10)
            .map(|i| {
                json!({
                    "name": format!("owned-{i}"),
                    "full_name": format!("u/owned-{i}"),
                    "fork": false,
                    "stargazers_count": i,
                    "forks_count": 0
                })
            })
            .collect();
        for i in 0..5 {
            repos.push(json!({
                "name": format!("fork-{i}"),
                "full_name": format!("u/fork-{i}"),
                "fork": true
            }));
        }
        let curated = curated_github_repositories(&repos);
        assert_eq!(curated.len(), 12);
        assert_eq!(curated[0]["name"], "owned-0");
        assert_eq!(curated[9]["name"], "owned-9");
        assert_eq!(curated[10]["name"], "fork-0");
        assert_eq!(curated[11]["name"], "fork-1");
    }

    #[tokio::test]
    async fn github_status_uses_public_html_fallback_and_persists_db_cache() {
        let fail_flag = Arc::new(AtomicUsize::new(0));
        let flag = fail_flag.clone();
        let transport = Arc::new(MockGitHubTransport::new(move |url, _headers, _body| {
            if flag.load(Ordering::SeqCst) == 1 {
                return Err(GitHubTransportError::Timeout("timed out".to_string()));
            }
            if url.ends_with("/users/kibuouo") {
                Ok(GitHubHttpResponse {
                    status: 200,
                    body: serde_json::to_vec(&json!({
                        "login": "kibuouo",
                        "name": "Kibo",
                        "html_url": "https://github.com/kibuouo",
                        "avatar_url": "https://avatars.githubusercontent.com/u/1",
                        "public_repos": 10,
                        "followers": 5
                    }))
                    .unwrap(),
                })
            } else if url.contains("/users/kibuouo/repos") {
                Ok(GitHubHttpResponse {
                    status: 200,
                    body: serde_json::to_vec(&json!([{
                        "name": "winPlate",
                        "full_name": "kibuouo/winPlate",
                        "language": "Rust",
                        "stargazers_count": 42,
                        "forks_count": 3,
                        "pushed_at": "2026-07-15T10:00:00Z",
                        "fork": false,
                        "private": false
                    }]))
                    .unwrap(),
                })
            } else if url.contains("/contributions?") {
                let html = r#"
                <table><tbody><tr>
                  <td data-date="2026-07-15" id="contribution-day-0"></td>
                  <tool-tip for="contribution-day-0">3 contributions on July 15th.</tool-tip>
                  <td data-date="2026-07-14" id="contribution-day-1"></td>
                  <tool-tip for="contribution-day-1">No contributions on July 14th.</tool-tip>
                </tr></tbody></table>
                "#;
                Ok(GitHubHttpResponse {
                    status: 200,
                    body: html.as_bytes().to_vec(),
                })
            } else {
                Ok(GitHubHttpResponse {
                    status: 404,
                    body: b"{}".to_vec(),
                })
            }
        }));

        let (_dir, service, _clock, _config) = setup_github(transport, ServiceSettings::default());

        let live = service.github_status(false).await.unwrap();
        assert_eq!(live["source"], "github");
        assert_eq!(live["username"], "@kibuouo");
        assert_eq!(live["commitsThisMonth"], 3);
        assert_eq!(live["streakDays"], 1);
        assert_eq!(live["project"], "winPlate");

        // Force timeout triggers DB cache fallback (`github-cache`, `slow`).
        fail_flag.store(1, Ordering::SeqCst);
        let fallback = service.github_status(true).await.unwrap();
        assert_eq!(fallback["source"], "github-cache");
        assert_eq!(fallback["status"], "Cached");
        assert_eq!(fallback["availability"], "slow");
        assert_eq!(fallback["commitsThisMonth"], 3);
    }

    #[tokio::test]
    async fn github_contribution_detail_and_commits_enforce_validation_and_token_fallback() {
        let transport = Arc::new(MockGitHubTransport::new(|url, _headers, _body| {
            if url == "https://api.github.com/graphql" {
                Ok(GitHubHttpResponse {
                    status: 200,
                    body: serde_json::to_vec(&json!({
                        "data": {
                            "user": {
                                "contributionsCollection": {
                                    "totalCommitContributions": 2,
                                    "commitContributionsByRepository": [{
                                        "repository": {
                                            "nameWithOwner": "kibuouo/winPlate",
                                            "url": "https://github.com/kibuouo/winPlate"
                                        },
                                        "contributions": { "totalCount": 2 }
                                    }]
                                }
                            }
                        }
                    }))
                    .unwrap(),
                })
            } else if url.contains("/repos/kibuouo/winPlate/commits") {
                Ok(GitHubHttpResponse {
                    status: 200,
                    body: serde_json::to_vec(&json!([{
                        "sha": "abc1234",
                        "html_url": "https://github.com/kibuouo/winPlate/commit/abc1234",
                        "commit": {
                            "message": "feat: rust port\n\ndetails",
                            "author": {
                                "name": "Kibo",
                                "date": "2026-07-11T10:00:00Z"
                            }
                        },
                        "author": { "login": "kibuouo" }
                    }]))
                    .unwrap(),
                })
            } else {
                Ok(GitHubHttpResponse {
                    status: 404,
                    body: b"{}".to_vec(),
                })
            }
        }));

        let (_dir, service, _clock, config) = setup_github(transport, ServiceSettings::default());

        // Validation errors.
        assert!(matches!(
            service
                .github_contribution_detail(None, None, None)
                .await
                .unwrap_err(),
            LocalApiError::BadRequest(_)
        ));
        assert!(matches!(
            service
                .github_contribution_detail(None, Some("2026-07-11"), Some("2026-07"))
                .await
                .unwrap_err(),
            LocalApiError::BadRequest(_)
        ));
        assert!(matches!(
            service
                .github_repository_commits(None, "invalid-repo", Some("2026-07-11"), None)
                .await
                .unwrap_err(),
            LocalApiError::BadRequest(_)
        ));

        // Without token -> fallback notice & exact formatted label "July 11, 2026".
        let no_token = service
            .github_contribution_detail(None, Some("2026-07-11"), None)
            .await
            .unwrap();
        assert_eq!(no_token["label"], "July 11, 2026");
        assert_eq!(no_token["detailsAvailable"], false);
        assert_eq!(
            no_token["message"],
            "Repository details require a GitHub Token."
        );

        // With token -> GraphQL + REST commit lookup.
        config.set_service_settings(ServiceSettings {
            github_token: "ghp_secret".to_string(),
            ..Default::default()
        });
        let detail = service
            .github_contribution_detail(None, Some("2026-07-11"), None)
            .await
            .unwrap();
        assert_eq!(detail["detailsAvailable"], true);
        assert_eq!(detail["repositoryCount"], 1);
        assert_eq!(detail["commitRecordsAvailable"], true);
        assert_eq!(
            detail["repositories"][0]["commits"][0]["message"],
            "feat: rust port"
        );

        let commits = service
            .github_repository_commits(None, "kibuouo/winPlate", Some("2026-07-11"), None)
            .await
            .unwrap();
        assert_eq!(commits["detailsAvailable"], true);
        assert_eq!(commits["commits"][0]["sha"], "abc1234");
        assert_eq!(
            commits["commits"][0]["message"],
            "feat: rust port\n\ndetails"
        );
    }

    #[tokio::test]
    async fn github_rejects_path_traversal_and_extreme_dates_without_panic() {
        let requested_urls = Arc::new(Mutex::new(Vec::<String>::new()));
        let urls_clone = Arc::clone(&requested_urls);
        let transport = Arc::new(MockGitHubTransport::new(move |url, _headers, _body| {
            urls_clone.lock().unwrap().push(url.to_string());
            if url == "https://api.github.com/graphql" {
                Ok(GitHubHttpResponse {
                    status: 200,
                    body: serde_json::to_vec(&json!({
                        "data": {
                            "user": {
                                "contributionsCollection": {
                                    "totalCommitContributions": 1,
                                    "commitContributionsByRepository": [
                                        {
                                            "repository": {
                                                "nameWithOwner": "../..",
                                                "url": "https://github.com/evil/evil"
                                            },
                                            "contributions": { "totalCount": 5 }
                                        },
                                        {
                                            "repository": {
                                                "nameWithOwner": "octocat/..",
                                                "url": "https://github.com/octocat"
                                            },
                                            "contributions": { "totalCount": 3 }
                                        },
                                        {
                                            "repository": {
                                                "nameWithOwner": "kibuouo/winPlate",
                                                "url": "https://github.com/kibuouo/winPlate"
                                            },
                                            "contributions": { "totalCount": 1 }
                                        }
                                    ]
                                }
                            }
                        }
                    }))
                    .unwrap(),
                })
            } else {
                Ok(GitHubHttpResponse {
                    status: 200,
                    body: b"[]".to_vec(),
                })
            }
        }));

        let (_dir, service, _clock, _config) = setup_github(
            transport,
            ServiceSettings {
                github_token: "ghp_secret".to_string(),
                ..Default::default()
            },
        );

        for bad_repo in [
            "../..",
            "../winPlate",
            "kibuouo/..",
            "./winPlate",
            "kibuouo/.",
            "-bad/winPlate",
            "kibuouo/a/b",
            "kibuouo/winPlate?x=1",
        ] {
            let err = service
                .github_repository_commits(None, bad_repo, Some("2026-07-11"), None)
                .await
                .unwrap_err();
            assert!(
                matches!(err, LocalApiError::BadRequest(_)),
                "expected BadRequest for {bad_repo}"
            );
        }

        // Extreme / non-4-digit dates must return BadRequest and never panic.
        for bad_date in ["+262142-12-31", "262142-12-31", "2026-13-01", "2026-7-1"] {
            let err = service
                .github_contribution_detail(None, Some(bad_date), None)
                .await
                .unwrap_err();
            assert!(
                matches!(err, LocalApiError::BadRequest(_)),
                "expected BadRequest for date {bad_date}"
            );
        }
        for bad_month in ["+262142-12", "2026-13", "2026-7"] {
            let err = service
                .github_contribution_detail(None, None, Some(bad_month))
                .await
                .unwrap_err();
            assert!(
                matches!(err, LocalApiError::BadRequest(_)),
                "expected BadRequest for month {bad_month}"
            );
        }

        // GraphQL `nameWithOwner` entries with `.` / `..` must be filtered out before REST calls.
        let detail = service
            .github_contribution_detail(None, Some("2026-07-11"), None)
            .await
            .unwrap();
        assert_eq!(detail["repositoryCount"], 1);
        assert_eq!(
            detail["repositories"][0]["nameWithOwner"],
            "kibuouo/winPlate"
        );
        let urls = requested_urls.lock().unwrap();
        assert!(urls.iter().all(|u| !u.contains("..")));
    }
}
