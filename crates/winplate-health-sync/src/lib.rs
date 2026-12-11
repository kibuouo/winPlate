//! WinPlate LAN health-sync server, LAN IPv4 ranking, payload models, and Windows firewall helper.

pub mod firewall;
pub mod lan;
pub mod model;
pub mod server;

pub use firewall::{
    build_add_rule_args, build_delete_rule_args, build_show_rule_args,
    ensure_current_exe_firewall_rule, ensure_health_sync_firewall_rule,
    ensure_health_sync_firewall_rule_with, inspect_health_sync_firewall_rule,
    parse_show_rule_output, resolve_firewall_port, resolve_netsh_executable,
    resolve_netsh_executable_from, FirewallRuleInspection, FirewallRuleOutcome,
    HEALTH_SYNC_FIREWALL_RULE,
};
pub use lan::{
    get_lan_ipv4_addresses, is_benchmark_or_proxy_fake_ipv4, is_cgnat_ipv4, is_link_local_ipv4,
    is_virtual_interface_name, lan_address_priority, lan_address_priority_with_description,
    rank_lan_ipv4_addresses, NetworkInterfaceAddress,
};
pub use model::{
    build_health_pairing_payload, build_metric_freshness, build_pairing_uri,
    merge_desktop_status_snapshot, metric_freshness, normalize_desktop_status_snapshot,
    normalize_health_payload, parse_health_pairing_payload, DesktopBalanceSnapshot,
    DesktopGitHubSnapshot, DesktopMailSnapshot, DesktopQuotaSnapshot, DesktopStatusSnapshot,
    DesktopWeatherAlert, DesktopWeatherSnapshot, ErrorResponse, HealthCheckResponse,
    HealthFreshness, HealthSyncConnectionState, HealthSyncError, HealthSyncPayload,
    HealthSyncResponse, HealthSyncStatus, MetricFreshness, MetricFreshnessState,
    ParsedPairingPayload, DEFAULT_HEALTH_SYNC_PORT, DESKTOP_STATUS_SCHEMA_VERSION,
    HEALTH_SYNC_SCHEMA_VERSION, HEART_RATE_HISTORY_FILE_NAME, MAX_BODY_BYTES,
    MIN_HEALTH_SYNC_TOKEN_LEN, STALE_AFTER_MS,
};
pub use server::{
    HealthSyncConfig, HealthSyncServer, HealthUpdateCallback, NetworkAddressesProvider,
    NowMillisProvider,
};
