use std::collections::HashMap;
use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use regex::Regex;
use rusqlite::{types::Value as SqlValue, Connection, OpenFlags};
use serde_json::Value;
use thiserror::Error;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use winplate_core::usage::{UsageSummary, UsageWindow, UsageWindows};

use crate::aggregator::{
    aggregate_token_usage, earliest_day_cutoff_ms, unavailable_token_usage, TokenUsageEntry,
    TokenUsageSummary,
};
use crate::common::{
    build_cli_command, env_value, find_executable_on_path, format_reset_clock,
    format_reset_timestamp, now_millis, user_home_dir, SingleFlight,
};

pub const READ_TIMEOUT: Duration = Duration::from_secs(15);
pub const SUCCESS_CACHE_TTL: Duration = Duration::from_secs(30 * 60);
pub const FAILURE_CACHE_TTL: Duration = Duration::from_secs(5 * 60);
pub const TOKEN_CACHE_TTL: Duration = Duration::from_secs(60);
pub const HISTORY_HORIZON_DAYS: u32 = 30;

const SESSION_WINDOW_MAX_MINS: f64 = 12.0 * 60.0;
const WEEKLY_WINDOW_MIN_MINS: f64 = 24.0 * 60.0;
const MAX_STDERR_BYTES: usize = 64 * 1024;

#[derive(Debug, Error)]
pub enum CodexError {
    #[error("SQLite query failed: {0}")]
    Sqlite(#[from] rusqlite::Error),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexLaunch {
    pub command: PathBuf,
    pub args: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct CodexLaunchEnv {
    pub is_windows: bool,
    pub app_data: Option<PathBuf>,
    pub local_app_data: Option<PathBuf>,
    pub environment: Vec<(String, String)>,
}

impl CodexLaunchEnv {
    pub fn from_process() -> Self {
        Self {
            is_windows: cfg!(windows),
            app_data: std::env::var_os("APPDATA")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from),
            local_app_data: std::env::var_os("LOCALAPPDATA")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from),
            environment: std::env::vars().collect(),
        }
    }
}

fn is_regular_file(path: &Path) -> bool {
    fs::metadata(path).map(|m| m.is_file()).unwrap_or(false)
}

fn existing_codex_executable(local_app_data: Option<&Path>) -> Option<PathBuf> {
    let root = local_app_data?;
    let bin_root = root.join("OpenAI").join("Codex").join("bin");
    let entries = fs::read_dir(bin_root).ok()?;

    let mut candidates: Vec<(PathBuf, SystemTime)> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let file_type = entry.file_type().ok()?;
            if !file_type.is_dir() {
                return None;
            }
            let candidate = entry.path().join("codex.exe");
            let meta = fs::metadata(&candidate).ok()?;
            if !meta.is_file() {
                return None;
            }
            let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            Some((candidate, mtime))
        })
        .collect();

    if candidates.is_empty() {
        return None;
    }
    candidates.sort_by_key(|a| std::cmp::Reverse(a.1));
    Some(candidates.remove(0).0)
}

/// Resolves the Codex CLI launch target matching `codexUsage.js::resolveCodexLaunch`.
pub fn resolve_codex_launch() -> CodexLaunch {
    resolve_codex_launch_with(&CodexLaunchEnv::from_process())
}

/// Testable version of [`resolve_codex_launch`] using explicit environment inputs.
pub fn resolve_codex_launch_with(cfg: &CodexLaunchEnv) -> CodexLaunch {
    if let Some(app_data) = cfg.app_data.as_deref() {
        if !app_data.as_os_str().is_empty() {
            let cli_script = app_data
                .join("npm")
                .join("node_modules")
                .join("@openai")
                .join("codex")
                .join("bin")
                .join("codex.js");
            if cli_script.exists() {
                return CodexLaunch {
                    command: PathBuf::from("node"),
                    args: vec![cli_script.to_string_lossy().into_owned()],
                };
            }
        }
    }

    if !cfg.is_windows {
        return CodexLaunch {
            command: PathBuf::from("codex"),
            args: Vec::new(),
        };
    }

    let configured_path = env_value(&cfg.environment, "CODEX_CLI_PATH")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.exists());

    let executable = configured_path
        .or_else(|| {
            env_value(&cfg.environment, "PATH").and_then(|path_val| {
                find_executable_on_path(path_val, &["codex.exe"], ';', is_regular_file)
            })
        })
        .or_else(|| existing_codex_executable(cfg.local_app_data.as_deref()));

    CodexLaunch {
        command: executable.unwrap_or_else(|| PathBuf::from("codex.exe")),
        args: Vec::new(),
    }
}

fn clamp_percent(value: f64) -> f64 {
    value.clamp(0.0, 100.0)
}

fn parse_json_number(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Number(num) => num.as_f64().filter(|n| n.is_finite()),
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                trimmed.parse::<f64>().ok().filter(|n| n.is_finite())
            }
        }
        _ => None,
    }
}

fn normalize_rate_limit_window(raw: Option<&Value>, now_ms: i64) -> Option<UsageWindow> {
    let obj = raw?.as_object()?;
    let used_percent = parse_json_number(obj.get("usedPercent"))?;
    let used_pct = clamp_percent(used_percent);
    let remaining_pct = 100.0 - used_pct;
    let resets_at_secs = obj
        .get("resetsAt")
        .and_then(|v| v.as_f64())
        .filter(|n| n.is_finite());

    let (reset_text, reset_clock) = match resets_at_secs {
        Some(secs) => {
            let reset_ms = (secs * 1000.0).round() as i64;
            (
                Some(format_reset_timestamp(reset_ms, now_ms)),
                format_reset_clock(reset_ms),
            )
        }
        None => (None, None),
    };

    Some(UsageWindow {
        remaining_pct: Some(remaining_pct),
        used_pct: Some(used_pct),
        reset_text,
        reset_clock,
    })
}

