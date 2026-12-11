use crate::model::DEFAULT_HEALTH_SYNC_PORT;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::Duration;

/// Windows Defender Firewall rule name used for WinPlate LAN health sync.
pub const HEALTH_SYNC_FIREWALL_RULE: &str = "WinPlate Health Sync";

const FALLBACK_WINDOWS_SYSTEM_ROOT: &str = r"C:\Windows";
const NETSH_TIMEOUT: Duration = Duration::from_secs(5);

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

/// Resolves the explicit `%SystemRoot%\System32\netsh.exe` path, falling back to
/// `C:\Windows\System32\netsh.exe` when `SystemRoot` is unset, empty, or non-absolute.
pub fn resolve_netsh_executable() -> PathBuf {
    let sys_root = std::env::var_os("SystemRoot").and_then(|value| value.into_string().ok());
    resolve_netsh_executable_from(sys_root.as_deref())
}

/// Resolves the explicit `netsh.exe` path from an optional `SystemRoot` value.
pub fn resolve_netsh_executable_from(system_root: Option<&str>) -> PathBuf {
    let base = system_root
        .map(str::trim)
        .filter(|root| !root.is_empty() && is_usable_system_root(root))
        .unwrap_or(FALLBACK_WINDOWS_SYSTEM_ROOT);
    PathBuf::from(base).join("System32").join("netsh.exe")
}

fn is_usable_system_root(root: &str) -> bool {
    #[cfg(windows)]
    {
        Path::new(root).is_absolute()
    }
    #[cfg(not(windows))]
    {
        Path::new(root).is_absolute()
            || (root.len() >= 3
                && root.as_bytes()[0].is_ascii_alphabetic()
                && root.as_bytes()[1] == b':'
                && matches!(root.as_bytes()[2], b'\\' | b'/'))
    }
}

/// Builds the `netsh` argument list used to inspect the health-sync firewall rule (with `verbose`
/// so `Program:` is included in output).
pub fn build_show_rule_args() -> Vec<String> {
    vec![
        "advfirewall".to_string(),
        "firewall".to_string(),
        "show".to_string(),
        "rule".to_string(),
        format!("name={HEALTH_SYNC_FIREWALL_RULE}"),
        "verbose".to_string(),
    ]
}

