use std::net::Ipv4Addr;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::common::{now_millis, SingleFlight};

pub const SAMPLE_MAX_AGE_MS: i64 = 15_000;
pub const MIN_SAMPLE_INTERVAL_MS: i64 = 500;
pub const SMOOTHING_ALPHA: f64 = 0.45;
pub const PING_TARGETS: [&str; 3] = ["1.1.1.1", "223.5.5.5", "114.114.114.114"];
pub const PING_TIMEOUT_MS: u32 = 1_200;
pub const HIGH_LATENCY_MS: u64 = 150;

/// Normalized interface statistics used for adapter filtering and byte-rate computation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdapterStats {
    pub name: String,
    pub is_up: bool,
    pub hardware_interface: bool,
    pub filter_interface: bool,
    pub is_loopback: bool,
    pub interface_description: String,
    pub received_bytes: u64,
    pub sent_bytes: u64,
}

/// Previous byte counter snapshot for EMA calculation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpeedSample {
    pub received_bytes: u64,
    pub sent_bytes: u64,
    pub timestamp_ms: i64,
}

/// Network speed & latency telemetry matching `networkSpeed.js` and `app.js`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NetworkSpeedSnapshot {
    pub download_bytes_per_second: Option<u64>,
    pub upload_bytes_per_second: Option<u64>,
    pub latency_ms: Option<u64>,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub updated_at: i64,
}

pub fn empty_speed(status: &str, error: Option<String>, now_ms: i64) -> NetworkSpeedSnapshot {
    NetworkSpeedSnapshot {
        download_bytes_per_second: None,
        upload_bytes_per_second: None,
        latency_ms: None,
        status: status.to_string(),
        error,
        updated_at: now_ms,
    }
}

/// Normalizes a finite non-negative latency number to rounded milliseconds.
pub fn normalize_latency_ms(value: Option<f64>) -> Option<u64> {
    let num = value?;
    if !num.is_finite() || num < 0.0 {
        return None;
    }
    Some(num.round() as u64)
}

/// Parses a string/optional numeric latency value into rounded milliseconds.
pub fn parse_latency_ms_str(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    trimmed
        .parse::<f64>()
        .ok()
        .and_then(|n| normalize_latency_ms(Some(n)))
}

pub fn network_status_from_latency(latency_ms: Option<u64>) -> &'static str {
    match latency_ms {
        Some(ms) if ms >= HIGH_LATENCY_MS => "延迟高",
        _ => "正常",
    }
}

fn contains_loopback(text: &str) -> bool {
    text.to_ascii_lowercase().contains("loopback")
}

fn is_loopback_adapter(row: &AdapterStats) -> bool {
    row.is_loopback || contains_loopback(&row.name) || contains_loopback(&row.interface_description)
}

/// Selects active non-loopback non-filter adapters, preferring hardware interfaces.
pub fn choose_effective_adapters(rows: &[AdapterStats]) -> Vec<AdapterStats> {
    let up_rows: Vec<AdapterStats> = rows
        .iter()
        .filter(|row| row.is_up && !row.filter_interface && !is_loopback_adapter(row))
        .cloned()
        .collect();

    let physical_rows: Vec<AdapterStats> = up_rows
        .iter()
        .filter(|row| row.hardware_interface)
        .cloned()
        .collect();

    if physical_rows.is_empty() {
        up_rows
    } else {
        physical_rows
    }
}

/// Stateful EMA throughput calculator (`alpha = 0.45`, min interval `500ms`, max age `15s`).
#[derive(Debug, Default)]
pub struct RateCalculator {
    previous_sample: Option<SpeedSample>,
    smoothed_download: f64,
    smoothed_upload: f64,
}