/// Classifies primary/secondary rate-limit windows into 5-hour and 7-day buckets.
pub fn classify_rate_limit_windows(
    rate_limits: Option<&Value>,
    now_ms: i64,
) -> (Option<UsageWindow>, Option<UsageWindow>) {
    let mut five_hour: Option<UsageWindow> = None;
    let mut seven_day: Option<UsageWindow> = None;

    let Some(obj) = rate_limits.and_then(Value::as_object) else {
        return (None, None);
    };

    for key in ["primary", "secondary"] {
        let raw = obj.get(key);
        let Some(window) = normalize_rate_limit_window(raw, now_ms) else {
            continue;
        };
        let duration_mins = raw
            .and_then(|v| v.get("windowDurationMins"))
            .and_then(|v| parse_json_number(Some(v)));

        if let Some(mins) = duration_mins.filter(|m| m.is_finite() && *m > 0.0) {
            if mins <= SESSION_WINDOW_MAX_MINS {
                five_hour = Some(window);
            } else if mins >= WEEKLY_WINDOW_MIN_MINS || seven_day.is_none() {
                seven_day = Some(window);
            } else if five_hour.is_none() {
                five_hour = Some(window);
            }
        } else if key == "primary" {
            five_hour = Some(window);
        } else {
            seven_day = Some(window);
        }
    }

    (five_hour, seven_day)
}

/// Parses `account/rateLimits/read` JSON-RPC `result` into a canonical `UsageSummary`.
pub fn parse_rate_limits_response(result: &Value, now_ms: i64) -> UsageSummary {
    let rate_limits = result
        .get("rateLimitsByLimitId")
        .and_then(|m| m.get("codex"))
        .or_else(|| result.get("rateLimits"));

    let (five_hour, seven_day) = classify_rate_limit_windows(rate_limits, now_ms);
    let display = seven_day.clone().or_else(|| five_hour.clone());
    let remaining_pct = display.as_ref().and_then(|w| w.remaining_pct);

    UsageSummary {
        schema_version: 1,
        source: "codex-app-server".to_string(),
        status: if remaining_pct.is_none() {
            "Unavailable".to_string()
        } else {
            "Normal".to_string()
        },
        configured: None,
        available: None,
        remaining_pct,
        used_pct: display.as_ref().and_then(|w| w.used_pct),
        reset_text: display.as_ref().and_then(|w| w.reset_text.clone()),
        reset_clock: display.as_ref().and_then(|w| w.reset_clock.clone()),
        updated_at: Some(now_ms),
        raw: Some(String::new()),
        windows: Some(UsageWindows {
            five_hour,
            seven_day,
        }),
        token_usage: None,
        balances: None,
    }
}

fn strip_ansi(text: &str) -> String {
    static ANSI_RE: OnceLock<Regex> = OnceLock::new();
    let re = ANSI_RE.get_or_init(|| {
        Regex::new(r"\x1b\[[0-9;?]*[ -/]*[@-~]|\x1b\][^\x07]*\x07|\x1b[@-_]")
            .expect("valid ANSI regex")
    });
    re.replace_all(text, "").into_owned()
}

fn format_reset_text(value: Option<&str>) -> Option<String> {
    static CLOCK_RE: OnceLock<Regex> = OnceLock::new();
    let trimmed = value?.trim().trim_end_matches(')');
    if trimmed.is_empty() {
        return None;
    }
    let clock_re = CLOCK_RE.get_or_init(|| Regex::new(r"^(\d{1,2}:\d{2})\b").unwrap());
    if let Some(caps) = clock_re.captures(trimmed) {
        return Some(caps[1].to_string());
    }
    Some(trimmed.to_string())
}

fn parse_legacy_window(
    lines: &[String],
    label_pattern: &Regex,
    fallback_line: Option<&str>,
) -> Option<UsageWindow> {
    static PCT_ANY_RE: OnceLock<Regex> = OnceLock::new();
    static PCT_PARSE_RE: OnceLock<Regex> = OnceLock::new();
    static USED_WORD_RE: OnceLock<Regex> = OnceLock::new();
    static RESET_KEY_RE: OnceLock<Regex> = OnceLock::new();
    static RESET_IN_AT_RE: OnceLock<Regex> = OnceLock::new();
    static RESET_PLAIN_RE: OnceLock<Regex> = OnceLock::new();
    static RESET_COLON_RE: OnceLock<Regex> = OnceLock::new();

    let pct_any = PCT_ANY_RE.get_or_init(|| Regex::new(r"(?i)\d{1,3}\s*%").unwrap());
    let pct_parse = PCT_PARSE_RE
        .get_or_init(|| Regex::new(r"(?i)(\d{1,3})\s*%\s*(left|remaining|used)?").unwrap());
    let used_word = USED_WORD_RE.get_or_init(|| Regex::new(r"(?i)\bused\b").unwrap());
    let reset_key = RESET_KEY_RE.get_or_init(|| Regex::new(r"(?i)resets?|reset\s*[:：]").unwrap());
    let reset_in_at =
        RESET_IN_AT_RE.get_or_init(|| Regex::new(r"(?i)resets?\s+(?:in|at)\s+([^)]+)").unwrap());
    let reset_plain = RESET_PLAIN_RE.get_or_init(|| Regex::new(r"(?i)resets?\s+([^)]+)").unwrap());
    let reset_colon =
        RESET_COLON_RE.get_or_init(|| Regex::new(r"(?i)reset\s*[:：]\s*(.+)$").unwrap());

    let label_index = lines.iter().enumerate().position(|(idx, line)| {
        if !label_pattern.is_match(line) {
            return false;
        }
        let end = (idx + 4).min(lines.len());
        lines[idx..end].iter().any(|cand| pct_any.is_match(cand))
    });

    let candidates: &[String] = match label_index {
        Some(idx) => {
            let end = (idx + 4).min(lines.len());
            &lines[idx..end]
        }
        None => &[],
    };
    let joined = candidates.join(" ");
    let percent_source = candidates
        .iter()
        .find(|line| pct_any.is_match(line))
        .map(String::as_str)
        .or(fallback_line)
        .unwrap_or("");

    let caps = pct_parse.captures(percent_source)?;
    let value: f64 = caps[1].parse().ok()?;
    let clamped = clamp_percent(value);
    let suffix = caps.get(2).map(|m| m.as_str()).unwrap_or("");
    let is_used = suffix.eq_ignore_ascii_case("used") || used_word.is_match(percent_source);
    let remaining_pct = if is_used { 100.0 - clamped } else { clamped };

    let reset_source = candidates
        .iter()
        .find(|line| reset_key.is_match(line))
        .map(String::as_str)
        .unwrap_or(&joined);

    let reset_capture = reset_in_at
        .captures(reset_source)
        .or_else(|| reset_plain.captures(reset_source))
        .or_else(|| reset_colon.captures(reset_source))
        .and_then(|c| c.get(1))
        .map(|m| m.as_str());

    Some(UsageWindow {
        remaining_pct: Some(remaining_pct),
        used_pct: Some(100.0 - remaining_pct),
        reset_text: format_reset_text(reset_capture),
        reset_clock: None,
    })
}

