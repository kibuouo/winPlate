use regex::Regex;
use std::collections::HashSet;
use std::net::Ipv4Addr;
use std::sync::OnceLock;

const VIRTUAL_INTERFACE_PATTERN: &str = r"(?i)(?:mihomo|clash|sing-?box|v2ray|tun\b|tap\b|utun|wintun|tailscale|wireguard|zerotier|vethernet|hyper-v|wsl|docker|vmware|virtualbox|vbox|loopback)";
const INITIAL_ADAPTER_BUFFER_BYTES: u32 = 16 * 1024;
const MAX_ADAPTER_BUFFER_BYTES: u32 = 4 * 1024 * 1024;
const MAX_ADAPTER_ENUM_ATTEMPTS: usize = 5;
#[cfg(any(windows, test))]
const WIN32_NO_ERROR: u32 = 0;
#[cfg(any(windows, test))]
const WIN32_ERROR_BUFFER_OVERFLOW: u32 = 111;
#[cfg(any(windows, test))]
const WIN32_ERROR_NO_DATA: u32 = 232;

fn virtual_interface_regex() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| {
        Regex::new(VIRTUAL_INTERFACE_PATTERN).expect("valid virtual interface regex")
    })
}

/// Discovered IPv4 interface address ready for LAN ranking.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkInterfaceAddress {
    /// OS interface friendly name (e.g. `"WiFi"`, `"以太网"`, `"Mihomo"`).
    pub interface_name: String,
    /// Optional adapter description (e.g. `"Wintun Userspace Tunnel"` on Windows).
    pub description: Option<String>,
    /// Unicast IPv4 address bound to the interface.
    pub address: Ipv4Addr,
    /// Whether the interface is internal/loopback.
    pub internal: bool,
}

impl NetworkInterfaceAddress {
    /// Construct a non-internal IPv4 interface candidate.
    pub fn new(interface_name: impl Into<String>, address: Ipv4Addr) -> Self {
        Self {
            interface_name: interface_name.into(),
            description: None,
            address,
            internal: false,
        }
    }

    /// Attach an adapter description to this interface candidate.
    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        let desc = description.into();
        if !desc.trim().is_empty() {
            self.description = Some(desc);
        }
        self
    }

    /// Mark whether this interface is internal/loopback.
    pub fn with_internal(mut self, internal: bool) -> Self {
        self.internal = internal;
        self
    }
}

/// Returns `true` for APIPA / IPv4 link-local addresses (`169.254.0.0/16`).
pub fn is_link_local_ipv4(address: Ipv4Addr) -> bool {
    address.is_link_local()
}

/// Returns `true` for benchmark / proxy fake-IP ranges (`198.18.0.0/15`).
pub fn is_benchmark_or_proxy_fake_ipv4(address: Ipv4Addr) -> bool {
    let [a, b, ..] = address.octets();
    a == 198 && (b == 18 || b == 19)
}

/// Returns `true` for CGNAT / Tailscale-style carrier-grade NAT addresses (`100.64.0.0/10`).
pub fn is_cgnat_ipv4(address: Ipv4Addr) -> bool {
    let [a, b, ..] = address.octets();
    a == 100 && (64..=127).contains(&b)
}

/// Returns `true` when an adapter name or description matches known virtual/VPN/TUN adapters.
pub fn is_virtual_interface_name(name: &str) -> bool {
    virtual_interface_regex().is_match(name)
}

/// Computes LAN selection priority for an `(interface_name, address)` pair.
///
/// Lower scores are preferred:
/// - `192.168.*` -> `0`
/// - `10.*` -> `1`
/// - `172.16.0.0/12` -> `2`
/// - Other routable IPv4 -> `3`
/// - Virtual/VPN/CGNAT/`198.18-19.*` adapters receive a `+10` penalty.
pub fn lan_address_priority(interface_name: &str, address: Ipv4Addr) -> u8 {
    lan_address_priority_with_description(interface_name, None, address)
}