/// Builds the `netsh` argument list used to delete any stale/mismatched health-sync firewall rules.
pub fn build_delete_rule_args() -> Vec<String> {
    vec![
        "advfirewall".to_string(),
        "firewall".to_string(),
        "delete".to_string(),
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

#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct ParsedRuleBlock {
    inspection: FirewallRuleInspection,
    protocol: Option<String>,
    has_fields: bool,
}

fn parse_show_rule_blocks(raw_output: &str) -> Vec<ParsedRuleBlock> {
    let mut blocks: Vec<ParsedRuleBlock> = Vec::new();
    let mut current = ParsedRuleBlock {
        inspection: FirewallRuleInspection {
            present: true,
            raw_output: raw_output.to_string(),
            ..Default::default()
        },
        protocol: None,
        has_fields: false,
    };

    for line in raw_output.lines() {
        let Some((raw_key, raw_value)) = line.split_once(':') else {
            continue;
        };
        let key = raw_key.trim().to_ascii_lowercase();
        let value = raw_value.trim().to_string();
        if matches!(key.as_str(), "rule name" | "规则名称" | "規則名稱") {
            if current.has_fields {
                blocks.push(current);
                current = ParsedRuleBlock {
                    inspection: FirewallRuleInspection {
                        present: true,
                        raw_output: raw_output.to_string(),
                        ..Default::default()
                    },
                    protocol: None,
                    has_fields: false,
                };
            }
            continue;
        }
        if value.is_empty() {
            continue;
        }
        match key.as_str() {
            "enabled" | "已启用" | "已啟用" => {
                current.inspection.enabled = parse_enabled_value(&value);
                current.has_fields = true;
            }
            "direction" | "方向" => {
                current.inspection.direction = Some(value);
                current.has_fields = true;
            }
            "action" | "操作" | "動作" => {
                current.inspection.action = Some(value);
                current.has_fields = true;
            }
            "localport" | "本地端口" | "本機連接埠" => {
                current.inspection.local_port = Some(value);
                current.has_fields = true;
            }
            "protocol" | "协议" | "通訊協定" => {
                current.protocol = Some(value);
                current.has_fields = true;
            }
            "program" | "程序" | "程式" => {
                current.inspection.program = Some(value);
                current.has_fields = true;
            }
            "profiles" | "配置文件" | "設定檔" => {
                current.inspection.profiles = Some(value);
                current.has_fields = true;
            }
            _ => {}
        }
    }

    if current.has_fields || blocks.is_empty() {
        blocks.push(current);
    }
    blocks
}

fn parse_enabled_value(value: &str) -> Option<bool> {
    let trimmed = value.trim();
    if trimmed.eq_ignore_ascii_case("yes")
        || trimmed == "是"
        || trimmed.eq_ignore_ascii_case("true")
    {
        Some(true)
    } else if trimmed.eq_ignore_ascii_case("no")
        || trimmed == "否"
        || trimmed.eq_ignore_ascii_case("false")
    {
        Some(false)
    } else {
        None
    }
}

fn is_inbound_direction(value: &str) -> bool {
    let trimmed = value.trim();
    trimmed.eq_ignore_ascii_case("in")
        || trimmed.eq_ignore_ascii_case("inbound")
        || trimmed == "入"
        || trimmed == "輸入"
}

fn is_allow_action(value: &str) -> bool {
    let trimmed = value.trim();
    trimmed.eq_ignore_ascii_case("allow") || trimmed == "允许" || trimmed == "允許"
}

fn normalize_program_path(value: &str) -> String {
    value
        .trim()
        .trim_matches('"')
        .replace('/', "\\")
        .to_ascii_lowercase()
}

fn rule_matches_expected(block: &ParsedRuleBlock, exe_path: &str, port: u16) -> bool {
    if block.inspection.enabled != Some(true) {
        return false;
    }

    let Some(local_port) = block.inspection.local_port.as_deref() else {
        return false;
    };
    if local_port.trim().parse::<u16>().ok() != Some(port) {
        return false;
    }

    let Some(program) = block.inspection.program.as_deref() else {
        return false;
    };
    if normalize_program_path(program) != normalize_program_path(exe_path) {
        return false;
    }

    if let Some(direction) = block.inspection.direction.as_deref() {
        if !is_inbound_direction(direction) {
            return false;
        }
    }
    if let Some(action) = block.inspection.action.as_deref() {
        if !is_allow_action(action) {
            return false;
        }
    }
    if let Some(protocol) = block.protocol.as_deref() {
        if !protocol.trim().eq_ignore_ascii_case("tcp") {
            return false;
        }
    }

    true
}

/// Parses key/value details from `netsh advfirewall firewall show rule` output.
pub fn parse_show_rule_output(present: bool, raw_output: &str) -> FirewallRuleInspection {
    if !present {
        return FirewallRuleInspection {
            present: false,
            raw_output: raw_output.to_string(),
            ..Default::default()
        };
    }

    parse_show_rule_blocks(raw_output)
        .into_iter()
        .next()
        .map(|block| block.inspection)
        .unwrap_or_else(|| FirewallRuleInspection {
            present: true,
            raw_output: raw_output.to_string(),
            ..Default::default()
        })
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
    let rule_existed = match run_command(show_args).await {
        Ok(show_output) => {
            let blocks = parse_show_rule_blocks(&show_output);
            if blocks.len() == 1 && rule_matches_expected(&blocks[0], program, port) {
                return FirewallRuleOutcome {
                    applied: true,
                    reason: "already-present".to_string(),
                    rule_name: Some(HEALTH_SYNC_FIREWALL_RULE.to_string()),
                };
            }
            if let Err(err) = run_command(build_delete_rule_args()).await {
                let trimmed = err.trim();
                return FirewallRuleOutcome {
                    applied: false,
                    reason: if trimmed.is_empty() {
                        "netsh-failed".to_string()
                    } else {
                        trimmed.to_string()
                    },
                    rule_name: None,
                };
            }
            true
        }
        Err(_) => false,
    };

    let add_args = build_add_rule_args(program, port);
    match run_command(add_args).await {
        Ok(_) => FirewallRuleOutcome {
            applied: true,
            reason: if rule_existed {
                "updated".to_string()
            } else {
                "created".to_string()
            },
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
    let netsh_exe = resolve_netsh_executable();
    run_command_with_timeout(&netsh_exe, args, NETSH_TIMEOUT).await
}

async fn run_command_with_timeout(
    exe: &Path,
    args: &[String],
    timeout: Duration,
) -> Result<String, String> {
    let mut cmd = tokio::process::Command::new(exe);
    cmd.args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let output: Output = match tokio::time::timeout(timeout, cmd.output()).await {
        Ok(result) => result.map_err(|err| err.to_string())?,
        Err(_) => return Err("netsh-timed-out".to_string()),
    };
    let stdout = decode_console_output(&output.stdout);
    let stderr = decode_console_output(&output.stderr);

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

fn decode_console_output(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    if let Ok(utf8) = std::str::from_utf8(bytes) {
        return utf8.trim().to_string();
    }
    #[cfg(windows)]
    if let Some(decoded) = decode_oem_bytes_windows(bytes) {
        return decoded.trim().to_string();
    }
    String::from_utf8_lossy(bytes).trim().to_string()
}

#[cfg(windows)]
fn decode_oem_bytes_windows(bytes: &[u8]) -> Option<String> {
    use windows::Win32::Globalization::{
        MultiByteToWideChar, CP_OEMCP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS,
    };

    if bytes.is_empty() {
        return Some(String::new());
    }
    // SAFETY: Querying required UTF-16 code unit count for `bytes` under `CP_OEMCP`.
    let required =
        unsafe { MultiByteToWideChar(CP_OEMCP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), bytes, None) };
    if required <= 0 {
        return None;
    }
    let mut wide = vec![0u16; required as usize];
    // SAFETY: `wide` has exact capacity `required` reported by the first call.
    let written = unsafe {
        MultiByteToWideChar(
            CP_OEMCP,
            MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0),
            bytes,
            Some(&mut wide),
        )
    };
    if written <= 0 {
        return None;
    }
    Some(String::from_utf16_lossy(&wide[..written as usize]))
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
    async fn returns_already_present_when_show_rule_matches_program_port_and_enabled() {
        let mut calls = Vec::new();
        let result = ensure_health_sync_firewall_rule_with(
            r"C:\Apps\WinPlate\WinPlate.exe",
            DEFAULT_HEALTH_SYNC_PORT,
            "win32",
            |args| {
                calls.push(args);
                async {
                    Ok("\
Rule Name:                            WinPlate Health Sync
----------------------------------------------------------------------
Enabled:                              Yes
Direction:                            In
Profiles:                             Private
LocalPort:                            8766
Protocol:                             TCP
Program:                              c:\\apps\\winplate\\winplate.exe
Action:                               Allow
"
                    .to_string())
                }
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
    async fn replaces_stale_disabled_wrong_program_or_wrong_port_rule() {
        let stale_outputs = [
            // Disabled rule
            "\
Rule Name: WinPlate Health Sync
Enabled: No
Direction: In
LocalPort: 8766
Protocol: TCP
Program: C:\\Apps\\WinPlate\\WinPlate.exe
Action: Allow
",
            // Old executable path
            "\
Rule Name: WinPlate Health Sync
Enabled: Yes
Direction: In
LocalPort: 8766
Protocol: TCP
Program: C:\\Old\\WinPlate.exe
Action: Allow
",
            // Wrong port
            "\
Rule Name: WinPlate Health Sync
Enabled: Yes
Direction: In
LocalPort: 9999
Protocol: TCP
Program: C:\\Apps\\WinPlate\\WinPlate.exe
Action: Allow
",
            // Unparsed / incomplete rule output (must NOT blindly accept by name alone)
            "Rule Name: WinPlate Health Sync\n",
        ];

        for stale in stale_outputs {
            let mut calls = Vec::new();
            let result = ensure_health_sync_firewall_rule_with(
                r"C:\Apps\WinPlate\WinPlate.exe",
                DEFAULT_HEALTH_SYNC_PORT,
                "win32",
                |args| {
                    let is_show = args.iter().any(|arg| arg == "show");
                    let is_delete = args.iter().any(|arg| arg == "delete");
                    calls.push(args);
                    let output = stale.to_string();
                    async move {
                        if is_show {
                            Ok(output)
                        } else if is_delete {
                            Ok("Deleted 1 rule(s).".to_string())
                        } else {
                            Ok("Ok.".to_string())
                        }
                    }
                },
            )
            .await;

            assert_eq!(calls.len(), 3);
            assert_eq!(calls[0], build_show_rule_args());
            assert_eq!(calls[1], build_delete_rule_args());
            assert_eq!(
                calls[2],
                build_add_rule_args(r"C:\Apps\WinPlate\WinPlate.exe", DEFAULT_HEALTH_SYNC_PORT)
            );
            assert_eq!(
                result,
                FirewallRuleOutcome {
                    applied: true,
                    reason: "updated".to_string(),
                    rule_name: Some(HEALTH_SYNC_FIREWALL_RULE.to_string()),
                }
            );
        }
    }

    #[tokio::test]
    async fn accepts_localized_chinese_rule_output() {
        let result = ensure_health_sync_firewall_rule_with(
            r"C:\Apps\WinPlate\WinPlate.exe",
            DEFAULT_HEALTH_SYNC_PORT,
            "win32",
            |_args| async {
                Ok("\
规则名称:                             WinPlate Health Sync
----------------------------------------------------------------------
已启用:                               是
方向:                                 入
配置文件:                             专用
协议:                                 TCP
本地端口:                             8766
程序:                                 C:\\Apps\\WinPlate\\WinPlate.exe
操作:                                 允许
"
                .to_string())
            },
        )
        .await;

        assert_eq!(
            result,
            FirewallRuleOutcome {
                applied: true,
                reason: "already-present".to_string(),
                rule_name: Some(HEALTH_SYNC_FIREWALL_RULE.to_string()),
            }
        );
    }

    #[test]
    fn resolves_explicit_system_root_netsh_path_with_fallback() {
        let custom = resolve_netsh_executable_from(Some(r"D:\WinRoot"));
        assert!(custom.to_string_lossy().starts_with(r"D:\WinRoot"));
        assert!(custom.ends_with("netsh.exe"));

        let fallback_none = resolve_netsh_executable_from(None);
        assert!(fallback_none.to_string_lossy().starts_with(r"C:\Windows"));
        assert!(fallback_none.ends_with("netsh.exe"));

        let fallback_blank = resolve_netsh_executable_from(Some("   "));
        assert_eq!(fallback_blank, fallback_none);

        let fallback_relative = resolve_netsh_executable_from(Some("Windows"));
        assert_eq!(fallback_relative, fallback_none);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn run_command_with_timeout_kills_slow_process() {
        let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
        let ping_exe = PathBuf::from(system_root).join("System32").join("ping.exe");
        let args = vec!["-n".to_string(), "6".to_string(), "127.0.0.1".to_string()];
        let start = std::time::Instant::now();
        let err = run_command_with_timeout(&ping_exe, &args, Duration::from_millis(80))
            .await
            .unwrap_err();
        assert_eq!(err, "netsh-timed-out");
        assert!(start.elapsed() < Duration::from_secs(2));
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
