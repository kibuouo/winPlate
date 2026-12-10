use crate::model::DEFAULT_HEALTH_SYNC_PORT;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::process::Output;

/// Windows Defender Firewall rule name used for WinPlate LAN health sync.
pub const HEALTH_SYNC_FIREWALL_RULE: &str = "WinPlate Health Sync";

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Result of inspecting or ensuring the `"WinPlate Health Sync"` firewall rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FirewallRuleOutcome {
    pub applied: bool,
    pub reason: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rule_name: Option<String>,
}

/// Parsed fields from `netsh advfirewall firewall show rule name="WinPlate Health Sync"`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FirewallRuleInspection {
    pub present: bool,
    pub enabled: Option<bool>,
    pub direction: Option<String>,
    pub action: Option<String>,
    pub local_port: Option<String>,
    pub program: Option<String>,
    pub profiles: Option<String>,
    pub raw_output: String,
}

/// Builds the `netsh` argument list used to inspect the health-sync firewall rule.
pub fn build_show_rule_args() -> Vec<String> {
    vec![
        "advfirewall".to_string(),
        "firewall".to_string(),
        "show".to_string(),
        "rule".to_string(),
        format!("name={HEALTH_SYNC_FIREWALL_RULE}"),
    ]
}

/// Builds the `netsh` argument list used to create the inbound private-profile TCP rule.
pub fn build_add_rule_args(exe_path: &str, port: u16) -> Vec<String> {
    vec![
        "advfirewall".to_string(),
        "firewall".to_string(),
        "add".to_string(),
        "rule".to_string(),
        format!("name={HEALTH_SYNC_FIREWALL_RULE}"),
        "dir=in".to_string(),
        "action=allow".to_string(),
        "protocol=TCP".to_string(),
        format!("localport={port}"),
        "profile=private".to_string(),
        format!("program={exe_path}"),
    ]
}

/// Parses key/value details from `netsh advfirewall firewall show rule` output.
pub fn parse_show_rule_output(present: bool, raw_output: &str) -> FirewallRuleInspection {
    let mut inspection = FirewallRuleInspection {
        present,
        raw_output: raw_output.to_string(),
        ..Default::default()
    };
    if !present {
        return inspection;
    }

    for line in raw_output.lines() {
        let Some((raw_key, raw_value)) = line.split_once(':') else {
            continue;
        };
        let key = raw_key.trim().to_ascii_lowercase();
        let value = raw_value.trim().to_string();
        if value.is_empty() {
            continue;
        }
        match key.as_str() {
            "enabled" => {
                inspection.enabled = Some(value.eq_ignore_ascii_case("yes"));
            }
            "direction" => inspection.direction = Some(value),
            "action" => inspection.action = Some(value),
            "localport" => inspection.local_port = Some(value),
            "program" => inspection.program = Some(value),
            "profiles" => inspection.profiles = Some(value),
            _ => {}
        }
    }
    inspection
}

/// Inspects whether the `"WinPlate Health Sync"` rule exists via `netsh`.
pub async fn inspect_health_sync_firewall_rule() -> FirewallRuleInspection {
    if !cfg!(windows) {
        return FirewallRuleInspection::default();
    }
    let args = build_show_rule_args();
    match run_netsh(&args).await {
        Ok(text) => parse_show_rule_output(true, &text),
        Err(_) => FirewallRuleInspection::default(),
    }
}

/// Ensures the Windows Defender Firewall private inbound TCP rule exists for the current executable.
pub async fn ensure_current_exe_firewall_rule(port: u16) -> FirewallRuleOutcome {
    let exe = std::env::current_exe()
        .ok()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    ensure_health_sync_firewall_rule(&exe, port).await
}