/// Legacy parser kept for `codex status` text output compatibility tests.
pub fn parse_codex_status(text: &str, now_ms: i64) -> UsageSummary {
    static FIVE_HOUR_RE: OnceLock<Regex> = OnceLock::new();
    static SEVEN_DAY_RE: OnceLock<Regex> = OnceLock::new();
    static PCT_ANY_RE: OnceLock<Regex> = OnceLock::new();

    let five_hour_re = FIVE_HOUR_RE
        .get_or_init(|| Regex::new(r"(?i)(?:5\s*[- ]?h(?:our)?|session|primary)").unwrap());
    let seven_day_re =
        SEVEN_DAY_RE.get_or_init(|| Regex::new(r"(?i)(?:7\s*[- ]?day|weekly)").unwrap());
    let pct_any = PCT_ANY_RE.get_or_init(|| Regex::new(r"(?i)\d{1,3}\s*%").unwrap());

    let plain: String = strip_ansi(text)
        .replace('\r', "")
        .chars()
        .map(|ch| {
            if ('\u{2500}'..='\u{257f}').contains(&ch) {
                ' '
            } else {
                ch
            }
        })
        .collect();

    let lines: Vec<String> = plain
        .split('\n')
        .map(|line| line.trim().to_string())
        .filter(|line| !line.is_empty())
        .collect();

    let percent_lines: Vec<&str> = lines
        .iter()
        .filter(|line| pct_any.is_match(line))
        .map(String::as_str)
        .collect();

    let five_hour = parse_legacy_window(&lines, five_hour_re, percent_lines.first().copied());
    let seven_day = parse_legacy_window(&lines, seven_day_re, percent_lines.get(1).copied());
    let remaining_pct = five_hour.as_ref().and_then(|w| w.remaining_pct);

    UsageSummary {
        schema_version: 1,
        source: "codex-cli-status".to_string(),
        status: if remaining_pct.is_none() {
            "Unavailable".to_string()
        } else {
            "Normal".to_string()
        },
        configured: None,
        available: None,
        remaining_pct,
        used_pct: remaining_pct.map(|p| 100.0 - p),
        reset_text: five_hour.as_ref().and_then(|w| w.reset_text.clone()),
        reset_clock: None,
        updated_at: Some(now_ms),
        raw: Some(plain.trim().to_string()),
        windows: Some(UsageWindows {
            five_hour,
            seven_day,
        }),
        token_usage: None,
        balances: None,
    }
}

pub fn unavailable_usage(message: impl Into<String>, now_ms: i64) -> UsageSummary {
    UsageSummary {
        schema_version: 1,
        source: "codex-app-server".to_string(),
        status: "Unavailable".to_string(),
        configured: None,
        available: None,
        remaining_pct: None,
        used_pct: None,
        reset_text: None,
        reset_clock: None,
        updated_at: Some(now_ms),
        raw: Some(message.into()),
        windows: None,
        token_usage: None,
        balances: None,
    }
}

fn is_auth_expired_stderr(stderr: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"(?i)refresh token (?:has already been used|was already used)|log out and sign in again")
            .unwrap()
    });
    re.is_match(stderr)
}

fn is_truthy_json(val: Option<&Value>) -> bool {
    match val {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|x| x != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(_)) | Some(Value::Object(_)) | Some(Value::Bool(true)) => true,
    }
}

async fn drive_codex_jsonrpc<W, R1, R2>(
    mut stdin: W,
    stdout: R1,
    mut stderr: R2,
    timeout: Duration,
) -> UsageSummary
where
    W: tokio::io::AsyncWrite + Unpin,
    R1: tokio::io::AsyncRead + Unpin,
    R2: tokio::io::AsyncRead + Unpin,
{
    let init_payload = serde_json::json!({
        "id": 1,
        "method": "initialize",
        "params": {
            "clientInfo": { "name": "winplate", "version": "0.3.0" },
            "capabilities": { "experimentalApi": true }
        }
    });
    if let Err(err) = stdin
        .write_all(format!("{init_payload}\n").as_bytes())
        .await
    {
        return unavailable_usage(err.to_string(), now_millis());
    }
    let _ = stdin.flush().await;

    let mut stdout_lines = BufReader::new(stdout).lines();
    let mut stderr_buf = Vec::<u8>::new();
    let mut stderr_chunk = [0u8; 4096];
    let mut stderr_eof = false;
    let deadline = tokio::time::sleep(timeout);
    tokio::pin!(deadline);

    loop {
        tokio::select! {
            _ = &mut deadline => {
                let err_text = String::from_utf8_lossy(&stderr_buf).trim().to_string();
                break unavailable_usage(
                    if err_text.is_empty() {
                        "Timed out reading Codex rate limits".to_string()
                    } else {
                        err_text
                    },
                    now_millis(),
                );
            }
            line_res = stdout_lines.next_line() => {
                match line_res {
                    Ok(Some(line)) => {
                        let Ok(message) = serde_json::from_str::<Value>(&line) else {
                            continue;
                        };
                        let id = message.get("id").and_then(Value::as_i64);
                        if id == Some(1) && is_truthy_json(message.get("result")) {
                            let initialized = serde_json::json!({ "method": "initialized" });
                            let read_req = serde_json::json!({
                                "id": 2,
                                "method": "account/rateLimits/read",
                                "params": {}
                            });
                            let batch = format!("{initialized}\n{read_req}\n");
                            if let Err(err) = stdin.write_all(batch.as_bytes()).await {
                                break unavailable_usage(err.to_string(), now_millis());
                            }
                            let _ = stdin.flush().await;
                        } else if id == Some(2) {
                            if let Some(error_obj) = message.get("error").filter(|v| !v.is_null()) {
                                let msg = error_obj
                                    .get("message")
                                    .and_then(Value::as_str)
                                    .unwrap_or("Codex rate-limit query failed");
                                break unavailable_usage(msg, now_millis());
                            }
                            let result = message.get("result").unwrap_or(&Value::Null);
                            break parse_rate_limits_response(result, now_millis());
                        }
                    }
                    Ok(None) | Err(_) => {
                        let err_text = String::from_utf8_lossy(&stderr_buf).trim().to_string();
                        break unavailable_usage(
                            if err_text.is_empty() {
                                "Codex app-server exited unexpectedly".to_string()
                            } else {
                                err_text
                            },
                            now_millis(),
                        );
                    }
                }
            }
            read_res = stderr.read(&mut stderr_chunk), if !stderr_eof => {
                match read_res {
                    Ok(0) | Err(_) => stderr_eof = true,
                    Ok(n) => {
                        let remaining = MAX_STDERR_BYTES.saturating_sub(stderr_buf.len());
                        if remaining > 0 {
                            stderr_buf.extend_from_slice(&stderr_chunk[..n.min(remaining)]);
                        }
                        let err_text = String::from_utf8_lossy(&stderr_buf);
                        if is_auth_expired_stderr(&err_text) {
                            break unavailable_usage(
                                "Codex CLI login expired; run `codex logout` and `codex login`",
                                now_millis(),
                            );
                        }
                    }
                }
            }
        }
    }
}