impl RateCalculator {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        self.previous_sample = None;
        self.smoothed_download = 0.0;
        self.smoothed_upload = 0.0;
    }

    pub fn set_previous_sample(&mut self, sample: Option<SpeedSample>) {
        self.previous_sample = sample;
    }

    pub fn calculate_rate(
        &mut self,
        adapters: &[AdapterStats],
        latency_ms: Option<u64>,
        now_ms: i64,
    ) -> NetworkSpeedSnapshot {
        if adapters.is_empty() {
            self.previous_sample = None;
            return empty_speed("无连接", Some(String::new()), now_ms);
        }

        let received_bytes = adapters
            .iter()
            .fold(0u64, |sum, row| sum.saturating_add(row.received_bytes));
        let sent_bytes = adapters
            .iter()
            .fold(0u64, |sum, row| sum.saturating_add(row.sent_bytes));

        let previous = self.previous_sample;
        self.previous_sample = Some(SpeedSample {
            received_bytes,
            sent_bytes,
            timestamp_ms: now_ms,
        });

        let Some(prev) = previous else {
            self.smoothed_download = 0.0;
            self.smoothed_upload = 0.0;
            return NetworkSpeedSnapshot {
                download_bytes_per_second: Some(0),
                upload_bytes_per_second: Some(0),
                latency_ms,
                status: network_status_from_latency(latency_ms).to_string(),
                error: None,
                updated_at: now_ms,
            };
        };

        let elapsed_ms = now_ms - prev.timestamp_ms;
        if !(MIN_SAMPLE_INTERVAL_MS..=SAMPLE_MAX_AGE_MS).contains(&elapsed_ms) {
            self.smoothed_download = 0.0;
            self.smoothed_upload = 0.0;
            return NetworkSpeedSnapshot {
                download_bytes_per_second: Some(0),
                upload_bytes_per_second: Some(0),
                latency_ms,
                status: network_status_from_latency(latency_ms).to_string(),
                error: None,
                updated_at: now_ms,
            };
        }

        let elapsed_seconds = elapsed_ms as f64 / 1000.0;
        let raw_download =
            received_bytes.saturating_sub(prev.received_bytes) as f64 / elapsed_seconds;
        let raw_upload = sent_bytes.saturating_sub(prev.sent_bytes) as f64 / elapsed_seconds;

        self.smoothed_download = if self.smoothed_download > 0.0 {
            self.smoothed_download * (1.0 - SMOOTHING_ALPHA) + raw_download * SMOOTHING_ALPHA
        } else {
            raw_download
        };
        self.smoothed_upload = if self.smoothed_upload > 0.0 {
            self.smoothed_upload * (1.0 - SMOOTHING_ALPHA) + raw_upload * SMOOTHING_ALPHA
        } else {
            raw_upload
        };

        NetworkSpeedSnapshot {
            download_bytes_per_second: Some(self.smoothed_download.round() as u64),
            upload_bytes_per_second: Some(self.smoothed_upload.round() as u64),
            latency_ms,
            status: network_status_from_latency(latency_ms).to_string(),
            error: None,
            updated_at: now_ms,
        }
    }
}

#[cfg(windows)]
mod platform {
    use std::ffi::c_void;
    use std::net::Ipv4Addr;
    use std::ptr::{addr_of, null_mut};

    use windows::Win32::Foundation::{HANDLE, NO_ERROR};
    use windows::Win32::NetworkManagement::IpHelper::{
        FreeMibTable, GetIfTable2, IcmpCloseHandle, IcmpCreateFile, IcmpSendEcho, ICMP_ECHO_REPLY,
        IF_TYPE_SOFTWARE_LOOPBACK, IP_SUCCESS, MIB_IF_ROW2, MIB_IF_TABLE2,
    };
    use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;

    use super::{choose_effective_adapters, AdapterStats, PING_TARGETS, PING_TIMEOUT_MS};

    const FLAG_HARDWARE_INTERFACE: u8 = 0x01;
    const FLAG_FILTER_INTERFACE: u8 = 0x02;

    struct MibTableGuard(*mut MIB_IF_TABLE2);