/// Computes LAN selection priority considering both interface friendly name and adapter description.
pub fn lan_address_priority_with_description(
    interface_name: &str,
    description: Option<&str>,
    address: Ipv4Addr,
) -> u8 {
    let [a, b, ..] = address.octets();
    let subnet_score = if a == 192 && b == 168 {
        0
    } else if a == 10 {
        1
    } else if a == 172 && (16..=31).contains(&b) {
        2
    } else {
        3
    };

    let is_virtual = is_virtual_interface_name(interface_name)
        || description.is_some_and(is_virtual_interface_name)
        || is_benchmark_or_proxy_fake_ipv4(address)
        || is_cgnat_ipv4(address);

    if is_virtual {
        subnet_score + 10
    } else {
        subnet_score
    }
}

/// Filters, deduplicates, and ranks IPv4 candidates for LAN health-sync pairing.
pub fn rank_lan_ipv4_addresses(interfaces: &[NetworkInterfaceAddress]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut candidates: Vec<(u8, usize, String)> = Vec::new();

    for (index, entry) in interfaces.iter().enumerate() {
        if entry.internal
            || entry.address.is_loopback()
            || entry.address.is_unspecified()
            || is_link_local_ipv4(entry.address)
            || !seen.insert(entry.address)
        {
            continue;
        }

        let priority = lan_address_priority_with_description(
            &entry.interface_name,
            entry.description.as_deref(),
            entry.address,
        );
        candidates.push((priority, index, entry.address.to_string()));
    }

    candidates.sort_by(|left, right| left.0.cmp(&right.0).then_with(|| left.1.cmp(&right.1)));
    candidates.into_iter().map(|(_, _, addr)| addr).collect()
}

/// Enumerates live OS network interfaces and returns ranked LAN IPv4 address strings.
pub fn get_lan_ipv4_addresses() -> Vec<String> {
    match enumerate_ipv4_interfaces() {
        Ok(interfaces) => rank_lan_ipv4_addresses(&interfaces),
        Err(err) => {
            tracing::warn!("failed to enumerate LAN IPv4 interfaces: {err}");
            Vec::new()
        }
    }
}

#[cfg(any(windows, test))]
fn fetch_adapter_buffer_with<F>(mut call: F) -> std::io::Result<Option<Vec<u64>>>
where
    F: FnMut(&mut [u64], &mut u32) -> u32,
{
    let mut buffer_bytes: u32 = INITIAL_ADAPTER_BUFFER_BYTES;

    for attempt in 0..MAX_ADAPTER_ENUM_ATTEMPTS {
        if buffer_bytes == 0 || buffer_bytes > MAX_ADAPTER_BUFFER_BYTES {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!(
                    "adapter address buffer size {buffer_bytes} exceeds {MAX_ADAPTER_BUFFER_BYTES}-byte limit"
                ),
            ));
        }

        let mut buffer = vec![0u64; (buffer_bytes as usize).div_ceil(std::mem::size_of::<u64>())];
        let status = call(&mut buffer, &mut buffer_bytes);

        if status == WIN32_NO_ERROR {
            return Ok(Some(buffer));
        }
        if status == WIN32_ERROR_NO_DATA {
            return Ok(None);
        }
        if status == WIN32_ERROR_BUFFER_OVERFLOW {
            if attempt + 1 >= MAX_ADAPTER_ENUM_ATTEMPTS {
                return Err(std::io::Error::other(format!(
                    "GetAdaptersAddresses exceeded maximum retry attempts ({MAX_ADAPTER_ENUM_ATTEMPTS})"
                )));
            }
            continue;
        }
        return Err(std::io::Error::from_raw_os_error(status as i32));
    }

    unreachable!("loop returns within MAX_ADAPTER_ENUM_ATTEMPTS")
}