async fn spawn_codex_status_with_launch(launch: &CodexLaunch, timeout: Duration) -> UsageSummary {
    let mut cmd_args: Vec<&str> = launch.args.iter().map(String::as_str).collect();
    cmd_args.extend(["app-server", "--listen", "stdio://"]);

    let mut cmd = build_cli_command(&launch.command, &cmd_args);
    cmd.stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);

    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) => return unavailable_usage(err.to_string(), now_millis()),
    };

    let stdin = match child.stdin.take() {
        Some(s) => s,
        None => {
            let _ = child.kill().await;
            return unavailable_usage("Failed to open Codex stdin", now_millis());
        }
    };
    let stdout = match child.stdout.take() {
        Some(s) => s,
        None => {
            let _ = child.kill().await;
            return unavailable_usage("Failed to open Codex stdout", now_millis());
        }
    };
    let stderr = match child.stderr.take() {
        Some(s) => s,
        None => {
            let _ = child.kill().await;
            return unavailable_usage("Failed to open Codex stderr", now_millis());
        }
    };

    let outcome = drive_codex_jsonrpc(stdin, stdout, stderr, timeout).await;
    let _ = child.kill().await;
    outcome
}

fn value_after<'a>(key: &str, body: &'a str) -> Option<&'a str> {
    let idx = body.find(key)?;
    let remainder = &body[idx + key.len()..];
    let end = remainder
        .find(|ch: char| ch.is_whitespace() || matches!(ch, '}' | '\t' | ','))
        .unwrap_or(remainder.len());
    if end == 0 {
        None
    } else {
        Some(&remainder[..end])
    }
}

/// Parses tab-separated Codex turn telemetry lines (`<ts>\t... turn_id=... total_usage_tokens=...`),
/// keeping the largest token total per `turn_id` before aggregating into local hourly/daily buckets.
pub fn parse_codex_token_lines<S: AsRef<str>>(lines: &[S], now_ms: i64) -> TokenUsageSummary {
    let mut latest_by_turn: HashMap<String, TokenUsageEntry> = HashMap::new();

    for raw_line in lines {
        let text = raw_line.as_ref();
        let Some(sep) = text.find('\t') else {
            continue;
        };
        let Ok(timestamp) = text[..sep].trim().parse::<f64>() else {
            continue;
        };
        if !timestamp.is_finite() {
            continue;
        }
        let body = &text[sep + 1..];
        let Some(turn_id) = value_after("turn_id=", body).or_else(|| value_after("turn.id=", body))
        else {
            continue;
        };
        let Some(token_text) =
            value_after("total_usage_tokens=", body).or_else(|| value_after("total_tokens=", body))
        else {
            continue;
        };
        let Ok(tokens_f64) = token_text.parse::<f64>() else {
            continue;
        };
        if !tokens_f64.is_finite() || tokens_f64 < 0.0 {
            continue;
        }
        let tokens = tokens_f64.trunc() as u64;
        let date_ms = if timestamp < 1e12 {
            (timestamp * 1000.0) as i64
        } else {
            timestamp as i64
        };

        if let Some(existing) = latest_by_turn.get(turn_id) {
            if existing.tokens > tokens {
                continue;
            }
        }
        latest_by_turn.insert(turn_id.to_string(), TokenUsageEntry { date_ms, tokens });
    }

    let entries: Vec<TokenUsageEntry> = latest_by_turn.into_values().collect();
    aggregate_token_usage(&entries, now_ms)
}

/// Resolves Codex home directory (`$CODEX_HOME`, fallback `~/.codex`).
pub fn resolve_codex_home() -> PathBuf {
    let env_val = std::env::var("CODEX_HOME").ok();
    resolve_codex_home_from(env_val.as_deref(), user_home_dir().as_deref())
}

pub fn resolve_codex_home_from(codex_home_env: Option<&str>, home_dir: Option<&Path>) -> PathBuf {
    if let Some(env_path) = codex_home_env.map(str::trim).filter(|s| !s.is_empty()) {
        return PathBuf::from(env_path);
    }
    home_dir
        .map(|h| h.join(".codex"))
        .unwrap_or_else(|| PathBuf::from(".codex"))
}