    impl Drop for MibTableGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { FreeMibTable(self.0.cast::<c_void>()) };
            }
        }
    }

    struct IcmpHandleGuard(HANDLE);

    impl Drop for IcmpHandleGuard {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                unsafe {
                    let _ = IcmpCloseHandle(self.0);
                }
            }
        }
    }

    fn utf16_cstr(buf: &[u16]) -> String {
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..len]).trim().to_string()
    }

    pub(super) fn read_windows_adapter_totals() -> Result<Vec<AdapterStats>, String> {
        let mut table_ptr: *mut MIB_IF_TABLE2 = null_mut();
        let err = unsafe { GetIfTable2(&mut table_ptr) };
        if err != NO_ERROR || table_ptr.is_null() {
            return Err(format!("GetIfTable2 failed with WIN32_ERROR({})", err.0));
        }
        let _guard = MibTableGuard(table_ptr);

        let count = unsafe { (*table_ptr).NumEntries as usize };
        let base_ptr = unsafe { addr_of!((*table_ptr).Table).cast::<MIB_IF_ROW2>() };
        let mut rows = Vec::with_capacity(count);

        for idx in 0..count {
            let row = unsafe { &*base_ptr.add(idx) };
            let flags = row.InterfaceAndOperStatusFlags._bitfield;
            rows.push(AdapterStats {
                name: utf16_cstr(&row.Alias),
                is_up: row.OperStatus == IfOperStatusUp,
                hardware_interface: (flags & FLAG_HARDWARE_INTERFACE) != 0,
                filter_interface: (flags & FLAG_FILTER_INTERFACE) != 0,
                is_loopback: row.Type == IF_TYPE_SOFTWARE_LOOPBACK,
                interface_description: utf16_cstr(&row.Description),
                received_bytes: row.InOctets,
                sent_bytes: row.OutOctets,
            });
        }

        Ok(choose_effective_adapters(&rows))
    }

    pub(super) fn ping_ipv4(handle: HANDLE, target: Ipv4Addr, timeout_ms: u32) -> Option<u64> {
        const PAYLOAD: &[u8] = b"winplate-ping-0123456789abcdef01";
        let reply_bytes = std::mem::size_of::<ICMP_ECHO_REPLY>() + PAYLOAD.len() + 64;
        let mut reply_buf = vec![0u64; reply_bytes.div_ceil(8)];
        let dest_addr = u32::from_ne_bytes(target.octets());

        let count = unsafe {
            IcmpSendEcho(
                handle,
                dest_addr,
                PAYLOAD.as_ptr().cast::<c_void>(),
                PAYLOAD.len() as u16,
                None,
                reply_buf.as_mut_ptr().cast::<c_void>(),
                (reply_buf.len() * std::mem::size_of::<u64>()) as u32,
                timeout_ms,
            )
        };
        if count == 0 {
            return None;
        }
        let reply = unsafe { &*(reply_buf.as_ptr().cast::<ICMP_ECHO_REPLY>()) };
        if reply.Status == IP_SUCCESS {
            Some(u64::from(reply.RoundTripTime))
        } else {
            None
        }
    }

    pub(super) fn read_windows_latency_ms() -> Option<u64> {
        let handle = unsafe { IcmpCreateFile() }.ok()?;
        let _guard = IcmpHandleGuard(handle);

        for target in PING_TARGETS {
            let Ok(ip) = target.parse::<Ipv4Addr>() else {
                continue;
            };
            if let Some(rtt) = ping_ipv4(handle, ip, PING_TIMEOUT_MS) {
                return Some(rtt);
            }
        }
        None
    }

    pub(super) fn ping_single_ipv4(target: Ipv4Addr, timeout_ms: u32) -> Option<u64> {
        let handle = unsafe { IcmpCreateFile() }.ok()?;
        let _guard = IcmpHandleGuard(handle);
        ping_ipv4(handle, target, timeout_ms)
    }
}

/// Native Windows network throughput and ICMP latency monitor (zero PowerShell subprocesses).
pub struct NetworkSpeedMonitor {
    calculator: Mutex<RateCalculator>,
    flight: SingleFlight<NetworkSpeedSnapshot>,
}

impl Default for NetworkSpeedMonitor {
    fn default() -> Self {
        Self::new()
    }
}

impl NetworkSpeedMonitor {
    pub fn new() -> Self {
        Self {
            calculator: Mutex::new(RateCalculator::new()),
            flight: SingleFlight::new(),
        }
    }