/// Reads an IPv4 address from a potentially unaligned Win32 `SOCKADDR` / `SOCKADDR_IN` pointer.
///
/// # Safety
/// When `sockaddr` is non-null and `sockaddr_len >= size_of::<SOCKADDR_IN>()`, `sockaddr` must
/// point to at least `sockaddr_len` readable bytes.
#[cfg(windows)]
unsafe fn read_ipv4_from_windows_sockaddr(
    sockaddr: *const windows::Win32::Networking::WinSock::SOCKADDR,
    sockaddr_len: i32,
) -> Option<Ipv4Addr> {
    use std::mem::size_of;
    use windows::Win32::Networking::WinSock::{AF_INET, SOCKADDR, SOCKADDR_IN};

    if sockaddr.is_null()
        || sockaddr_len < size_of::<SOCKADDR>() as i32
        || sockaddr_len < size_of::<SOCKADDR_IN>() as i32
    {
        return None;
    }

    // SAFETY: Caller guarantees `sockaddr` points to at least `size_of::<SOCKADDR_IN>()` readable bytes;
    // `read_unaligned` avoids alignment UB when the OS places `SOCKADDR` on a 2-byte boundary.
    let sa = unsafe { std::ptr::read_unaligned(sockaddr) };
    if sa.sa_family != AF_INET {
        return None;
    }

    // SAFETY: `sa_family == AF_INET` and `sockaddr_len >= size_of::<SOCKADDR_IN>()`;
    // `read_unaligned` safely loads `SOCKADDR_IN` (align 4) from a potentially 2-byte aligned pointer.
    let sin = unsafe { std::ptr::read_unaligned(sockaddr.cast::<SOCKADDR_IN>()) };
    let bytes = sin.sin_addr.S_un.S_un_b;
    Some(Ipv4Addr::new(
        bytes.s_b1, bytes.s_b2, bytes.s_b3, bytes.s_b4,
    ))
}

#[cfg(windows)]
fn enumerate_ipv4_interfaces() -> std::io::Result<Vec<NetworkInterfaceAddress>> {
    use std::ffi::c_void;
    use windows::Win32::NetworkManagement::IpHelper::{
        GetAdaptersAddresses, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER,
        GAA_FLAG_SKIP_MULTICAST, IF_TYPE_SOFTWARE_LOOPBACK, IP_ADAPTER_ADDRESSES_LH,
    };
    use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
    use windows::Win32::Networking::WinSock::AF_INET;

    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let Some(buffer) = fetch_adapter_buffer_with(|buf, buffer_bytes| {
        let adapter_ptr = buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH;
        // SAFETY: `adapter_ptr` points to a properly aligned buffer of `*buffer_bytes` bytes.
        unsafe {
            GetAdaptersAddresses(
                u32::from(AF_INET.0),
                flags,
                None::<*const c_void>,
                Some(adapter_ptr),
                buffer_bytes,
            )
        }
    })?
    else {
        return Ok(Vec::new());
    };

    let mut results = Vec::new();
    let mut current = buffer.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;

    // SAFETY: We only dereference pointers inside `buffer` populated by `GetAdaptersAddresses`.
    unsafe {
        while !current.is_null() {
            let adapter = &*current;
            let is_up = adapter.OperStatus == IfOperStatusUp;
            let is_loopback = adapter.IfType == IF_TYPE_SOFTWARE_LOOPBACK;

            if is_up {
                let interface_name = if !adapter.FriendlyName.is_null() {
                    adapter.FriendlyName.to_string().unwrap_or_default()
                } else {
                    String::new()
                };
                let description = if !adapter.Description.is_null() {
                    adapter.Description.to_string().ok()
                } else {
                    None
                };

                let mut unicast = adapter.FirstUnicastAddress;
                while !unicast.is_null() {
                    let ua = &*unicast;
                    if let Some(ip) = read_ipv4_from_windows_sockaddr(
                        ua.Address.lpSockaddr,
                        ua.Address.iSockaddrLength,
                    ) {
                        results.push(NetworkInterfaceAddress {
                            interface_name: interface_name.clone(),
                            description: description.clone(),
                            address: ip,
                            internal: is_loopback || ip.is_loopback(),
                        });
                    }
                    unicast = ua.Next;
                }
            }

            current = adapter.Next;
        }
    }

    Ok(results)
}