/// Lists matching `logs*.sqlite` files in sorted order inside `home`.
pub fn database_paths(home: &Path) -> Vec<PathBuf> {
    static DB_NAME_RE: OnceLock<Regex> = OnceLock::new();
    let re = DB_NAME_RE.get_or_init(|| Regex::new(r"(?i)^logs(?:_\d+)?\.sqlite$").unwrap());

    if !home.exists() {
        return Vec::new();
    }
    let Ok(entries) = fs::read_dir(home) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| re.is_match(name))
        .collect();
    names.sort();
    names.into_iter().map(|name| home.join(name)).collect()
}

fn sql_value_to_string(val: SqlValue) -> String {
    match val {
        SqlValue::Null => String::new(),
        SqlValue::Integer(i) => i.to_string(),
        SqlValue::Real(f) => f.to_string(),
        SqlValue::Text(s) => s,
        SqlValue::Blob(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
    }
}

/// Queries a Codex `logs*.sqlite` database in read-only mode via `rusqlite`.
pub fn query_codex_database(
    db_path: &Path,
    cutoff_seconds: i64,
) -> Result<Vec<String>, CodexError> {
    let conn = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    let _ = conn.busy_timeout(Duration::from_secs(2));

    let mut stmt = conn.prepare(
        "SELECT ts, feedback_log_body AS body
         FROM logs
         WHERE target = 'codex_core::session::turn'
           AND feedback_log_body LIKE '%post sampling token usage%'
           AND ts >= ?1
         ORDER BY ts ASC",
    )?;
    let rows = stmt.query_map([cutoff_seconds], |row| {
        let ts_val: SqlValue = row.get(0)?;
        let body: Option<String> = row.get(1)?;
        Ok(format!(
            "{}\t{}",
            sql_value_to_string(ts_val),
            body.unwrap_or_default()
        ))
    })?;

    let mut lines = Vec::new();
    for row in rows {
        lines.push(row?);
    }
    Ok(lines)
}

/// Reads and aggregates 30-day Codex token usage from `$CODEX_HOME/logs*.sqlite`.
pub fn read_codex_token_usage_from_home(home: &Path, now_ms: i64) -> TokenUsageSummary {
    let databases = database_paths(home);
    if databases.is_empty() {
        return unavailable_token_usage(now_ms);
    }

    let cutoff_seconds = earliest_day_cutoff_ms(now_ms, HISTORY_HORIZON_DAYS) / 1000;
    let mut lines = Vec::new();
    let mut query_succeeded = false;

    for db_path in databases {
        if let Ok(result) = query_codex_database(&db_path, cutoff_seconds) {
            query_succeeded = true;
            lines.extend(result);
        }
    }

    if !query_succeeded {
        return unavailable_token_usage(now_ms);
    }
    parse_codex_token_lines(&lines, now_ms)
}

#[derive(Default)]
struct CodexUsageCache {
    cached_usage: Option<UsageSummary>,
    cached_at: Option<Instant>,
    last_successful: Option<UsageSummary>,
}

#[derive(Default)]
struct TokenUsageCache {
    cached_usage: Option<TokenUsageSummary>,
    cached_at: Option<Instant>,
}

/// Stateful Codex rate-limit & token-usage monitor with single-flight coalescing and TTL caching.
pub struct CodexMonitor {
    usage_cache: Mutex<CodexUsageCache>,
    usage_flight: SingleFlight<UsageSummary>,
    token_cache: Mutex<TokenUsageCache>,
    token_flight: SingleFlight<TokenUsageSummary>,
}

impl Default for CodexMonitor {
    fn default() -> Self {
        Self::new()
    }
}

impl CodexMonitor {
    pub fn new() -> Self {
        Self {
            usage_cache: Mutex::new(CodexUsageCache::default()),
            usage_flight: SingleFlight::new(),
            token_cache: Mutex::new(TokenUsageCache::default()),
            token_flight: SingleFlight::new(),
        }
    }

    /// Reads Codex rate limits (`codex app-server`), using 30m success / 5m failure cache.
    pub async fn read_usage(&self, force: bool) -> UsageSummary {
        self.read_usage_with_runner(force, || async {
            let launch = resolve_codex_launch();
            spawn_codex_status_with_launch(&launch, READ_TIMEOUT).await
        })
        .await
    }

    pub async fn read_usage_with_runner<F, Fut>(&self, force: bool, runner: F) -> UsageSummary
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = UsageSummary>,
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

                if let Some(prev) = guard.last_successful.clone() {
                    let degraded = UsageSummary {
                        source: format!("{}-cache", prev.source),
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

    /// Reads 30-day Codex token usage from `$CODEX_HOME/logs*.sqlite` (60s TTL cache).
    pub async fn read_token_usage(&self, force: bool) -> TokenUsageSummary {
        let home = resolve_codex_home();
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
                    read_codex_token_usage_from_home(&home_owned, now_ms)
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

    /// Convenience helper returning a `usage.v1`-compatible `UsageSummary` with `tokenUsage` populated.
    pub async fn read_usage_with_tokens(&self, force: bool) -> UsageSummary {
        let (mut summary, tokens) =
            tokio::join!(self.read_usage(force), self.read_token_usage(force));
        summary.token_usage = serde_json::to_value(tokens).ok();
        summary
    }

    pub async fn clear_cache(&self) {
        {
            let mut guard = self.usage_cache.lock().unwrap_or_else(|e| e.into_inner());
            *guard = CodexUsageCache::default();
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
    use crate::common::parse_iso_ms;
    use chrono::TimeZone;
    use tempfile::TempDir;

    #[derive(Deserialize)]
    struct FixtureFile {
        now: i64,
        cases: Vec<FixtureCase>,
    }

    #[derive(Deserialize)]
    struct FixtureCase {
        name: String,
        #[serde(default)]
        rpc: Option<Value>,
        expected: FixtureExpected,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct FixtureExpected {
        headline: String,
        five_hour: Option<f64>,
        seven_day: Option<f64>,
        status: String,
    }

    use serde::Deserialize;

    #[test]
    fn app_server_compatibility_fixtures() {
        let raw_fixture = include_str!("../../../apps/Windows/test/fixtures/codex-usage.json");
        let fixture: FixtureFile = serde_json::from_str(raw_fixture).unwrap();

        for case in fixture.cases.into_iter().filter(|c| c.rpc.is_some()) {
            let rpc = case.rpc.as_ref().unwrap();
            let usage = parse_rate_limits_response(rpc, fixture.now);
            let headline = match usage.remaining_pct {
                Some(pct) => format!("{}%", pct),
                None => "--%".to_string(),
            };
            assert_eq!(headline, case.expected.headline, "case {}", case.name);
            let windows = usage.windows.as_ref().unwrap();
            assert_eq!(
                windows.five_hour.as_ref().and_then(|w| w.remaining_pct),
                case.expected.five_hour,
                "case {}",
                case.name
            );
            assert_eq!(
                windows.seven_day.as_ref().and_then(|w| w.remaining_pct),
                case.expected.seven_day,
                "case {}",
                case.name
            );
            assert_eq!(usage.status, case.expected.status, "case {}", case.name);

            // Verify usage.v1 serialization produces camelCase schemaVersion: 1
            let json = serde_json::to_value(&usage).unwrap();
            assert_eq!(json["schemaVersion"], 1);
            assert_eq!(json["source"], "codex-app-server");
        }
    }

    #[test]
    fn resolves_default_codex_executable_name_when_undiscoverable() {
        let launch = resolve_codex_launch_with(&CodexLaunchEnv {
            is_windows: true,
            app_data: None,
            local_app_data: None,
            environment: vec![("Path".into(), String::new())],
        });
        assert_eq!(launch.command, PathBuf::from("codex.exe"));
        assert!(launch.args.is_empty());
    }

    #[test]
    fn resolves_versioned_codex_desktop_executable_outside_npm_shim() {
        let dir = TempDir::new().unwrap();
        let exe = dir
            .path()
            .join("OpenAI")
            .join("Codex")
            .join("bin")
            .join("versioned")
            .join("codex.exe");
        fs::create_dir_all(exe.parent().unwrap()).unwrap();
        fs::write(&exe, b"test").unwrap();

        let launch = resolve_codex_launch_with(&CodexLaunchEnv {
            is_windows: true,
            app_data: None,
            local_app_data: Some(dir.path().to_path_buf()),
            environment: vec![("Path".into(), String::new())],
        });
        assert_eq!(launch.command, exe);
        assert!(launch.args.is_empty());
    }

    #[test]
    fn accepts_string_numeric_rate_limit_fields() {
        let now = chrono::Utc
            .with_ymd_and_hms(2026, 6, 13, 4, 0, 0)
            .unwrap()
            .timestamp_millis();
        let rpc = serde_json::json!({
            "rateLimits": {
                "primary": { "usedPercent": "18", "windowDurationMins": "300" },
                "secondary": { "usedPercent": "36", "windowDurationMins": "10080" }
            }
        });
        let usage = parse_rate_limits_response(&rpc, now);
        let windows = usage.windows.unwrap();
        assert_eq!(windows.five_hour.unwrap().remaining_pct, Some(82.0));
        assert_eq!(windows.seven_day.unwrap().remaining_pct, Some(64.0));
        assert_eq!(usage.remaining_pct, Some(64.0));
    }

    #[test]
    fn parses_legacy_remaining_percentage_and_reset_text() {
        let usage = parse_codex_status(
            "\n    5h limit\n    69% left\n    Resets in 2h 14m\n    Weekly limit\n    42% left\n  ",
            1_000,
        );
        assert_eq!(usage.remaining_pct, Some(69.0));
        assert_eq!(usage.used_pct, Some(31.0));
        assert_eq!(usage.reset_text.as_deref(), Some("2h 14m"));
        assert_eq!(
            usage.windows.unwrap().seven_day.unwrap().remaining_pct,
            Some(42.0)
        );
        assert_eq!(usage.status, "Normal");
    }

    #[test]
    fn strips_terminal_ansi_styling_before_parsing() {
        let usage = parse_codex_status(
            "\u{001b}[32m5h limit: \u{001b}[1m69\u{001b}[22m% left (resets 15:23)\u{001b}[0m\n\u{001b}[36mWeekly limit: 42% left\u{001b}[0m",
            1_000,
        );
        let windows = usage.windows.unwrap();
        assert_eq!(windows.five_hour.unwrap().remaining_pct, Some(69.0));
        assert_eq!(windows.seven_day.unwrap().remaining_pct, Some(42.0));
        assert_eq!(usage.reset_text.as_deref(), Some("15:23"));
        assert_eq!(
            usage.raw.as_deref(),
            Some("5h limit: 69% left (resets 15:23)\nWeekly limit: 42% left")
        );
    }

    #[test]
    fn converts_explicitly_used_percentage() {
        let usage = parse_codex_status("Session: 25% used\nReset: 15:23", 1_000);
        assert_eq!(usage.remaining_pct, Some(75.0));
        assert_eq!(usage.used_pct, Some(25.0));
        assert_eq!(usage.reset_text.as_deref(), Some("15:23"));
    }

    #[test]
    fn parses_current_codex_cli_status_line() {
        let usage = parse_codex_status(
            "5h limit: [███████████████░░░░░] 75% left (resets 23:36)",
            1_000,
        );
        assert_eq!(usage.remaining_pct, Some(75.0));
        assert_eq!(usage.reset_text.as_deref(), Some("23:36"));
    }

    #[test]
    fn does_not_confuse_session_metadata_with_5h_limit() {
        let usage = parse_codex_status(
            "\n    Session: 019eb758-5ea6-7f23-a0a3-d6070790bf5f\n    5h limit: [████████████████████] 98% left (resets 04:41 on 12 Jun)\n    Weekly limit: [██████████████████░░] 91% left (resets 18:36 on 18 Jun)\n  ",
            1_000,
        );
        let five_hour = usage.windows.unwrap().five_hour.unwrap();
        assert_eq!(five_hour.remaining_pct, Some(98.0));
        assert_eq!(five_hour.reset_text.as_deref(), Some("04:41"));
        assert_eq!(usage.reset_text.as_deref(), Some("04:41"));
    }

    #[test]
    fn parses_5h_and_7d_status_lines() {
        let usage = parse_codex_status(
            "\n    5-hour window: 26% left (resets in 1h27m)\n    7-day window: 4% left (resets in 6d20h)\n  ",
            1_000,
        );
        let windows = usage.windows.unwrap();
        let five = windows.five_hour.unwrap();
        assert_eq!(five.remaining_pct, Some(26.0));
        assert_eq!(five.used_pct, Some(74.0));
        assert_eq!(five.reset_text.as_deref(), Some("1h27m"));

        let seven = windows.seven_day.unwrap();
        assert_eq!(seven.remaining_pct, Some(4.0));
        assert_eq!(seven.used_pct, Some(96.0));
        assert_eq!(seven.reset_text.as_deref(), Some("6d20h"));
    }

    #[test]
    fn returns_unavailable_when_no_percentage_or_refresh_message() {
        let unavail = parse_codex_status("Not logged in", 1_000);
        assert_eq!(unavail.remaining_pct, None);
        assert_eq!(unavail.status, "Unavailable");

        let refreshing = parse_codex_status(
            "Limits: refresh requested; run /status again shortly.",
            1_000,
        );
        assert_eq!(refreshing.remaining_pct, None);
        assert_eq!(refreshing.status, "Unavailable");
    }

    #[test]
    fn maps_app_server_rate_limits_and_single_weekly_window() {
        let now = chrono::Utc
            .with_ymd_and_hms(2026, 6, 13, 4, 0, 0)
            .unwrap()
            .timestamp_millis();
        let primary_reset = now + 2 * 60 * 60 * 1000;
        let secondary_reset = now + 3 * 24 * 60 * 60 * 1000;

        let usage = parse_rate_limits_response(
            &serde_json::json!({
                "rateLimits": {
                    "primary": { "usedPercent": 18, "resetsAt": primary_reset / 1000 },
                    "secondary": { "usedPercent": 36, "resetsAt": secondary_reset / 1000 }
                }
            }),
            now,
        );
        assert_eq!(usage.remaining_pct, Some(64.0));
        let windows = usage.windows.unwrap();
        let five = windows.five_hour.unwrap();
        assert_eq!(five.remaining_pct, Some(82.0));
        assert_eq!(five.reset_text.as_deref(), Some("2h"));
        assert_eq!(five.reset_clock, format_reset_clock(primary_reset));

        let seven = windows.seven_day.unwrap();
        assert_eq!(seven.remaining_pct, Some(64.0));
        assert_eq!(seven.reset_text.as_deref(), Some("3d"));
        assert_eq!(seven.reset_clock, format_reset_clock(secondary_reset));

        // Single primary weekly window (10080 mins) -> sevenDay only
        let now2 = chrono::Utc
            .with_ymd_and_hms(2026, 8, 5, 12, 0, 0)
            .unwrap()
            .timestamp_millis();
        let reset2 = (now2 + 2 * 24 * 60 * 60 * 1000) / 1000;
        let weekly_only = parse_rate_limits_response(
            &serde_json::json!({
                "rateLimits": {
                    "primary": {
                        "usedPercent": 51,
                        "windowDurationMins": 10080,
                        "resetsAt": reset2
                    },
                    "secondary": null
                }
            }),
            now2,
        );
        assert_eq!(weekly_only.remaining_pct, Some(49.0));
        let w2 = weekly_only.windows.unwrap();
        assert!(w2.five_hour.is_none());
        let seven2 = w2.seven_day.unwrap();
        assert_eq!(seven2.remaining_pct, Some(49.0));
        assert_eq!(seven2.reset_text.as_deref(), Some("2d"));
        assert_eq!(weekly_only.status, "Normal");
    }

    #[test]
    fn parses_codex_token_lines_keeping_max_per_turn() {
        let now = parse_iso_ms("2026-08-05T15:30:00").unwrap();
        let line = |iso: &str, turn: &str, tokens: u64| -> String {
            let ts = parse_iso_ms(iso).unwrap() / 1000;
            format!("{ts}\tsession turn_id={turn} total_usage_tokens={tokens}")
        };
        let usage = parse_codex_token_lines(
            &[
                line("2026-08-04T23:15:00", "turn-b", 180),
                line("2026-08-04T23:16:00", "turn-b", 250),
                line("2026-08-05T15:00:00", "turn-c", 80),
                "not-a-log-line".to_string(),
            ],
            now,
        );

        assert!(usage.available);
        assert!(usage.hourly.len() >= 2);
        assert_eq!(usage.daily.len(), 2);
        assert_eq!(usage.hourly.first().unwrap().tokens, 250);
        assert_eq!(usage.hourly.last().unwrap().tokens, 80);
        assert_eq!(usage.daily.first().unwrap().tokens, 250);
        assert_eq!(usage.daily.last().unwrap().tokens, 80);
        assert_eq!(usage.total_tokens, 330);
    }

    #[test]
    fn reads_codex_token_usage_from_readonly_sqlite() {
        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("logs_1.sqlite");
        let conn = Connection::open(&db_path).unwrap();
        conn.execute(
            "CREATE TABLE logs (ts INTEGER NOT NULL, target TEXT NOT NULL, feedback_log_body TEXT)",
            [],
        )
        .unwrap();

        let now = parse_iso_ms("2026-08-05T15:30:00").unwrap();
        let ts1 = parse_iso_ms("2026-08-04T23:15:00").unwrap() / 1000;
        let ts2 = parse_iso_ms("2026-08-04T23:16:00").unwrap() / 1000;
        let ts3 = parse_iso_ms("2026-08-05T15:00:00").unwrap() / 1000;
        let ts_old = parse_iso_ms("2026-06-01T10:00:00").unwrap() / 1000;

        conn.execute(
            "INSERT INTO logs (ts, target, feedback_log_body) VALUES (?1, ?2, ?3)",
            (
                ts1,
                "codex_core::session::turn",
                "post sampling token usage turn_id=t1 total_usage_tokens=180",
            ),
        )
        .unwrap();
        conn.execute(
            "INSERT INTO logs (ts, target, feedback_log_body) VALUES (?1, ?2, ?3)",
            (
                ts2,
                "codex_core::session::turn",
                "post sampling token usage turn_id=t1 total_usage_tokens=250",
            ),
        )
        .unwrap();
        conn.execute(
            "INSERT INTO logs (ts, target, feedback_log_body) VALUES (?1, ?2, ?3)",
            (
                ts3,
                "codex_core::session::turn",
                "post sampling token usage turn.id=t2 total_tokens=80",
            ),
        )
        .unwrap();
        // Outside 30d window and non-matching target should both be ignored
        conn.execute(
            "INSERT INTO logs (ts, target, feedback_log_body) VALUES (?1, ?2, ?3)",
            (
                ts_old,
                "codex_core::session::turn",
                "post sampling token usage turn_id=old total_usage_tokens=9999",
            ),
        )
        .unwrap();
        conn.execute(
            "INSERT INTO logs (ts, target, feedback_log_body) VALUES (?1, ?2, ?3)",
            (
                ts3,
                "other::target",
                "post sampling token usage turn_id=ignored total_usage_tokens=777",
            ),
        )
        .unwrap();
        drop(conn);

        // Unrelated db filename should be ignored by database_paths
        fs::write(dir.path().join("other.sqlite"), b"").unwrap();
        assert_eq!(database_paths(dir.path()), vec![db_path]);

        let usage = read_codex_token_usage_from_home(dir.path(), now);
        assert!(usage.available);
        assert_eq!(usage.total_tokens, 330);
    }

    #[tokio::test]
    async fn monitor_caches_success_and_degrades_to_cached_on_failure() {
        let monitor = CodexMonitor::new();
        let now = 1_788_609_600_000_i64;
        let ok_res = parse_rate_limits_response(
            &serde_json::json!({
                "rateLimits": {
                    "primary": { "usedPercent": 18, "windowDurationMins": 300 },
                    "secondary": { "usedPercent": 36, "windowDurationMins": 10080 }
                }
            }),
            now,
        );

        let first = monitor
            .read_usage_with_runner(true, || async { ok_res.clone() })
            .await;
        assert_eq!(first.status, "Normal");
        assert_eq!(first.remaining_pct, Some(64.0));

        // Cached hit without force should not invoke runner
        let cached_hit = monitor
            .read_usage_with_runner(false, || async {
                panic!("runner must not be called when cache is warm");
            })
            .await;
        assert_eq!(cached_hit.status, "Normal");

        // Forced failure should degrade to Cached preserving prior snapshot
        let degraded = monitor
            .read_usage_with_runner(true, || async {
                unavailable_usage("connection lost", now + 1000)
            })
            .await;
        assert_eq!(degraded.status, "Cached");
        assert_eq!(degraded.source, "codex-app-server-cache");
        assert_eq!(degraded.remaining_pct, Some(64.0));
        assert_eq!(degraded.raw.as_deref(), Some("connection lost"));
    }

    #[tokio::test]
    async fn jsonrpc_handshake_reads_rate_limits() {
        let (client_in, server_in) = tokio::io::duplex(4096);
        let (server_out, client_out) = tokio::io::duplex(4096);
        let (_server_err, client_err) = tokio::io::duplex(4096);

        let server = tokio::spawn(async move {
            let mut reader = BufReader::new(server_in).lines();
            let mut writer = server_out;

            let init_line = reader.next_line().await.unwrap().unwrap();
            let init_msg: Value = serde_json::from_str(&init_line).unwrap();
            assert_eq!(init_msg["id"], 1);
            assert_eq!(init_msg["method"], "initialize");

            writer
                .write_all(b"{\"id\":1,\"result\":{\"capabilities\":{}}}\n")
                .await
                .unwrap();

            let initialized_line = reader.next_line().await.unwrap().unwrap();
            let initialized_msg: Value = serde_json::from_str(&initialized_line).unwrap();
            assert_eq!(initialized_msg["method"], "initialized");

            let read_line = reader.next_line().await.unwrap().unwrap();
            let read_msg: Value = serde_json::from_str(&read_line).unwrap();
            assert_eq!(read_msg["id"], 2);
            assert_eq!(read_msg["method"], "account/rateLimits/read");

            let resp = serde_json::json!({
                "id": 2,
                "result": {
                    "rateLimitsByLimitId": {
                        "codex": {
                            "primary": { "usedPercent": 18, "windowDurationMins": 300 },
                            "secondary": { "usedPercent": 36, "windowDurationMins": 10080 }
                        }
                    }
                }
            });
            writer
                .write_all(format!("{resp}\n").as_bytes())
                .await
                .unwrap();
        });

        let summary =
            drive_codex_jsonrpc(client_in, client_out, client_err, Duration::from_secs(2)).await;
        server.await.unwrap();

        assert_eq!(summary.status, "Normal");
        assert_eq!(summary.remaining_pct, Some(64.0));
        let windows = summary.windows.unwrap();
        assert_eq!(windows.five_hour.unwrap().remaining_pct, Some(82.0));
        assert_eq!(windows.seven_day.unwrap().remaining_pct, Some(64.0));
    }

    #[tokio::test]
    async fn jsonrpc_detects_expired_token_on_stderr_and_timeouts() {
        let (client_in, _server_in) = tokio::io::duplex(1024);
        let (_server_out, client_out) = tokio::io::duplex(1024);
        let (mut server_err, client_err) = tokio::io::duplex(1024);

        server_err
            .write_all(b"fatal: refresh token was already used, please log out and sign in again\n")
            .await
            .unwrap();
        let summary =
            drive_codex_jsonrpc(client_in, client_out, client_err, Duration::from_secs(2)).await;
        assert_eq!(summary.status, "Unavailable");
        assert!(summary
            .raw
            .as_deref()
            .unwrap()
            .contains("Codex CLI login expired"));

        // Timeout test
        let (client_in2, _server_in2) = tokio::io::duplex(1024);
        let (_server_out2, client_out2) = tokio::io::duplex(1024);
        let (_server_err2, client_err2) = tokio::io::duplex(1024);
        let timed_out = drive_codex_jsonrpc(
            client_in2,
            client_out2,
            client_err2,
            Duration::from_millis(40),
        )
        .await;
        assert_eq!(timed_out.status, "Unavailable");
        assert_eq!(
            timed_out.raw.as_deref(),
            Some("Timed out reading Codex rate limits")
        );
    }
}