    pub fn reset(&self) {
        let mut guard = self.calculator.lock().unwrap_or_else(|e| e.into_inner());
        guard.reset();
    }

    pub fn calculate_rate(
        &self,
        adapters: &[AdapterStats],
        latency_ms: Option<u64>,
        now_ms: i64,
    ) -> NetworkSpeedSnapshot {
        let mut guard = self.calculator.lock().unwrap_or_else(|e| e.into_inner());
        guard.calculate_rate(adapters, latency_ms, now_ms)
    }

    /// Samples Windows adapter counters (`GetIfTable2`) and ICMP latency (`IcmpSendEcho`) concurrently.
    /// On non-Windows platforms, returns a clean `"获取失败"` stub.
    pub async fn read_speed(&self) -> NetworkSpeedSnapshot {
        #[cfg(not(windows))]
        {
            empty_speed(
                "获取失败",
                Some("Network speed is only implemented for Windows".to_string()),
                now_millis(),
            )
        }

        #[cfg(windows)]
        {
            self.flight
                .run(|| async {
                    let (adapters_res, latency_res) = tokio::join!(
                        tokio::task::spawn_blocking(platform::read_windows_adapter_totals),
                        tokio::task::spawn_blocking(platform::read_windows_latency_ms),
                    );
                    let now_ms = now_millis();
                    let adapters = match adapters_res {
                        Ok(Ok(rows)) => rows,
                        Ok(Err(err)) => return empty_speed("获取失败", Some(err), now_ms),
                        Err(err) => return empty_speed("获取失败", Some(err.to_string()), now_ms),
                    };
                    let latency_ms = latency_res.unwrap_or(None);
                    let mut guard = self.calculator.lock().unwrap_or_else(|e| e.into_inner());
                    guard.calculate_rate(&adapters, latency_ms, now_ms)
                })
                .await
        }
    }