#[cfg(not(windows))]
fn enumerate_ipv4_interfaces() -> std::io::Result<Vec<NetworkInterfaceAddress>> {
    use std::ffi::CStr;

    struct IfAddrsGuard(*mut libc::ifaddrs);
    impl Drop for IfAddrsGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` was allocated by `libc::getifaddrs`.
                unsafe { libc::freeifaddrs(self.0) };
            }
        }
    }

    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: `getifaddrs` initializes `head` on success.
    if unsafe { libc::getifaddrs(&mut head) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    let _guard = IfAddrsGuard(head);

    let mut results = Vec::new();
    let mut cur = head;
    // SAFETY: `cur` traverses the null-terminated linked list owned by `_guard`.
    unsafe {
        while !cur.is_null() {
            let ifa = &*cur;
            let flags = ifa.ifa_flags as i32;
            let is_up = (flags & libc::IFF_UP) != 0;
            let is_loopback = (flags & libc::IFF_LOOPBACK) != 0;

            if is_up && !ifa.ifa_addr.is_null() {
                let sa = std::ptr::read_unaligned(ifa.ifa_addr);
                if i32::from(sa.sa_family) == libc::AF_INET {
                    let sin = std::ptr::read_unaligned(ifa.ifa_addr.cast::<libc::sockaddr_in>());
                    let addr_bytes = u32::from_be(sin.sin_addr.s_addr).to_be_bytes();
                    let ip = Ipv4Addr::from(addr_bytes);
                    let interface_name = if !ifa.ifa_name.is_null() {
                        CStr::from_ptr(ifa.ifa_name).to_string_lossy().into_owned()
                    } else {
                        String::new()
                    };
                    results.push(NetworkInterfaceAddress {
                        interface_name,
                        description: None,
                        address: ip,
                        internal: is_loopback || ip.is_loopback(),
                    });
                }
            }

            cur = ifa.ifa_next;
        }
    }

    Ok(results)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_internal_link_local_duplicates_and_ranks_lan_before_virtual_adapters() {
        let interfaces = vec![
            NetworkInterfaceAddress::new("Mihomo", Ipv4Addr::new(198, 18, 0, 1)),
            NetworkInterfaceAddress::new("vEthernet (WSL)", Ipv4Addr::new(172, 24, 80, 1)),
            NetworkInterfaceAddress::new("Tailscale", Ipv4Addr::new(100, 88, 1, 2)),
            NetworkInterfaceAddress::new("APIPA", Ipv4Addr::new(169, 254, 10, 20)),
            NetworkInterfaceAddress::new("WiFi", Ipv4Addr::new(192, 168, 1, 20)),
            NetworkInterfaceAddress::new("WiFi", Ipv4Addr::new(192, 168, 1, 20)),
            NetworkInterfaceAddress::new("Loopback", Ipv4Addr::new(127, 0, 0, 1))
                .with_internal(true),
        ];

        assert_eq!(
            rank_lan_ipv4_addresses(&interfaces),
            vec!["192.168.1.20", "172.24.80.1", "198.18.0.1", "100.88.1.2",]
        );
    }

    #[test]
    fn prefers_192_168_then_10_then_172_16_31_then_other_and_penalizes_virtual() {
        let interfaces = vec![
            NetworkInterfaceAddress::new("Public", Ipv4Addr::new(11, 22, 33, 44)),
            NetworkInterfaceAddress::new("Corp172", Ipv4Addr::new(172, 20, 0, 5)),
            NetworkInterfaceAddress::new("Office10", Ipv4Addr::new(10, 0, 0, 8)),
            NetworkInterfaceAddress::new("Home192", Ipv4Addr::new(192, 168, 50, 9)),
            NetworkInterfaceAddress::new("Docker192", Ipv4Addr::new(192, 168, 99, 1)),
            NetworkInterfaceAddress::new("LocalArea", Ipv4Addr::new(192, 168, 222, 1))
                .with_description("Wintun Userspace Tunnel"),
        ];

        assert_eq!(
            rank_lan_ipv4_addresses(&interfaces),
            vec![
                "192.168.50.9",
                "10.0.0.8",
                "172.20.0.5",
                "11.22.33.44",
                "192.168.99.1",
                "192.168.222.1",
            ]
        );
    }

    #[test]
    fn checks_subnet_and_cgnat_boundaries_accurately() {
        assert_eq!(
            lan_address_priority("Wi-Fi", Ipv4Addr::new(172, 15, 0, 1)),
            3
        );
        assert_eq!(
            lan_address_priority("Wi-Fi", Ipv4Addr::new(172, 16, 0, 1)),
            2
        );
        assert_eq!(
            lan_address_priority("Wi-Fi", Ipv4Addr::new(172, 31, 255, 1)),
            2
        );
        assert_eq!(
            lan_address_priority("Wi-Fi", Ipv4Addr::new(172, 32, 0, 1)),
            3
        );

        assert!(!is_cgnat_ipv4(Ipv4Addr::new(100, 63, 255, 1)));
        assert!(is_cgnat_ipv4(Ipv4Addr::new(100, 64, 0, 1)));
        assert!(is_cgnat_ipv4(Ipv4Addr::new(100, 127, 255, 254)));
        assert!(!is_cgnat_ipv4(Ipv4Addr::new(100, 128, 0, 1)));

        assert!(is_benchmark_or_proxy_fake_ipv4(Ipv4Addr::new(
            198, 18, 0, 1
        )));
        assert!(is_benchmark_or_proxy_fake_ipv4(Ipv4Addr::new(
            198, 19, 255, 2
        )));
        assert!(!is_benchmark_or_proxy_fake_ipv4(Ipv4Addr::new(
            198, 20, 0, 1
        )));

        assert_eq!(
            lan_address_priority("eth0", Ipv4Addr::new(198, 18, 0, 1)),
            13
        );
        assert_eq!(
            lan_address_priority("eth0", Ipv4Addr::new(100, 64, 0, 5)),
            13
        );
    }

    #[test]
    fn live_os_interface_enumeration_excludes_loopback_and_apipa() {
        let addresses = get_lan_ipv4_addresses();
        for addr in addresses {
            let parsed: Ipv4Addr = addr.parse().expect("valid IPv4 string");
            assert!(!parsed.is_loopback());
            assert!(!parsed.is_link_local());
            assert!(!parsed.is_unspecified());
        }
    }

    #[test]
    fn fetch_adapter_buffer_caps_overflow_retries_and_max_allocation() {
        // 1. Succeeds after bounded buffer growth <= 4 MiB.
        let mut attempts = 0usize;
        let ok_buf = fetch_adapter_buffer_with(|buf, size| {
            attempts += 1;
            if attempts == 1 {
                assert_eq!(*size, INITIAL_ADAPTER_BUFFER_BYTES);
                *size = 32 * 1024;
                WIN32_ERROR_BUFFER_OVERFLOW
            } else {
                assert_eq!(std::mem::size_of_val(buf), 32 * 1024);
                WIN32_NO_ERROR
            }
        })
        .expect("bounded retry should succeed");
        assert!(ok_buf.is_some());
        assert_eq!(attempts, 2);

        // 2. ERROR_NO_DATA returns Ok(None).
        let empty = fetch_adapter_buffer_with(|_, _| WIN32_ERROR_NO_DATA).unwrap();
        assert!(empty.is_none());

        // 3. Caps endless ERROR_BUFFER_OVERFLOW at MAX_ADAPTER_ENUM_ATTEMPTS (5).
        let mut overflow_attempts = 0usize;
        let err = fetch_adapter_buffer_with(|_, size| {
            overflow_attempts += 1;
            *size = 32 * 1024;
            WIN32_ERROR_BUFFER_OVERFLOW
        })
        .expect_err("endless overflow must terminate");
        assert_eq!(overflow_attempts, MAX_ADAPTER_ENUM_ATTEMPTS);
        assert!(err.to_string().contains("maximum retry attempts"));

        // 4. Rejects requested buffer size above 4 MiB before allocating.
        let mut oversized_attempts = 0usize;
        let cap_err = fetch_adapter_buffer_with(|_, size| {
            oversized_attempts += 1;
            *size = MAX_ADAPTER_BUFFER_BYTES + 1;
            WIN32_ERROR_BUFFER_OVERFLOW
        })
        .expect_err("oversized allocation must be rejected");
        assert_eq!(oversized_attempts, 1);
        assert_eq!(cap_err.kind(), std::io::ErrorKind::InvalidData);
    }

    #[cfg(windows)]
    #[test]
    fn reads_unaligned_windows_sockaddr_in_without_ub() {
        use std::mem::{align_of, size_of};
        use windows::Win32::Networking::WinSock::{AF_INET, AF_INET6, SOCKADDR, SOCKADDR_IN};

        assert_eq!(align_of::<SOCKADDR_IN>(), 4);
        // Allocate byte array with 1-byte alignment and place SOCKADDR_IN at offset +1/+2
        // so it is guaranteed misaligned for SOCKADDR_IN (align 4).
        let mut raw = vec![0u8; size_of::<SOCKADDR_IN>() + 4];
        for offset in [1usize, 2usize] {
            raw.fill(0);
            // SAFETY: `SOCKADDR_IN` is a plain C FFI struct where all-zero is valid.
            let mut sin: SOCKADDR_IN = unsafe { std::mem::zeroed() };
            sin.sin_family = AF_INET;
            sin.sin_addr.S_un.S_un_b.s_b1 = 192;
            sin.sin_addr.S_un.S_un_b.s_b2 = 168;
            sin.sin_addr.S_un.S_un_b.s_b3 = 88;
            sin.sin_addr.S_un.S_un_b.s_b4 = 42;

            // SAFETY: `raw[offset..offset + size_of::<SOCKADDR_IN>()]` is in-bounds and writable.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    (&raw const sin).cast::<u8>(),
                    raw.as_mut_ptr().add(offset),
                    size_of::<SOCKADDR_IN>(),
                );
                let sa_ptr = raw.as_ptr().add(offset).cast::<SOCKADDR>();
                assert_ne!(sa_ptr as usize % align_of::<SOCKADDR_IN>(), 0);
                let parsed =
                    read_ipv4_from_windows_sockaddr(sa_ptr, size_of::<SOCKADDR_IN>() as i32);
                assert_eq!(parsed, Some(Ipv4Addr::new(192, 168, 88, 42)));

                // Short length or non-AF_INET family safely returns None.
                assert_eq!(
                    read_ipv4_from_windows_sockaddr(sa_ptr, (size_of::<SOCKADDR_IN>() - 1) as i32),
                    None
                );
                let sin6 = SOCKADDR_IN {
                    sin_family: AF_INET6,
                    ..Default::default()
                };
                std::ptr::copy_nonoverlapping(
                    (&raw const sin6).cast::<u8>(),
                    raw.as_mut_ptr().add(offset),
                    size_of::<SOCKADDR_IN>(),
                );
                assert_eq!(
                    read_ipv4_from_windows_sockaddr(sa_ptr, size_of::<SOCKADDR_IN>() as i32),
                    None
                );
            }
        }
    }
}