/// Ensures the `"WinPlate Health Sync"` inbound firewall rule exists on Windows.
///
/// Mirrors `apps/Windows/src/main/healthSyncFirewall.js`:
/// - Non-Windows platforms return `{ applied: false, reason: "unsupported-platform" }`.
/// - Empty `exe_path` or `port == 0` returns `{ applied: false, reason: "invalid-rule" }`.
/// - Existing rule returns `{ applied: true, reason: "already-present", ruleName }`.
/// - Missing rule runs `netsh advfirewall firewall add rule ...` with `profile=private`.
pub async fn ensure_health_sync_firewall_rule(
    exe_path: impl AsRef<Path>,
    port: u16,
) -> FirewallRuleOutcome {
    let exe = exe_path.as_ref().to_string_lossy().into_owned();
    let platform = if cfg!(windows) {
        "win32"
    } else {
        std::env::consts::OS
    };
    ensure_health_sync_firewall_rule_with(&exe, port, platform, |args| async move {
        run_netsh(&args).await
    })
    .await
}

/// Testable core for `ensure_health_sync_firewall_rule` with injectable platform and `netsh` runner.
pub async fn ensure_health_sync_firewall_rule_with<F, Fut>(
    exe_path: &str,
    port: u16,
    platform: &str,
    mut run_command: F,
) -> FirewallRuleOutcome
where
    F: FnMut(Vec<String>) -> Fut,
    Fut: std::future::Future<Output = Result<String, String>>,
{
    if platform != "win32" {
        return FirewallRuleOutcome {
            applied: false,
            reason: "unsupported-platform".to_string(),
            rule_name: None,
        };
    }

    let program = exe_path.trim();
    if program.is_empty() || port == 0 {
        return FirewallRuleOutcome {
            applied: false,
            reason: "invalid-rule".to_string(),
            rule_name: None,
        };
    }

    let show_args = build_show_rule_args();
    if run_command(show_args).await.is_ok() {
        return FirewallRuleOutcome {
            applied: true,
            reason: "already-present".to_string(),
            rule_name: Some(HEALTH_SYNC_FIREWALL_RULE.to_string()),
        };
    }

    let add_args = build_add_rule_args(program, port);
    match run_command(add_args).await {
        Ok(_) => FirewallRuleOutcome {
            applied: true,
            reason: "created".to_string(),
            rule_name: Some(HEALTH_SYNC_FIREWALL_RULE.to_string()),
        },
        Err(err) => {
            let trimmed = err.trim();
            FirewallRuleOutcome {
                applied: false,
                reason: if trimmed.is_empty() {
                    "netsh-failed".to_string()
                } else {
                    trimmed.to_string()
                },
                rule_name: None,
            }
        }
    }
}

/// Convenience helper returning the default port (`8766`) when `port` is `None`.
pub fn resolve_firewall_port(port: Option<u16>) -> u16 {
    port.unwrap_or(DEFAULT_HEALTH_SYNC_PORT)
}