    /// Probes one IPv4 target with `IcmpSendEcho` on Windows (returns `None` on non-Windows).
    pub fn probe_icmp_ipv4(target: Ipv4Addr, timeout_ms: u32) -> Option<u64> {
        #[cfg(windows)]
        {
            platform::ping_single_ipv4(target, timeout_ms)
        }
        #[cfg(not(windows))]
        {
            let _ = (target, timeout_ms);
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn adapter(
        name: &str,
        is_up: bool,
        hardware_interface: bool,
        desc: &str,
        received_bytes: u64,
        sent_bytes: u64,
    ) -> AdapterStats {
        AdapterStats {
            name: name.to_string(),
            is_up,
            hardware_interface,
            filter_interface: false,
            is_loopback: false,
            interface_description: desc.to_string(),
            received_bytes,
            sent_bytes,
        }
    }

    #[test]
    fn prefers_physical_up_adapters_and_excludes_loopback_and_filters() {
        let mut filter_row = adapter(
            "Wi-Fi-WFP Filter",
            true,
            true,
            "WFP Native MAC Layer LightWeight Filter",
            999_999,
            999_999,
        );
        filter_row.filter_interface = true;

        let rows = vec![
            adapter(
                "vEthernet",
                true,
                false,
                "Hyper-V Virtual Ethernet",
                9000,
                4000,
            ),
            adapter("Wi-Fi", true, true, "Intel Wi-Fi", 12000, 5000),
            adapter("Loopback", true, true, "Loopback", 99999, 99999),
            filter_row,
        ];

        let selected = choose_effective_adapters(&rows);
        let names: Vec<&str> = selected.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, vec!["Wi-Fi"]);
    }

    #[test]
    fn returns_zero_for_first_sample_and_smooths_later_samples() {
        let mut calc = RateCalculator::new();
        let adapters_first = vec![adapter("Wi-Fi", true, true, "Intel Wi-Fi", 1024, 512)];

        let first = calc.calculate_rate(&adapters_first, Some(28), 1000);
        assert_eq!(first.download_bytes_per_second, Some(0));
        assert_eq!(first.upload_bytes_per_second, Some(0));
        assert_eq!(first.latency_ms, Some(28));
        assert_eq!(first.status, "正常");

        // Second sample within 500ms..15000ms adopts raw rate cleanly when smoothed == 0
        let adapters_second = vec![adapter(
            "Wi-Fi",
            true,
            true,
            "Intel Wi-Fi",
            1024 + 2048,
            512 + 1024,
        )];
        let second = calc.calculate_rate(&adapters_second, Some(182), 3000);
        assert_eq!(second.download_bytes_per_second, Some(1024));
        assert_eq!(second.upload_bytes_per_second, Some(512));
        assert_eq!(second.latency_ms, Some(182));
        assert_eq!(second.status, "延迟高");

        // Third sample applies EMA (alpha = 0.45): 1024 * 0.55 + 2048 * 0.45 = 1484.8 -> 1485
        let adapters_third = vec![adapter(
            "Wi-Fi",
            true,
            true,
            "Intel Wi-Fi",
            1024 + 2048 + 4096,
            512 + 1024 + 2048,
        )];
        let third = calc.calculate_rate(&adapters_third, Some(149), 5000);
        assert_eq!(third.download_bytes_per_second, Some(1485));
        assert_eq!(third.upload_bytes_per_second, Some(742));
        assert_eq!(third.status, "正常");
    }

    #[test]
    fn resets_rate_when_interval_below_min_or_above_max_age() {
        let mut calc = RateCalculator::new();
        let a1 = vec![adapter("Wi-Fi", true, true, "Intel Wi-Fi", 1000, 500)];
        let a2 = vec![adapter("Wi-Fi", true, true, "Intel Wi-Fi", 5000, 1500)];

        calc.calculate_rate(&a1, Some(20), 1000);
        // Too quick (< 500ms)
        let too_fast = calc.calculate_rate(&a2, Some(20), 1200);
        assert_eq!(too_fast.download_bytes_per_second, Some(0));
        assert_eq!(too_fast.upload_bytes_per_second, Some(0));

        // Too stale (> 15_000ms)
        let too_stale = calc.calculate_rate(&a2, Some(20), 20_000);
        assert_eq!(too_stale.download_bytes_per_second, Some(0));
        assert_eq!(too_stale.upload_bytes_per_second, Some(0));
    }

    #[test]
    fn handles_missing_adapters_as_disconnected() {
        let mut calc = RateCalculator::new();
        let result = calc.calculate_rate(&[], None, 1000);

        assert_eq!(result.status, "无连接");
        assert_eq!(result.download_bytes_per_second, None);
        assert_eq!(result.upload_bytes_per_second, None);
        assert_eq!(result.latency_ms, None);
    }

    #[test]
    fn latency_helper_preserves_none_and_rounds_valid_numbers() {
        assert_eq!(normalize_latency_ms(Some(26.4)), Some(26));
        assert_eq!(parse_latency_ms_str("91"), Some(91));
        assert_eq!(normalize_latency_ms(Some(-1.0)), None);
        assert_eq!(normalize_latency_ms(None), None);
        assert_eq!(parse_latency_ms_str(""), None);
    }

    #[cfg(windows)]
    #[test]
    fn win32_ip_helper_and_loopback_icmp_smoke() {
        // Verify GetIfTable2 executes cleanly without crashing or leaking
        let rows = platform::read_windows_adapter_totals().expect("GetIfTable2 succeeds");
        for row in &rows {
            assert!(row.is_up);
            assert!(!row.filter_interface);
            assert!(!is_loopback_adapter(row));
        }

        // Verify IcmpSendEcho against loopback 127.0.0.1 works cleanly offline
        let rtt = NetworkSpeedMonitor::probe_icmp_ipv4(Ipv4Addr::LOCALHOST, 500);
        assert!(rtt.is_some());
    }

    #[tokio::test]
    async fn monitor_read_speed_smoke() {
        let monitor = NetworkSpeedMonitor::new();
        let snapshot = monitor.read_speed().await;
        #[cfg(windows)]
        {
            assert!(matches!(
                snapshot.status.as_str(),
                "正常" | "延迟高" | "无连接"
            ));
        }
        #[cfg(not(windows))]
        {
            assert_eq!(snapshot.status, "获取失败");
        }
    }
}