async fn run_netsh(args: &[String]) -> Result<String, String> {
    let mut cmd = tokio::process::Command::new("netsh");
    cmd.args(args);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let output: Output = cmd.output().await.map_err(|err| err.to_string())?;
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();

    if output.status.success() {
        Ok(stdout)
    } else if !stderr.is_empty() {
        Err(stderr)
    } else if !stdout.is_empty() {
        Err(stdout)
    } else {
        Err("netsh-failed".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn skips_non_windows_platforms() {
        let mut called = false;
        let result = ensure_health_sync_firewall_rule_with(
            r"C:\Apps\WinPlate\WinPlate.exe",
            DEFAULT_HEALTH_SYNC_PORT,
            "darwin",
            |_args| {
                called = true;
                async { Err("should not be called".to_string()) }
            },
        )
        .await;

        assert!(!called);
        assert_eq!(
            result,
            FirewallRuleOutcome {
                applied: false,
                reason: "unsupported-platform".to_string(),
                rule_name: None,
            }
        );
    }

    #[tokio::test]
    async fn rejects_empty_exe_or_zero_port() {
        let empty_exe = ensure_health_sync_firewall_rule_with(
            "   ",
            DEFAULT_HEALTH_SYNC_PORT,
            "win32",
            |_args| async { Ok(String::new()) },
        )
        .await;
        assert_eq!(
            empty_exe,
            FirewallRuleOutcome {
                applied: false,
                reason: "invalid-rule".to_string(),
                rule_name: None,
            }
        );

        let zero_port = ensure_health_sync_firewall_rule_with(
            r"C:\Apps\WinPlate\WinPlate.exe",
            0,
            "win32",
            |_args| async { Ok(String::new()) },
        )
        .await;
        assert_eq!(
            zero_port,
            FirewallRuleOutcome {
                applied: false,
                reason: "invalid-rule".to_string(),
                rule_name: None,
            }
        );
    }

    #[tokio::test]
    async fn returns_already_present_when_show_rule_succeeds() {
        let mut calls = Vec::new();
        let result = ensure_health_sync_firewall_rule_with(
            r"C:\Apps\WinPlate\WinPlate.exe",
            DEFAULT_HEALTH_SYNC_PORT,
            "win32",
            |args| {
                calls.push(args);
                async { Ok("Rule Name: WinPlate Health Sync".to_string()) }
            },
        )
        .await;

        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0], build_show_rule_args());
        assert_eq!(
            result,
            FirewallRuleOutcome {
                applied: true,
                reason: "already-present".to_string(),
                rule_name: Some(HEALTH_SYNC_FIREWALL_RULE.to_string()),
            }
        );
    }

    #[tokio::test]
    async fn adds_private_inbound_rule_when_missing() {
        let mut calls = Vec::new();
        let result = ensure_health_sync_firewall_rule_with(
            r"C:\Apps\WinPlate\WinPlate.exe",
            DEFAULT_HEALTH_SYNC_PORT,
            "win32",
            |args| {
                let is_show = args.iter().any(|arg| arg == "show");
                calls.push(args);
                async move {
                    if is_show {
                        Err("No rules match the specified criteria.".to_string())
                    } else {
                        Ok("Ok.".to_string())
                    }
                }
            },
        )
        .await;

        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0], build_show_rule_args());
        assert_eq!(
            calls[1],
            vec![
                "advfirewall",
                "firewall",
                "add",
                "rule",
                "name=WinPlate Health Sync",
                "dir=in",
                "action=allow",
                "protocol=TCP",
                "localport=8766",
                "profile=private",
                r"program=C:\Apps\WinPlate\WinPlate.exe",
            ]
        );
        assert_eq!(
            result,
            FirewallRuleOutcome {
                applied: true,
                reason: "created".to_string(),
                rule_name: Some(HEALTH_SYNC_FIREWALL_RULE.to_string()),
            }
        );
    }

    #[tokio::test]
    async fn reports_failure_reason_when_netsh_add_fails() {
        let result = ensure_health_sync_firewall_rule_with(
            r"C:\Apps\WinPlate\WinPlate.exe",
            DEFAULT_HEALTH_SYNC_PORT,
            "win32",
            |args| {
                let is_show = args.iter().any(|arg| arg == "show");
                async move {
                    if is_show {
                        Err("missing".to_string())
                    } else {
                        Err("The requested operation requires elevation.".to_string())
                    }
                }
            },
        )
        .await;

        assert_eq!(
            result,
            FirewallRuleOutcome {
                applied: false,
                reason: "The requested operation requires elevation.".to_string(),
                rule_name: None,
            }
        );
    }

    #[test]
    fn parses_netsh_show_rule_output() {
        let sample = "\
Rule Name:                            WinPlate Health Sync
----------------------------------------------------------------------
Enabled:                              Yes
Direction:                            In
Profiles:                             Private
LocalPort:                            8766
Protocol:                             TCP
Program:                              C:\\Apps\\WinPlate\\WinPlate.exe
Action:                               Allow
";
        let parsed = parse_show_rule_output(true, sample);
        assert!(parsed.present);
        assert_eq!(parsed.enabled, Some(true));
        assert_eq!(parsed.direction.as_deref(), Some("In"));
        assert_eq!(parsed.profiles.as_deref(), Some("Private"));
        assert_eq!(parsed.local_port.as_deref(), Some("8766"));
        assert_eq!(
            parsed.program.as_deref(),
            Some(r"C:\Apps\WinPlate\WinPlate.exe")
        );
        assert_eq!(parsed.action.as_deref(), Some("Allow"));
    }
}
