use crate::lan::get_lan_ipv4_addresses;
use crate::model::{
    build_health_pairing_payload, build_metric_freshness, format_timestamp_ms,
    merge_desktop_status_snapshot, normalize_desktop_status_snapshot, normalize_health_payload,
    DesktopStatusSnapshot, ErrorResponse, HealthCheckResponse, HealthFreshness,
    HealthSyncConnectionState, HealthSyncError, HealthSyncPayload, HealthSyncResponse,
    HealthSyncStatus, DEFAULT_HEALTH_SYNC_PORT, HEALTH_SYNC_SCHEMA_VERSION, MAX_BODY_BYTES,
    MIN_HEALTH_SYNC_TOKEN_LEN, STALE_AFTER_MS,
};
use axum::body::{to_bytes, Body};
use axum::extract::{ConnectInfo, FromRequestParts, Request, State};
use axum::http::{header, request::Parts, HeaderMap, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use http_body_util::LengthLimitError;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::error::Error as StdError;
use std::fs::{self, File};
use std::io::Write;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::{broadcast, oneshot, Mutex as AsyncMutex, Semaphore};
use tokio::task::JoinHandle;
use winplate_core::health::{
    merge_heart_rate_history, normalize_heart_rate_history, HeartRatePoint, RawHeartRatePoint,
};
use winplate_settings::{load_or_create_health_sync_token, WinPlatePaths};

const HEADER_HEALTH_TOKEN: &str = "x-winplate-health-token";
const BROADCAST_CAPACITY: usize = 64;
const DEFAULT_BODY_READ_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_MAX_CONCURRENT_REQUESTS: usize = 32;
const DEFAULT_AUTH_MAX_FAILURES: u32 = 5;
const DEFAULT_AUTH_WINDOW_MS: i64 = 60_000;
const DEFAULT_AUTH_BASE_LOCKOUT_MS: i64 = 30_000;
const DEFAULT_AUTH_MAX_LOCKOUT_MS: i64 = 300_000;
const MAX_RATE_LIMITER_IPS: usize = 1024;

static WRITE_SEQUENCE: AtomicU64 = AtomicU64::new(1);

pub type NetworkAddressesProvider = Arc<dyn Fn() -> Vec<String> + Send + Sync>;
pub type NowMillisProvider = Arc<dyn Fn() -> i64 + Send + Sync>;
pub type HealthUpdateCallback = Arc<dyn Fn(HealthSyncStatus) + Send + Sync>;

/// Configuration for [`HealthSyncServer`].
#[derive(Clone)]
pub struct HealthSyncConfig {
    pub host: String,
    pub port: u16,
    pub token: String,
    pub history_file_path: Option<PathBuf>,
    pub network_addresses_provider: Option<NetworkAddressesProvider>,
    pub now_fn: Option<NowMillisProvider>,
    pub on_update: Option<HealthUpdateCallback>,
    pub body_read_timeout: Duration,
    pub max_concurrent_requests: usize,
    pub auth_max_failures: u32,
    pub auth_window_ms: i64,
    pub auth_base_lockout_ms: i64,
}

impl std::fmt::Debug for HealthSyncConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HealthSyncConfig")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("token", &"[REDACTED]")
            .field("history_file_path", &self.history_file_path)
            .field("body_read_timeout", &self.body_read_timeout)
            .field("max_concurrent_requests", &self.max_concurrent_requests)
            .finish()
    }
}

impl HealthSyncConfig {
    /// Creates a new configuration listening on `0.0.0.0:8766` with the provided pairing token.
    pub fn new(token: impl Into<String>) -> Self {
        Self {
            host: "0.0.0.0".to_string(),
            port: DEFAULT_HEALTH_SYNC_PORT,
            token: token.into(),
            history_file_path: None,
            network_addresses_provider: None,
            now_fn: None,
            on_update: None,
            body_read_timeout: DEFAULT_BODY_READ_TIMEOUT,
            max_concurrent_requests: DEFAULT_MAX_CONCURRENT_REQUESTS,
            auth_max_failures: DEFAULT_AUTH_MAX_FAILURES,
            auth_window_ms: DEFAULT_AUTH_WINDOW_MS,
            auth_base_lockout_ms: DEFAULT_AUTH_BASE_LOCKOUT_MS,
        }
    }

    /// Loads or creates the DPAPI-protected pairing token and binds paths from [`WinPlatePaths`].
    pub fn from_paths(paths: &WinPlatePaths) -> Result<Self, winplate_settings::SettingsError> {
        let token = load_or_create_health_sync_token(paths.data_dir())?;
        Ok(Self::new(token).with_paths(paths))
    }

    /// Sets the bind host (default `"0.0.0.0"`).
    pub fn with_host(mut self, host: impl Into<String>) -> Self {
        self.host = host.into();
        self
    }

    /// Sets the bind port (default `8766`; `0` lets the OS pick an ephemeral port).
    pub fn with_port(mut self, port: u16) -> Self {
        self.port = port;
        self
    }

    /// Sets `health-heart-rate-history.json` persistence path.
    pub fn with_history_file_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.history_file_path = Some(path.into());
        self
    }

    /// Configures persistence paths from [`WinPlatePaths`].
    pub fn with_paths(mut self, paths: &WinPlatePaths) -> Self {
        self.history_file_path = Some(paths.health_heart_rate_history_path());
        self
    }

    /// Overrides OS network interface discovery (primarily for deterministic testing).
    pub fn with_network_addresses_provider(mut self, provider: NetworkAddressesProvider) -> Self {
        self.network_addresses_provider = Some(provider);
        self
    }

    /// Overrides wall-clock milliseconds source (primarily for deterministic testing).
    pub fn with_now_fn(mut self, now_fn: NowMillisProvider) -> Self {
        self.now_fn = Some(now_fn);
        self
    }

    /// Registers a synchronous update callback invoked whenever health-sync status changes.
    pub fn with_on_update(mut self, callback: HealthUpdateCallback) -> Self {
        self.on_update = Some(callback);
        self
    }

    /// Sets the request body read timeout for `/api/health/sync` (default `10s`).
    pub fn with_body_read_timeout(mut self, timeout: Duration) -> Self {
        self.body_read_timeout = timeout.max(Duration::from_millis(1));
        self
    }

    /// Sets the maximum number of concurrent in-flight HTTP requests (default `32`).
    pub fn with_max_concurrent_requests(mut self, max_requests: usize) -> Self {
        self.max_concurrent_requests = max_requests.max(1);
        self
    }

    /// Configures per-IP failed authentication rate limiting parameters.
    pub fn with_auth_rate_limit(
        mut self,
        max_failures: u32,
        window_ms: i64,
        base_lockout_ms: i64,
    ) -> Self {
        self.auth_max_failures = max_failures.max(1);
        self.auth_window_ms = window_ms.max(1);
        self.auth_base_lockout_ms = base_lockout_ms.max(1);
        self
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct PersistedHeartRateHistory {
    version: u32,
    points: Vec<HeartRatePoint>,
}

struct SyncState {
    bound_port: u16,
    snapshot: Option<HealthSyncPayload>,
    last_received_at: Option<String>,
    last_snapshot_id: Option<String>,
    last_error: Option<String>,
    heart_rate_history: Vec<HeartRatePoint>,
    history_loaded: bool,
    history_revision: u64,
    persisted_revision: u64,
    desktop_status: Option<DesktopStatusSnapshot>,
}

struct ServerHandle {
    shutdown_tx: Option<oneshot::Sender<()>>,
    join_handle: JoinHandle<()>,
}

#[derive(Debug, Clone)]
struct AuthAttemptEntry {
    window_start_ms: i64,
    last_seen_ms: i64,
    failures: u32,
    strikes: u32,
    blocked_until_ms: Option<i64>,
}

struct AuthRateLimiter {
    entries: HashMap<IpAddr, AuthAttemptEntry>,
    max_failures: u32,
    window_ms: i64,
    base_lockout_ms: i64,
    max_lockout_ms: i64,
    max_entries: usize,
}

impl AuthRateLimiter {
    fn new(max_failures: u32, window_ms: i64, base_lockout_ms: i64) -> Self {
        let base_lockout_ms = base_lockout_ms.max(1);
        Self {
            entries: HashMap::new(),
            max_failures: max_failures.max(1),
            window_ms: window_ms.max(1),
            base_lockout_ms,
            max_lockout_ms: DEFAULT_AUTH_MAX_LOCKOUT_MS.max(base_lockout_ms),
            max_entries: MAX_RATE_LIMITER_IPS,
        }
    }

    fn check_allowed(&mut self, ip: IpAddr, now_ms: i64) -> Result<(), u64> {
        let Some(entry) = self.entries.get_mut(&ip) else {
            return Ok(());
        };
        if now_ms < entry.last_seen_ms {
            entry.window_start_ms = now_ms;
            entry.last_seen_ms = now_ms;
            entry.failures = 0;
            entry.strikes = 0;
            entry.blocked_until_ms = None;
            return Ok(());
        }
        if let Some(until) = entry.blocked_until_ms {
            if now_ms < until {
                entry.last_seen_ms = now_ms;
                return Err(retry_after_seconds(until - now_ms));
            }
        }
        Ok(())
    }

    fn record_success(&mut self, ip: IpAddr) {
        self.entries.remove(&ip);
    }

    fn record_failure(&mut self, ip: IpAddr, now_ms: i64) -> Option<u64> {
        self.purge_stale(now_ms);
        if !self.entries.contains_key(&ip) && self.entries.len() >= self.max_entries {
            if let Some(evict_ip) = self.select_eviction_candidate() {
                self.entries.remove(&evict_ip);
            }
        }

        let entry = self.entries.entry(ip).or_insert(AuthAttemptEntry {
            window_start_ms: now_ms,
            last_seen_ms: now_ms,
            failures: 0,
            strikes: 0,
            blocked_until_ms: None,
        });

        if now_ms < entry.last_seen_ms {
            entry.window_start_ms = now_ms;
            entry.failures = 0;
            entry.strikes = 0;
            entry.blocked_until_ms = None;
        } else if entry.blocked_until_ms.is_some_and(|until| now_ms >= until) {
            entry.blocked_until_ms = None;
            if now_ms.saturating_sub(entry.last_seen_ms) >= self.window_ms.saturating_mul(2) {
                entry.strikes = 0;
                entry.failures = 0;
                entry.window_start_ms = now_ms;
            }
        } else if entry.strikes == 0
            && now_ms.saturating_sub(entry.window_start_ms) >= self.window_ms
        {
            entry.window_start_ms = now_ms;
            entry.failures = 0;
        }

        entry.last_seen_ms = now_ms;
        entry.failures = entry.failures.saturating_add(1);

        if entry.strikes > 0 || entry.failures > self.max_failures {
            entry.strikes = entry.strikes.saturating_add(1).min(10);
            let shift = (entry.strikes - 1).min(4);
            let lockout_ms = self
                .base_lockout_ms
                .saturating_mul(1i64 << shift)
                .min(self.max_lockout_ms);
            entry.blocked_until_ms = Some(now_ms.saturating_add(lockout_ms));
            return Some(retry_after_seconds(lockout_ms));
        }

        None
    }

    fn purge_stale(&mut self, now_ms: i64) {
        let window_ms = self.window_ms;
        self.entries.retain(|_, entry| {
            if now_ms < entry.last_seen_ms {
                return false;
            }
            if entry.blocked_until_ms.is_some_and(|until| now_ms < until) {
                return true;
            }
            let ttl = if entry.strikes > 0 {
                window_ms.saturating_mul(2)
            } else {
                window_ms
            };
            now_ms.saturating_sub(entry.last_seen_ms) < ttl
        });
    }

    fn select_eviction_candidate(&self) -> Option<IpAddr> {
        self.entries
            .iter()
            .min_by_key(|(_, entry)| {
                let is_blocked = entry.blocked_until_ms.is_some();
                (is_blocked, entry.last_seen_ms)
            })
            .map(|(ip, _)| *ip)
    }

    #[cfg(test)]
    fn tracked_len(&self) -> usize {
        self.entries.len()
    }
}

fn retry_after_seconds(remaining_ms: i64) -> u64 {
    let clamped = remaining_ms.max(1) as u64;
    clamped.div_ceil(1000).max(1)
}

struct StatusParts {
    bound_port: u16,
    state: HealthSyncConnectionState,
    last_received_at: Option<String>,
    last_snapshot_id: Option<String>,
    freshness: HealthFreshness,
    heart_rate_history: Vec<HeartRatePoint>,
    error: Option<String>,
    snapshot: Option<HealthSyncPayload>,
    desktop_status: Option<DesktopStatusSnapshot>,
}

struct HealthSyncInner {
    host: String,
    token: String,
    history_file_path: Option<PathBuf>,
    network_addresses_provider: NetworkAddressesProvider,
    now_fn: NowMillisProvider,
    on_update: Option<HealthUpdateCallback>,
    body_read_timeout: Duration,
    request_semaphore: Arc<Semaphore>,
    auth_limiter: Mutex<AuthRateLimiter>,
    update_tx: broadcast::Sender<HealthSyncStatus>,
    state: Mutex<SyncState>,
    persist_lock: AsyncMutex<()>,
    persist_in_flight: AtomicBool,
    persist_dirty: AtomicBool,
    server_handle: AsyncMutex<Option<ServerHandle>>,
}

/// LAN HTTP receiver for iPhone WinPlate Health (`:8766`).
#[derive(Clone)]
pub struct HealthSyncServer {
    inner: Arc<HealthSyncInner>,
}

impl HealthSyncServer {
    /// Validates configuration and constructs an unstarted [`HealthSyncServer`].
    pub fn new(config: HealthSyncConfig) -> Result<Self, HealthSyncError> {
        if config.token.trim().len() < MIN_HEALTH_SYNC_TOKEN_LEN {
            return Err(HealthSyncError::InvalidToken(format!(
                "token must be at least {MIN_HEALTH_SYNC_TOKEN_LEN} characters"
            )));
        }

        let network_addresses_provider = config
            .network_addresses_provider
            .unwrap_or_else(|| Arc::new(get_lan_ipv4_addresses));
        let now_fn = config
            .now_fn
            .unwrap_or_else(|| Arc::new(|| Utc::now().timestamp_millis()));
        let (update_tx, _) = broadcast::channel(BROADCAST_CAPACITY);
        let max_concurrent_requests = config.max_concurrent_requests.max(1);
        let body_read_timeout = config.body_read_timeout.max(Duration::from_millis(1));
        let auth_limiter = AuthRateLimiter::new(
            config.auth_max_failures,
            config.auth_window_ms,
            config.auth_base_lockout_ms,
        );

        let inner = Arc::new(HealthSyncInner {
            host: config.host,
            token: config.token,
            history_file_path: config.history_file_path,
            network_addresses_provider,
            now_fn,
            on_update: config.on_update,
            body_read_timeout,
            request_semaphore: Arc::new(Semaphore::new(max_concurrent_requests)),
            auth_limiter: Mutex::new(auth_limiter),
            update_tx,
            state: Mutex::new(SyncState {
                bound_port: config.port,
                snapshot: None,
                last_received_at: None,
                last_snapshot_id: None,
                last_error: None,
                heart_rate_history: Vec::new(),
                history_loaded: false,
                history_revision: 0,
                persisted_revision: 0,
                desktop_status: None,
            }),
            persist_lock: AsyncMutex::new(()),
            persist_in_flight: AtomicBool::new(false),
            persist_dirty: AtomicBool::new(false),
            server_handle: AsyncMutex::new(None),
        });

        Ok(Self { inner })
    }

    /// Loads history, binds the HTTP listener, and begins serving requests.
    ///
    /// Calling `start` when already running is a no-op returning the current status.
    pub async fn start(&self) -> Result<HealthSyncStatus, HealthSyncError> {
        let mut handle_guard = self.inner.server_handle.lock().await;
        if handle_guard.is_some() {
            return Ok(self.get_status_async(false).await);
        }

        self.load_heart_rate_history().await;

        let bind_addr = parse_socket_addr(&self.inner.host, self.bound_port())?;
        let listener = TcpListener::bind(bind_addr).await?;
        let actual_port = listener.local_addr()?.port();

        {
            let mut state = self.lock_state();
            state.bound_port = actual_port;
            state.last_error = None;
        }

        let (shutdown_tx, shutdown_rx) = oneshot::channel();
        let router = self.router();
        let join_handle = tokio::spawn(async move {
            let server = axum::serve(
                listener,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .with_graceful_shutdown(async move {
                let _ = shutdown_rx.await;
            });
            if let Err(err) = server.await {
                tracing::error!("health sync HTTP server exited with error: {err}");
            }
        });

        *handle_guard = Some(ServerHandle {
            shutdown_tx: Some(shutdown_tx),
            join_handle,
        });
        drop(handle_guard);

        let status = self.get_status_async(false).await;
        self.notify(status.clone());
        Ok(status)
    }

    /// Gracefully stops the HTTP listener and flushes any pending heart-rate history writes.
    pub async fn stop(&self) {
        let handle = {
            let mut handle_guard = self.inner.server_handle.lock().await;
            handle_guard.take()
        };

        if let Some(mut server_handle) = handle {
            if let Some(tx) = server_handle.shutdown_tx.take() {
                let _ = tx.send(());
            }
            let _ = server_handle.join_handle.await;
        }

        if let Err(err) = self.persist_latest_history().await {
            tracing::warn!("failed to flush heart-rate history during shutdown: {err}");
        }
    }

    /// Returns the currently configured or bound TCP port.
    pub fn bound_port(&self) -> u16 {
        self.lock_state().bound_port
    }

    /// Subscribes to [`HealthSyncStatus`] broadcasts (for Tauri UI events).
    pub fn subscribe(&self) -> broadcast::Receiver<HealthSyncStatus> {
        self.inner.update_tx.subscribe()
    }

    /// Builds an `axum::Router` backed by this server's shared state and concurrency limit.
    pub fn router(&self) -> Router {
        Router::new()
            .route("/health", get(handle_health))
            .route("/api/health/status", get(handle_status))
            .route("/api/health/sync", post(handle_sync))
            .fallback(handle_not_found)
            .layer(middleware::from_fn_with_state(
                self.clone(),
                limit_concurrency,
            ))
            .with_state(self.clone())
    }

    /// Returns the current [`HealthSyncStatus`], optionally including pairing credentials for the main UI.
    ///
    /// Resolves LAN addresses outside `state.lock()`.
    pub fn get_status(&self, include_pairing_token: bool) -> HealthSyncStatus {
        let (parts, needs_persist) = self.snapshot_status_parts();
        if needs_persist {
            self.trigger_background_persist();
        }
        let addresses = self.resolve_network_addresses_sync();
        self.assemble_status(parts, addresses, include_pairing_token)
    }

    /// Async counterpart to [`HealthSyncServer::get_status`] that offloads LAN interface
    /// enumeration onto `tokio::task::spawn_blocking` outside `state.lock()`.
    pub async fn get_status_async(&self, include_pairing_token: bool) -> HealthSyncStatus {
        let (parts, needs_persist) = self.snapshot_status_parts();
        if needs_persist {
            self.trigger_background_persist();
        }
        let addresses = self.resolve_network_addresses_async().await;
        self.assemble_status(parts, addresses, include_pairing_token)
    }

    /// Validates, merges, and stores a desktop status snapshot published by the UI / backend,
    /// then notifies subscribers.
    pub fn set_desktop_status_snapshot(
        &self,
        input: &Value,
    ) -> Result<Option<DesktopStatusSnapshot>, HealthSyncError> {
        let normalized = normalize_desktop_status_snapshot(input)?;
        Ok(self.set_desktop_status(normalized))
    }

    /// Merges and stores a typed [`DesktopStatusSnapshot`], then notifies subscribers.
    pub fn set_desktop_status(
        &self,
        snapshot: DesktopStatusSnapshot,
    ) -> Option<DesktopStatusSnapshot> {
        let now_ms = (self.inner.now_fn)();
        let (merged, parts) = {
            let mut state = self.lock_state();
            state.desktop_status =
                merge_desktop_status_snapshot(Some(snapshot), state.desktop_status.take());
            let merged = state.desktop_status.clone();
            let parts = extract_status_parts(&state, now_ms);
            (merged, parts)
        };
        let addresses = self.resolve_network_addresses_sync();
        let status = self.assemble_status(parts, addresses, false);
        self.notify(status);
        merged
    }

    /// Validates and normalizes an incoming health payload using the same schema rules as `/api/health/sync`.
    pub fn normalize_health_payload(
        &self,
        input: &Value,
    ) -> Result<HealthSyncPayload, HealthSyncError> {
        normalize_health_payload(input)
    }

    fn snapshot_status_parts(&self) -> (StatusParts, bool) {
        let now_ms = (self.inner.now_fn)();
        let mut state = self.lock_state();
        let raw: Vec<RawHeartRatePoint> = state
            .heart_rate_history
            .iter()
            .cloned()
            .map(Into::into)
            .collect();
        let normalized = normalize_heart_rate_history(&raw, now_ms);
        let pruned = normalized.len() != state.heart_rate_history.len();
        if pruned {
            state.heart_rate_history = normalized;
            state.history_revision += 1;
        }
        (extract_status_parts(&state, now_ms), pruned)
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, SyncState> {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn lock_auth_limiter(&self) -> std::sync::MutexGuard<'_, AuthRateLimiter> {
        self.inner
            .auth_limiter
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn resolve_network_addresses_sync(&self) -> Vec<String> {
        (self.inner.network_addresses_provider)()
    }

    async fn resolve_network_addresses_async(&self) -> Vec<String> {
        let provider = Arc::clone(&self.inner.network_addresses_provider);
        match tokio::task::spawn_blocking(move || provider()).await {
            Ok(addresses) => addresses,
            Err(err) => {
                tracing::warn!("LAN address enumeration task failed: {err}");
                Vec::new()
            }
        }
    }

    fn assemble_status(
        &self,
        parts: StatusParts,
        mut addresses: Vec<String>,
        include_pairing_token: bool,
    ) -> HealthSyncStatus {
        if addresses.is_empty() {
            addresses.push("127.0.0.1".to_string());
        }
        let port = parts.bound_port;
        let connection_urls: Vec<String> = addresses
            .into_iter()
            .map(|address| format!("http://{address}:{port}/api/health/sync"))
            .collect();
        let pairing_payloads = if include_pairing_token {
            Some(
                connection_urls
                    .iter()
                    .filter_map(|url| build_health_pairing_payload(url, &self.inner.token).ok())
                    .collect(),
            )
        } else {
            None
        };

        HealthSyncStatus {
            schema_version: HEALTH_SYNC_SCHEMA_VERSION,
            state: parts.state,
            last_received_at: parts.last_received_at,
            last_snapshot_id: parts.last_snapshot_id,
            freshness: parts.freshness,
            heart_rate_history: parts.heart_rate_history,
            error: parts.error,
            snapshot: parts.snapshot,
            desktop_status: parts.desktop_status,
            connection_urls,
            pairing_token: if include_pairing_token {
                Some(self.inner.token.clone())
            } else {
                None
            },
            pairing_payloads,
        }
    }

    fn notify(&self, status: HealthSyncStatus) {
        let _ = self.inner.update_tx.send(status.clone());
        if let Some(callback) = &self.inner.on_update {
            callback(status);
        }
    }

    fn is_authorized(&self, headers: &HeaderMap) -> bool {
        let Some(value) = headers.get(HEADER_HEALTH_TOKEN) else {
            return false;
        };
        let Ok(token) = value.to_str() else {
            return false;
        };
        constant_time_eq(token.as_bytes(), self.inner.token.as_bytes())
    }

    fn authenticate_request(&self, headers: &HeaderMap, peer_ip: IpAddr) -> Result<(), Response> {
        let now_ms = (self.inner.now_fn)();
        {
            let mut limiter = self.lock_auth_limiter();
            if let Err(retry_secs) = limiter.check_allowed(peer_ip, now_ms) {
                return Err(too_many_requests_response(retry_secs));
            }
        }

        if self.is_authorized(headers) {
            self.lock_auth_limiter().record_success(peer_ip);
            return Ok(());
        }

        let lockout_secs = self.lock_auth_limiter().record_failure(peer_ip, now_ms);
        match lockout_secs {
            Some(retry_secs) => Err(too_many_requests_response(retry_secs)),
            None => Err(error_response(
                StatusCode::UNAUTHORIZED,
                "invalid pairing token",
            )),
        }
    }

    async fn load_heart_rate_history(&self) {
        let path = {
            let mut state = self.lock_state();
            if state.history_loaded {
                return;
            }
            state.history_loaded = true;
            match &self.inner.history_file_path {
                Some(path) => path.clone(),
                None => return,
            }
        };

        let now_ms = (self.inner.now_fn)();
        let loaded = tokio::task::spawn_blocking(move || read_history_file(&path, now_ms)).await;
        match loaded {
            Ok(points) => {
                let mut state = self.lock_state();
                if state.history_revision == 0 {
                    state.heart_rate_history = points;
                }
            }
            Err(err) => {
                tracing::warn!("heart-rate history background load failed: {err}");
            }
        }
    }

    fn trigger_background_persist(&self) {
        if self.inner.history_file_path.is_none() {
            return;
        }
        self.inner.persist_dirty.store(true, Ordering::SeqCst);

        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            if self
                .inner
                .persist_in_flight
                .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                .is_err()
            {
                return;
            }

            let server = self.clone();
            handle.spawn(async move {
                struct InFlightGuard<'a> {
                    flag: &'a AtomicBool,
                    armed: bool,
                }
                impl Drop for InFlightGuard<'_> {
                    fn drop(&mut self) {
                        if self.armed {
                            self.flag.store(false, Ordering::SeqCst);
                        }
                    }
                }

                let mut guard = InFlightGuard {
                    flag: &server.inner.persist_in_flight,
                    armed: true,
                };
                loop {
                    server.inner.persist_dirty.store(false, Ordering::SeqCst);
                    if let Err(err) = server.persist_latest_history().await {
                        tracing::warn!("failed to persist pruned heart-rate history: {err}");
                    }
                    if !server.inner.persist_dirty.load(Ordering::SeqCst) {
                        guard.armed = false;
                        server
                            .inner
                            .persist_in_flight
                            .store(false, Ordering::SeqCst);
                        if server.inner.persist_dirty.load(Ordering::SeqCst)
                            && server
                                .inner
                                .persist_in_flight
                                .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                                .is_ok()
                        {
                            guard.armed = true;
                            continue;
                        }
                        break;
                    }
                }
            });
        } else if let Some(path) = self.inner.history_file_path.clone() {
            self.inner.persist_dirty.store(false, Ordering::SeqCst);
            let snapshot = {
                let state = self.lock_state();
                if state.history_revision == state.persisted_revision {
                    None
                } else {
                    Some((state.history_revision, state.heart_rate_history.clone()))
                }
            };
            if let Some((rev, points)) = snapshot {
                if write_history_file(&path, &points).is_ok() {
                    let mut state = self.lock_state();
                    state.persisted_revision = state.persisted_revision.max(rev);
                }
            }
        }
    }

    async fn persist_latest_history(&self) -> Result<(), HealthSyncError> {
        let Some(path) = self.inner.history_file_path.clone() else {
            return Ok(());
        };

        let _persist_guard = self.inner.persist_lock.lock().await;
        let (revision, points) = {
            let state = self.lock_state();
            if state.history_revision == state.persisted_revision {
                return Ok(());
            }
            (state.history_revision, state.heart_rate_history.clone())
        };

        tokio::task::spawn_blocking(move || write_history_file(&path, &points))
            .await
            .map_err(|err| HealthSyncError::Server(err.to_string()))??;

        let mut state = self.lock_state();
        state.persisted_revision = state.persisted_revision.max(revision);
        Ok(())
    }
}

fn extract_status_parts(state: &SyncState, now_ms: i64) -> StatusParts {
    StatusParts {
        bound_port: state.bound_port,
        state: compute_connection_state(state, now_ms),
        last_received_at: state.last_received_at.clone(),
        last_snapshot_id: state.last_snapshot_id.clone(),
        freshness: build_metric_freshness(state.snapshot.as_ref(), now_ms),
        heart_rate_history: state.heart_rate_history.clone(),
        error: state.last_error.clone(),
        snapshot: state.snapshot.clone(),
        desktop_status: state.desktop_status.clone(),
    }
}

fn compute_connection_state(state: &SyncState, now_ms: i64) -> HealthSyncConnectionState {
    if state.last_error.is_some() {
        return HealthSyncConnectionState::Error;
    }
    let (Some(_), Some(last_received_at)) = (&state.snapshot, &state.last_received_at) else {
        return HealthSyncConnectionState::Waiting;
    };
    if let Ok(dt) = DateTime::parse_from_rfc3339(last_received_at) {
        if now_ms - dt.timestamp_millis() > STALE_AFTER_MS {
            return HealthSyncConnectionState::Stale;
        }
    }
    HealthSyncConnectionState::Live
}

fn read_history_file(path: &Path, now_ms: i64) -> Vec<HeartRatePoint> {
    let raw = match fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(err) => {
            tracing::warn!("failed to read {}: {err}", path.display());
            return Vec::new();
        }
    };

    let parsed: Value = match serde_json::from_str(&raw) {
        Ok(value) => value,
        Err(err) => {
            tracing::warn!("corrupt heart-rate history in {}: {err}", path.display());
            return Vec::new();
        }
    };

    let items = if let Some(arr) = parsed.as_array() {
        arr
    } else if let Some(arr) = parsed.get("points").and_then(Value::as_array) {
        arr
    } else if let Some(arr) = parsed.get("heartRateHistory").and_then(Value::as_array) {
        arr
    } else {
        return Vec::new();
    };

    let raw_points: Vec<RawHeartRatePoint> = items
        .iter()
        .filter_map(|item| serde_json::from_value::<RawHeartRatePoint>(item.clone()).ok())
        .collect();
    normalize_heart_rate_history(&raw_points, now_ms)
}

fn write_history_file(path: &Path, points: &[HeartRatePoint]) -> Result<(), HealthSyncError> {
    let payload = PersistedHeartRateHistory {
        version: 1,
        points: points.to_vec(),
    };
    let json = serde_json::to_vec(&payload)?;
    atomic_write_bytes(path, &json)?;
    Ok(())
}

fn atomic_write_bytes(target: &Path, contents: &[u8]) -> std::io::Result<()> {
    let parent = target.parent().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "target path has no parent directory",
        )
    })?;
    fs::create_dir_all(parent)?;

    let seq = WRITE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let file_name = target
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("health-heart-rate-history.json");
    let temp_path = parent.join(format!("{file_name}.{}.{}.tmp", std::process::id(), seq));

    let write_result = (|| -> std::io::Result<()> {
        let mut file = File::create(&temp_path)?;
        file.write_all(contents)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp_path, target)?;
        Ok(())
    })();

    if let Err(err) = write_result {
        let _ = fs::remove_file(&temp_path);
        return Err(err);
    }
    Ok(())
}

fn parse_socket_addr(host: &str, port: u16) -> Result<SocketAddr, HealthSyncError> {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Ok(SocketAddr::new(ip, port));
    }
    if host.eq_ignore_ascii_case("localhost") {
        return Ok(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port));
    }
    format!("{host}:{port}")
        .parse::<SocketAddr>()
        .map_err(|err| {
            HealthSyncError::Server(format!("invalid bind address '{host}:{port}': {err}"))
        })
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    let left_digest = Sha256::digest(left);
    let right_digest = Sha256::digest(right);
    let mut diff = 0u8;
    for (&a, &b) in left_digest.iter().zip(right_digest.iter()) {
        diff |= std::hint::black_box(a) ^ std::hint::black_box(b);
    }
    std::hint::black_box(diff) == 0
}

struct PeerIp(IpAddr);

impl<S> FromRequestParts<S> for PeerIp
where
    S: Send + Sync,
{
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let ip = parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map(|ConnectInfo(addr)| normalize_peer_ip(addr.ip()))
            .unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
        Ok(Self(ip))
    }
}

fn normalize_peer_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6
            .to_ipv4_mapped()
            .map(IpAddr::V4)
            .unwrap_or(IpAddr::V6(v6)),
        v4 => v4,
    }
}

async fn limit_concurrency(
    State(server): State<HealthSyncServer>,
    req: Request,
    next: Next,
) -> Response {
    let Ok(_permit) = Arc::clone(&server.inner.request_semaphore).try_acquire_owned() else {
        return error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "too many concurrent health sync requests",
        );
    };
    next.run(req).await
}

fn no_store_json<T: Serialize>(status: StatusCode, payload: &T) -> Response {
    let mut response = (status, Json(payload)).into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn error_response(status: StatusCode, detail: impl Into<String>) -> Response {
    no_store_json(
        status,
        &ErrorResponse {
            detail: detail.into(),
        },
    )
}

fn too_many_requests_response(retry_after_secs: u64) -> Response {
    let mut response = error_response(
        StatusCode::TOO_MANY_REQUESTS,
        "too many failed authentication attempts",
    );
    if let Ok(value) = HeaderValue::from_str(&retry_after_secs.max(1).to_string()) {
        response.headers_mut().insert(header::RETRY_AFTER, value);
    }
    response
}

async fn handle_health() -> Response {
    no_store_json(StatusCode::OK, &HealthCheckResponse { status: "ok" })
}

async fn handle_status(
    State(server): State<HealthSyncServer>,
    PeerIp(peer_ip): PeerIp,
    headers: HeaderMap,
) -> Response {
    if let Err(response) = server.authenticate_request(&headers, peer_ip) {
        return response;
    }
    no_store_json(StatusCode::OK, &server.get_status_async(false).await)
}

async fn handle_sync(
    State(server): State<HealthSyncServer>,
    PeerIp(peer_ip): PeerIp,
    headers: HeaderMap,
    body: Body,
) -> Response {
    if let Err(response) = server.authenticate_request(&headers, peer_ip) {
        return response;
    }

    if let Some(len_header) = headers.get(header::CONTENT_LENGTH) {
        if let Ok(len_str) = len_header.to_str() {
            if let Ok(len) = len_str.trim().parse::<usize>() {
                if len > MAX_BODY_BYTES {
                    return record_sync_error(
                        &server,
                        StatusCode::PAYLOAD_TOO_LARGE,
                        "health payload is too large",
                    )
                    .await;
                }
            }
        }
    }

    let raw_bytes = match tokio::time::timeout(
        server.inner.body_read_timeout,
        to_bytes(body, MAX_BODY_BYTES),
    )
    .await
    {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(err)) => {
            if is_length_limit_error(&err) {
                return record_sync_error(
                    &server,
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "health payload is too large",
                )
                .await;
            }
            return record_sync_error(&server, StatusCode::BAD_REQUEST, err.to_string()).await;
        }
        Err(_) => {
            return record_sync_error(
                &server,
                StatusCode::REQUEST_TIMEOUT,
                "health request body timed out",
            )
            .await;
        }
    };

    let raw_json: Value = match serde_json::from_slice(&raw_bytes) {
        Ok(value) => value,
        Err(err) => {
            return record_sync_error(&server, StatusCode::BAD_REQUEST, err.to_string()).await
        }
    };

    let payload = match normalize_health_payload(&raw_json) {
        Ok(payload) => payload,
        Err(err) => {
            return record_sync_error(&server, StatusCode::BAD_REQUEST, err.to_string()).await
        }
    };

    let now_ms = (server.inner.now_fn)();
    let outcome = {
        let mut state = server.lock_state();
        let current_sent_at = state
            .snapshot
            .as_ref()
            .and_then(|s| DateTime::parse_from_rfc3339(&s.sent_at).ok())
            .map(|dt| dt.timestamp_millis());
        let incoming_sent_at = DateTime::parse_from_rfc3339(&payload.sent_at)
            .ok()
            .map(|dt| dt.timestamp_millis());

        if payload.snapshot_id.is_some() && payload.snapshot_id == state.last_snapshot_id {
            state.last_error = None;
            let response = HealthSyncResponse {
                ok: true,
                duplicate: Some(true),
                ignored: None,
                received_at: state.last_received_at.clone(),
                desktop_status: state.desktop_status.clone(),
            };
            let parts = extract_status_parts(&state, now_ms);
            SyncOutcome::Duplicate { response, parts }
        } else if matches!((current_sent_at, incoming_sent_at), (Some(curr), Some(inc)) if inc < curr)
        {
            SyncOutcome::Older {
                response: HealthSyncResponse {
                    ok: true,
                    duplicate: None,
                    ignored: Some("older".to_string()),
                    received_at: state.last_received_at.clone(),
                    desktop_status: state.desktop_status.clone(),
                },
            }
        } else {
            apply_accepted_snapshot(&mut state, payload, now_ms)
        }
    };

    match outcome {
        SyncOutcome::Duplicate { response, parts } => {
            let addresses = server.resolve_network_addresses_async().await;
            let status = server.assemble_status(parts, addresses, false);
            server.notify(status);
            no_store_json(StatusCode::OK, &response)
        }
        SyncOutcome::Older { response } => no_store_json(StatusCode::OK, &response),
        SyncOutcome::Accepted {
            response,
            parts,
            history_changed,
        } => {
            if history_changed {
                if let Err(err) = server.persist_latest_history().await {
                    tracing::warn!("failed to persist heart-rate history: {err}");
                }
            }
            let addresses = server.resolve_network_addresses_async().await;
            let status = server.assemble_status(parts, addresses, false);
            server.notify(status);
            no_store_json(StatusCode::OK, &response)
        }
    }
}

enum SyncOutcome {
    Duplicate {
        response: HealthSyncResponse,
        parts: StatusParts,
    },
    Older {
        response: HealthSyncResponse,
    },
    Accepted {
        response: HealthSyncResponse,
        parts: StatusParts,
        history_changed: bool,
    },
}

fn apply_accepted_snapshot(
    state: &mut SyncState,
    payload: HealthSyncPayload,
    now_ms: i64,
) -> SyncOutcome {
    state.last_error = None;
    let snapshot_input = payload.to_heart_rate_snapshot_input();
    let next_history = merge_heart_rate_history(&state.heart_rate_history, &snapshot_input, now_ms);
    let history_changed = next_history != state.heart_rate_history;
    if history_changed {
        state.heart_rate_history = next_history;
        state.history_revision += 1;
    }
    state.last_snapshot_id = payload.snapshot_id.clone();
    state.snapshot = Some(payload);
    state.last_received_at = format_timestamp_ms(now_ms);

    let response = HealthSyncResponse {
        ok: true,
        duplicate: None,
        ignored: None,
        received_at: state.last_received_at.clone(),
        desktop_status: state.desktop_status.clone(),
    };
    let parts = extract_status_parts(state, now_ms);
    SyncOutcome::Accepted {
        response,
        parts,
        history_changed,
    }
}

async fn record_sync_error(
    server: &HealthSyncServer,
    status_code: StatusCode,
    message: impl Into<String>,
) -> Response {
    let message = message.into();
    let now_ms = (server.inner.now_fn)();
    let parts = {
        let mut state = server.lock_state();
        state.last_error = Some(message.clone());
        extract_status_parts(&state, now_ms)
    };
    let addresses = server.resolve_network_addresses_async().await;
    let status = server.assemble_status(parts, addresses, false);
    server.notify(status);
    error_response(status_code, message)
}

fn is_length_limit_error(err: &(dyn StdError + 'static)) -> bool {
    let mut current: Option<&(dyn StdError + 'static)> = Some(err);
    while let Some(source) = current {
        if source.is::<LengthLimitError>() {
            return true;
        }
        current = source.source();
    }
    false
}

async fn handle_not_found() -> Response {
    error_response(StatusCode::NOT_FOUND, "not found")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::MetricFreshnessState;
    use serde_json::json;
    use std::sync::atomic::AtomicI64;

    const TEST_TOKEN: &str = "test-health-sync-token-123456";

    struct TempDirGuard {
        path: PathBuf,
    }

    impl TempDirGuard {
        fn new(prefix: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(1);
            let id = SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "winplate-health-sync-{prefix}-{}-{id}",
                std::process::id()
            ));
            fs::create_dir_all(&path).expect("create test temp dir");
            Self { path }
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn test_client() -> reqwest::Client {
        reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("build reqwest client")
    }

    fn wifi_provider() -> NetworkAddressesProvider {
        Arc::new(|| vec!["192.168.1.20".to_string()])
    }

    #[test]
    fn rejects_short_or_blank_tokens() {
        assert!(matches!(
            HealthSyncServer::new(HealthSyncConfig::new("short")),
            Err(HealthSyncError::InvalidToken(_))
        ));
        assert!(matches!(
            HealthSyncServer::new(HealthSyncConfig::new("   too-short   ")),
            Err(HealthSyncError::InvalidToken(_))
        ));
    }

    #[tokio::test]
    async fn accepts_authenticated_snapshots_handles_duplicates_older_and_auth() {
        let now_ms = Arc::new(AtomicI64::new(
            DateTime::parse_from_rfc3339("2026-08-17T00:00:00.000Z")
                .unwrap()
                .timestamp_millis(),
        ));
        let now_clone = Arc::clone(&now_ms);
        let callback_states = Arc::new(Mutex::new(Vec::new()));
        let callback_clone = Arc::clone(&callback_states);

        let config = HealthSyncConfig::new(TEST_TOKEN)
            .with_host("127.0.0.1")
            .with_port(0)
            .with_network_addresses_provider(wifi_provider())
            .with_now_fn(Arc::new(move || now_clone.load(Ordering::SeqCst)))
            .with_on_update(Arc::new(move |status| {
                callback_clone.lock().unwrap().push(status);
            }));

        let server = HealthSyncServer::new(config).unwrap();
        let mut rx = server.subscribe();
        server.start().await.unwrap();
        let port = server.bound_port();
        let client = test_client();

        // Unauthenticated /health check succeeds.
        let health_resp = client
            .get(format!("http://127.0.0.1:{port}/health"))
            .send()
            .await
            .unwrap();
        assert_eq!(health_resp.status(), 200);
        assert_eq!(
            health_resp
                .headers()
                .get("cache-control")
                .and_then(|v| v.to_str().ok()),
            Some("no-store")
        );
        let health_json: Value = health_resp.json().await.unwrap();
        assert_eq!(health_json, json!({ "status": "ok" }));

        let t0 = now_ms.load(Ordering::SeqCst);
        let swift_seconds = (t0 as f64) / 1000.0 - 978_307_200.0;
        let sample_at = format_timestamp_ms(t0).unwrap();
        let payload = json!({
            "schemaVersion": 2,
            "snapshotId": "snapshot-accepted",
            "reason": "manual",
            "sender": "iPhone",
            "sentAt": swift_seconds,
            "healthUpdatedAt": null,
            "permissionGranted": true,
            "heartRate": 84,
            "heartRateSampleAt": sample_at,
            "stepCount": 363,
            "stepCountSampleAt": sample_at,
            "activeEnergy": 78
        });

        // 1. Accept authenticated sync.
        let accepted = client
            .post(format!("http://127.0.0.1:{port}/api/health/sync"))
            .header("X-WinPlate-Health-Token", TEST_TOKEN)
            .json(&payload)
            .send()
            .await
            .unwrap();
        assert_eq!(accepted.status(), 200);
        let accepted_body: Value = accepted.json().await.unwrap();
        assert_eq!(accepted_body["ok"], true);
        assert_eq!(accepted_body["desktopStatus"], Value::Null);

        let status = server.get_status(false);
        assert_eq!(status.state, HealthSyncConnectionState::Live);
        assert_eq!(status.snapshot.as_ref().unwrap().heart_rate, Some(84.0));
        assert_eq!(
            status.last_snapshot_id.as_deref(),
            Some("snapshot-accepted")
        );
        assert_eq!(status.heart_rate_history.len(), 1);
        assert_eq!(status.heart_rate_history[0].heart_rate, 84.0);
        assert_eq!(
            status.freshness.heart_rate.state,
            MetricFreshnessState::Fresh
        );
        assert!(status.pairing_token.is_none());
        assert!(status.pairing_payloads.is_none());

        // Broadcast channel + callback both received live update.
        let _initial_event = rx.recv().await.unwrap();
        let sync_event = rx.recv().await.unwrap();
        assert_eq!(sync_event.state, HealthSyncConnectionState::Live);
        assert!(callback_states.lock().unwrap().len() >= 2);

        // 2. Duplicate snapshotId returns duplicate: true.
        let duplicate = client
            .post(format!("http://127.0.0.1:{port}/api/health/sync"))
            .header("X-WinPlate-Health-Token", TEST_TOKEN)
            .json(&payload)
            .send()
            .await
            .unwrap();
        assert_eq!(duplicate.status(), 200);
        let dup_body: Value = duplicate.json().await.unwrap();
        assert_eq!(dup_body["duplicate"], true);

        // 3. Newer snapshot advances history.
        let t1 = t0 + 1_000;
        now_ms.store(t1, Ordering::SeqCst);
        let next_payload = json!({
            "schemaVersion": 2,
            "snapshotId": "snapshot-next",
            "reason": "manual",
            "sender": "iPhone",
            "sentAt": format_timestamp_ms(t1).unwrap(),
            "permissionGranted": true,
            "heartRate": 88,
            "heartRateSampleAt": format_timestamp_ms(t1).unwrap()
        });
        let next = client
            .post(format!("http://127.0.0.1:{port}/api/health/sync"))
            .header("X-WinPlate-Health-Token", TEST_TOKEN)
            .json(&next_payload)
            .send()
            .await
            .unwrap();
        assert_eq!(next.status(), 200);
        assert_eq!(server.get_status(false).heart_rate_history.len(), 2);

        // 4. Older snapshot is ignored without overwriting newer snapshot.
        let older_payload = json!({
            "schemaVersion": 2,
            "snapshotId": "snapshot-older",
            "sender": "iPhone",
            "sentAt": format_timestamp_ms(t0 - 5_000).unwrap(),
            "permissionGranted": true,
            "heartRate": 62
        });
        let older = client
            .post(format!("http://127.0.0.1:{port}/api/health/sync"))
            .header("X-WinPlate-Health-Token", TEST_TOKEN)
            .json(&older_payload)
            .send()
            .await
            .unwrap();
        assert_eq!(older.status(), 200);
        let older_body: Value = older.json().await.unwrap();
        assert_eq!(older_body["ignored"], "older");
        assert_eq!(
            server
                .get_status(false)
                .snapshot
                .as_ref()
                .unwrap()
                .heart_rate,
            Some(88.0)
        );

        // 5. Query-string token & invalid token are rejected with 401.
        let rejected_query = client
            .post(format!(
                "http://127.0.0.1:{port}/api/health/sync?token={TEST_TOKEN}"
            ))
            .json(&payload)
            .send()
            .await
            .unwrap();
        assert_eq!(rejected_query.status(), 401);

        let rejected = client
            .post(format!("http://127.0.0.1:{port}/api/health/sync"))
            .header("X-WinPlate-Health-Token", "wrong")
            .json(&payload)
            .send()
            .await
            .unwrap();
        assert_eq!(rejected.status(), 401);

        // 6. Status endpoint enforces auth, omits CORS & pairing token, and internal UI status exposes pairing URI.
        let unauth_status = client
            .get(format!("http://127.0.0.1:{port}/api/health/status"))
            .send()
            .await
            .unwrap();
        assert_eq!(unauth_status.status(), 401);

        let status_resp = client
            .get(format!("http://127.0.0.1:{port}/api/health/status"))
            .header("X-WinPlate-Health-Token", TEST_TOKEN)
            .send()
            .await
            .unwrap();
        assert_eq!(status_resp.status(), 200);
        assert!(status_resp
            .headers()
            .get("access-control-allow-origin")
            .is_none());
        let http_status_json: Value = status_resp.json().await.unwrap();
        assert!(http_status_json.get("pairingToken").is_none());
        assert!(http_status_json.get("pairingPayloads").is_none());

        let ui_status = server.get_status(true);
        assert_eq!(ui_status.pairing_token.as_deref(), Some(TEST_TOKEN));
        assert_eq!(
            ui_status.connection_urls,
            vec![format!("http://192.168.1.20:{port}/api/health/sync")]
        );
        assert_eq!(
            ui_status.pairing_payloads,
            Some(vec![format!("winplate://192.168.1.20:{port}#{TEST_TOKEN}")])
        );

        // 7. Unknown route returns 404.
        let missing = client
            .get(format!("http://127.0.0.1:{port}/api/unknown"))
            .send()
            .await
            .unwrap();
        assert_eq!(missing.status(), 404);

        server.stop().await;
    }

    #[tokio::test]
    async fn enforces_64kib_body_limit_and_reports_413_and_400() {
        let server = HealthSyncServer::new(
            HealthSyncConfig::new(TEST_TOKEN)
                .with_host("127.0.0.1")
                .with_port(0),
        )
        .unwrap();
        server.start().await.unwrap();
        let port = server.bound_port();
        let client = test_client();

        // Exactly 65536 bytes should pass the body cap and reach JSON parsing/validation.
        let mut exact_buf = br#"{"schemaVersion":2,"sender":"iPhone","sentAt":"2026-08-17T00:00:00.000Z","permissionGranted":true,"pad":""#.to_vec();
        let fill_len = MAX_BODY_BYTES - exact_buf.len() - 2;
        exact_buf.extend(std::iter::repeat_n(b'a', fill_len));
        exact_buf.extend_from_slice(br#""}"#);
        assert_eq!(exact_buf.len(), MAX_BODY_BYTES);

        let ok_resp = client
            .post(format!("http://127.0.0.1:{port}/api/health/sync"))
            .header("X-WinPlate-Health-Token", TEST_TOKEN)
            .header("Content-Type", "application/json")
            .body(exact_buf)
            .send()
            .await
            .unwrap();
        assert_eq!(ok_resp.status(), 200);

        // 65537 bytes exceeds the 64 KiB cap and must return 413.
        let mut too_large = br#"{"schemaVersion":2,"sender":"iPhone","sentAt":"2026-08-17T00:00:00.000Z","permissionGranted":true,"pad":""#.to_vec();
        let over_len = (MAX_BODY_BYTES + 1) - too_large.len() - 2;
        too_large.extend(std::iter::repeat_n(b'a', over_len));
        too_large.extend_from_slice(br#""}"#);
        assert_eq!(too_large.len(), MAX_BODY_BYTES + 1);

        let too_large_resp = client
            .post(format!("http://127.0.0.1:{port}/api/health/sync"))
            .header("X-WinPlate-Health-Token", TEST_TOKEN)
            .header("Content-Type", "application/json")
            .body(too_large)
            .send()
            .await
            .unwrap();
        assert_eq!(too_large_resp.status(), 413);
        let too_large_json: Value = too_large_resp.json().await.unwrap();
        assert_eq!(too_large_json["detail"], "health payload is too large");
        assert_eq!(
            server.get_status(false).state,
            HealthSyncConnectionState::Error
        );

        // Invalid payload returns 400.
        let bad_resp = client
            .post(format!("http://127.0.0.1:{port}/api/health/sync"))
            .header("X-WinPlate-Health-Token", TEST_TOKEN)
            .json(&json!({ "schemaVersion": 99 }))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_resp.status(), 400);

        server.stop().await;
    }

    #[tokio::test]
    async fn persists_heart_rate_history_atomically_across_restarts() {
        let dir = TempDirGuard::new("persist");
        let history_path = dir.path.join("health-heart-rate-history.json");
        let fixed_now = Utc::now().timestamp_millis();

        let make_server = || {
            HealthSyncServer::new(
                HealthSyncConfig::new(TEST_TOKEN)
                    .with_host("127.0.0.1")
                    .with_port(0)
                    .with_history_file_path(&history_path)
                    .with_now_fn(Arc::new(move || fixed_now)),
            )
            .unwrap()
        };

        let first = make_server();
        first.start().await.unwrap();
        let port = first.bound_port();
        let client = test_client();

        let ts = format_timestamp_ms(fixed_now).unwrap();
        let resp = client
            .post(format!("http://127.0.0.1:{port}/api/health/sync"))
            .header("X-WinPlate-Health-Token", TEST_TOKEN)
            .json(&json!({
                "schemaVersion": 2,
                "snapshotId": "snapshot-persisted",
                "sender": "iPhone",
                "sentAt": ts,
                "healthUpdatedAt": ts,
                "permissionGranted": true,
                "heartRate": 79,
                "heartRateSampleAt": ts
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        first.stop().await;

        let persisted: Value =
            serde_json::from_str(&fs::read_to_string(&history_path).unwrap()).unwrap();
        assert_eq!(persisted["version"], 1);
        assert_eq!(persisted["points"][0]["heartRate"], 79.0);

        // No leftover `.tmp` files after atomic rename.
        let leftover_temps: Vec<_> = fs::read_dir(&dir.path)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftover_temps.is_empty());

        let second = make_server();
        second.start().await.unwrap();
        assert_eq!(
            second
                .get_status(false)
                .heart_rate_history
                .iter()
                .map(|p| p.heart_rate)
                .collect::<Vec<_>>(),
            vec![79.0]
        );
        second.stop().await;
    }

    #[tokio::test]
    async fn marks_connection_stale_after_idle_window_and_publishes_desktop_status() {
        let now_ms = Arc::new(AtomicI64::new(
            DateTime::parse_from_rfc3339("2026-08-17T00:00:00.000Z")
                .unwrap()
                .timestamp_millis(),
        ));
        let now_clone = Arc::clone(&now_ms);
        let server = HealthSyncServer::new(
            HealthSyncConfig::new(TEST_TOKEN)
                .with_host("127.0.0.1")
                .with_port(0)
                .with_now_fn(Arc::new(move || now_clone.load(Ordering::SeqCst))),
        )
        .unwrap();

        server
            .set_desktop_status_snapshot(&json!({
                "schemaVersion": 1,
                "sender": "Windows WinPlate",
                "sentAt": "2026-08-17T00:00:00.000Z",
                "weather": { "location": "北京", "condition": "晴", "temperature": 25 },
                "deepSeek": { "status": "Normal", "currency": "CNY", "balance": "42.00" }
            }))
            .unwrap();

        server.start().await.unwrap();
        let port = server.bound_port();
        let client = test_client();

        let ts = format_timestamp_ms(now_ms.load(Ordering::SeqCst)).unwrap();
        let resp = client
            .post(format!("http://127.0.0.1:{port}/api/health/sync"))
            .header("X-WinPlate-Health-Token", TEST_TOKEN)
            .json(&json!({
                "schemaVersion": 2,
                "snapshotId": "snapshot-stale",
                "sender": "iPhone",
                "sentAt": ts,
                "healthUpdatedAt": ts,
                "permissionGranted": true,
                "heartRate": 70,
                "heartRateSampleAt": ts
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        let body: Value = resp.json().await.unwrap();
        assert_eq!(body["desktopStatus"]["weather"]["location"], "北京");
        assert_eq!(body["desktopStatus"]["deepSeek"]["balance"], "42.00");
        assert_eq!(
            server.get_status(false).state,
            HealthSyncConnectionState::Live
        );

        now_ms.fetch_add(STALE_AFTER_MS + 1, Ordering::SeqCst);
        let stale_status = server.get_status(false);
        assert_eq!(stale_status.state, HealthSyncConnectionState::Stale);
        assert_eq!(
            stale_status.snapshot.as_ref().unwrap().heart_rate,
            Some(70.0)
        );

        server.stop().await;
    }

    #[tokio::test]
    async fn syncs_v1_payload_and_heart_rate_sample_series() {
        let now_ms = DateTime::parse_from_rfc3339("2026-08-08T00:00:00.000Z")
            .unwrap()
            .timestamp_millis();
        let server = HealthSyncServer::new(
            HealthSyncConfig::new(TEST_TOKEN)
                .with_host("127.0.0.1")
                .with_port(0)
                .with_now_fn(Arc::new(move || now_ms)),
        )
        .unwrap();
        server.start().await.unwrap();
        let port = server.bound_port();
        let client = test_client();

        // v1 payload without snapshotId or heartRateSampleAt falls back to healthUpdatedAt/sentAt.
        let v1_resp = client
            .post(format!("http://127.0.0.1:{port}/api/health/sync"))
            .header("X-WinPlate-Health-Token", TEST_TOKEN)
            .json(&json!({
                "schemaVersion": 1,
                "sender": "iPhone 16",
                "sentAt": "2026-08-07T21:00:00.000Z",
                "healthUpdatedAt": "2026-08-07T21:00:00.000Z",
                "permissionGranted": true,
                "heartRate": 68
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(v1_resp.status(), 200);

        // v2 payload with heartRateSamples series merges all points sorted & deduplicated.
        let v2_resp = client
            .post(format!("http://127.0.0.1:{port}/api/health/sync"))
            .header("X-WinPlate-Health-Token", TEST_TOKEN)
            .json(&json!({
                "schemaVersion": 2,
                "snapshotId": "series-1",
                "sender": "iPhone 16",
                "sentAt": "2026-08-08T00:00:00.000Z",
                "healthUpdatedAt": "2026-08-08T00:00:00.000Z",
                "permissionGranted": true,
                "heartRate": 90,
                "heartRateSampleAt": "2026-08-07T23:50:00.000Z",
                "heartRateSamples": [
                    { "sampleAt": "2026-08-07T22:00:00.000Z", "heartRate": 72 },
                    { "sampleAt": "2026-08-07T23:00:00.000Z", "bpm": 80 },
                    { "sampleAt": "2026-08-07T23:50:00.000Z", "heartRate": 90 }
                ]
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(v2_resp.status(), 200);

        let rates: Vec<f64> = server
            .get_status(false)
            .heart_rate_history
            .into_iter()
            .map(|p| p.heart_rate)
            .collect();
        assert_eq!(rates, vec![68.0, 72.0, 80.0, 90.0]);
        server.stop().await;
    }

    #[tokio::test]
    async fn recovers_from_corrupt_history_and_handles_idempotent_start_stop() {
        let dir = TempDirGuard::new("corrupt");
        let history_path = dir.path.join("health-heart-rate-history.json");
        fs::write(&history_path, "{corrupt json").unwrap();

        let server = HealthSyncServer::new(
            HealthSyncConfig::new(TEST_TOKEN)
                .with_host("127.0.0.1")
                .with_port(0)
                .with_history_file_path(&history_path),
        )
        .unwrap();

        let status1 = server.start().await.unwrap();
        let port = server.bound_port();
        let status2 = server.start().await.unwrap();
        assert_eq!(status1.connection_urls, status2.connection_urls);
        assert_eq!(server.bound_port(), port);
        assert!(status1.heart_rate_history.is_empty());

        server.stop().await;
        server.stop().await;
    }

    #[cfg(windows)]
    #[test]
    fn config_from_paths_loads_or_creates_dpapi_token_and_history_path() {
        let dir = TempDirGuard::new("paths");
        let paths = WinPlatePaths::new(&dir.path);
        let cfg1 = HealthSyncConfig::from_paths(&paths).unwrap();
        let cfg2 = HealthSyncConfig::from_paths(&paths).unwrap();
        assert_eq!(cfg1.token, cfg2.token);
        assert!(cfg1.token.len() >= MIN_HEALTH_SYNC_TOKEN_LEN);
        assert_eq!(
            cfg1.history_file_path.as_deref(),
            Some(paths.health_heart_rate_history_path().as_path())
        );
    }

    #[test]
    fn constant_time_eq_compares_hashes_without_length_short_circuit() {
        assert!(constant_time_eq(b"secret-token-1234", b"secret-token-1234"));
        assert!(!constant_time_eq(
            b"secret-token-1234",
            b"secret-token-1235"
        ));
        assert!(!constant_time_eq(b"short", b"much-longer-secret-token"));
        assert!(!constant_time_eq(b"", b"non-empty"));
        assert!(constant_time_eq(b"", b""));
    }

    #[test]
    fn auth_rate_limiter_enforces_backoff_cleans_stale_and_bounds_map() {
        let mut limiter = AuthRateLimiter::new(3, 10_000, 5_000);
        let ip1 = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10));
        let ip2 = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 11));

        // 3 allowed failures before lockout triggers on 4th failure.
        assert!(limiter.check_allowed(ip1, 1_000).is_ok());
        assert_eq!(limiter.record_failure(ip1, 1_000), None);
        assert_eq!(limiter.record_failure(ip1, 2_000), None);
        assert_eq!(limiter.record_failure(ip1, 3_000), None);
        let retry = limiter.record_failure(ip1, 4_000);
        assert_eq!(retry, Some(5));

        // Blocked during lockout window; unrelated IP unaffected.
        assert_eq!(limiter.check_allowed(ip1, 6_500), Err(3));
        assert!(limiter.check_allowed(ip2, 6_500).is_ok());

        // Lockout expires; subsequent failure escalates backoff (5s -> 10s).
        assert!(limiter.check_allowed(ip1, 9_000).is_ok());
        assert_eq!(limiter.record_failure(ip1, 9_500), Some(10));

        // Successful auth clears failure history once lockout passes.
        assert!(limiter.check_allowed(ip1, 19_500).is_ok());
        limiter.record_success(ip1);
        assert!(limiter.check_allowed(ip1, 19_500).is_ok());

        // Stale entries are purged after window expiry and map stays bounded.
        limiter.max_entries = 4;
        for octet in 1..=10u8 {
            let ip = IpAddr::V4(Ipv4Addr::new(10, 0, 0, octet));
            limiter.record_failure(ip, 30_000 + i64::from(octet));
        }
        assert!(limiter.tracked_len() <= 4);

        // Advance past window_ms: recording one new IP purges stale entries.
        let fresh_ip = IpAddr::V4(Ipv4Addr::new(10, 0, 1, 1));
        limiter.record_failure(fresh_ip, 50_000);
        assert_eq!(limiter.tracked_len(), 1);
    }

    #[tokio::test]
    async fn http_endpoints_rate_limit_repeated_failed_auth_with_429() {
        let now_ms = Arc::new(AtomicI64::new(1_000_000));
        let now_clone = Arc::clone(&now_ms);
        let server = HealthSyncServer::new(
            HealthSyncConfig::new(TEST_TOKEN)
                .with_host("127.0.0.1")
                .with_port(0)
                .with_now_fn(Arc::new(move || now_clone.load(Ordering::SeqCst)))
                .with_auth_rate_limit(3, 60_000, 15_000),
        )
        .unwrap();
        server.start().await.unwrap();
        let port = server.bound_port();
        let client = test_client();

        for _ in 0..3 {
            let resp = client
                .get(format!("http://127.0.0.1:{port}/api/health/status"))
                .header("X-WinPlate-Health-Token", "wrong-token")
                .send()
                .await
                .unwrap();
            assert_eq!(resp.status(), 401);
        }

        // 4th failure triggers 429 with Retry-After header.
        let limited = client
            .get(format!("http://127.0.0.1:{port}/api/health/status"))
            .header("X-WinPlate-Health-Token", "wrong-token")
            .send()
            .await
            .unwrap();
        assert_eq!(limited.status(), 429);
        assert_eq!(
            limited
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok()),
            Some("15")
        );

        // Even a valid token is rejected with 429 while IP is locked out.
        let blocked_valid = client
            .get(format!("http://127.0.0.1:{port}/api/health/status"))
            .header("X-WinPlate-Health-Token", TEST_TOKEN)
            .send()
            .await
            .unwrap();
        assert_eq!(blocked_valid.status(), 429);

        // Advancing clock past lockout allows valid auth and clears IP state.
        now_ms.fetch_add(16_000, Ordering::SeqCst);
        let recovered = client
            .get(format!("http://127.0.0.1:{port}/api/health/status"))
            .header("X-WinPlate-Health-Token", TEST_TOKEN)
            .send()
            .await
            .unwrap();
        assert_eq!(recovered.status(), 200);

        server.stop().await;
    }

    #[tokio::test]
    async fn slowloris_body_times_out_with_408_without_stalling_server() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let server = HealthSyncServer::new(
            HealthSyncConfig::new(TEST_TOKEN)
                .with_host("127.0.0.1")
                .with_port(0)
                .with_body_read_timeout(Duration::from_millis(80)),
        )
        .unwrap();
        server.start().await.unwrap();
        let port = server.bound_port();

        let mut stream = tokio::net::TcpStream::connect(format!("127.0.0.1:{port}"))
            .await
            .unwrap();
        let req = format!(
            "POST /api/health/sync HTTP/1.1\r\n\
             Host: 127.0.0.1:{port}\r\n\
             X-WinPlate-Health-Token: {TEST_TOKEN}\r\n\
             Content-Type: application/json\r\n\
             Content-Length: 100\r\n\
             Connection: close\r\n\r\n\
             {{\"schemaVersion\":2"
        );
        stream.write_all(req.as_bytes()).await.unwrap();
        stream.flush().await.unwrap();

        let mut resp_buf = Vec::new();
        tokio::time::timeout(Duration::from_secs(2), stream.read_to_end(&mut resp_buf))
            .await
            .expect("server must respond before test deadline")
            .unwrap();
        let resp_text = String::from_utf8_lossy(&resp_buf);
        assert!(
            resp_text.starts_with("HTTP/1.1 408 "),
            "expected 408 Request Timeout, got: {resp_text}"
        );
        assert!(resp_text.contains("timed out"));

        server.stop().await;
    }

    #[tokio::test]
    async fn enforces_concurrency_limit_with_503_and_recovers() {
        use tokio::io::AsyncWriteExt;

        let server = HealthSyncServer::new(
            HealthSyncConfig::new(TEST_TOKEN)
                .with_host("127.0.0.1")
                .with_port(0)
                .with_body_read_timeout(Duration::from_secs(2))
                .with_max_concurrent_requests(2),
        )
        .unwrap();
        server.start().await.unwrap();
        let port = server.bound_port();

        // Hold 2 in-flight slots with incomplete request bodies.
        let mut holders = Vec::new();
        for _ in 0..2 {
            let mut stream = tokio::net::TcpStream::connect(format!("127.0.0.1:{port}"))
                .await
                .unwrap();
            let req = format!(
                "POST /api/health/sync HTTP/1.1\r\n\
                 Host: 127.0.0.1:{port}\r\n\
                 X-WinPlate-Health-Token: {TEST_TOKEN}\r\n\
                 Content-Length: 64\r\n\r\n\
                 {{"
            );
            stream.write_all(req.as_bytes()).await.unwrap();
            stream.flush().await.unwrap();
            holders.push(stream);
        }

        // Wait briefly until both holders have acquired semaphore permits.
        tokio::time::timeout(Duration::from_secs(2), async {
            while server.inner.request_semaphore.available_permits() > 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("both requests should acquire concurrency permits");

        let client = test_client();
        let shed = client
            .get(format!("http://127.0.0.1:{port}/health"))
            .send()
            .await
            .unwrap();
        assert_eq!(shed.status(), 503);

        // Close held connections to release permits, then verify recovery.
        drop(holders);
        tokio::time::timeout(Duration::from_secs(2), async {
            while server.inner.request_semaphore.available_permits() < 2 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("permits should be released after connection drop");

        let ok = client
            .get(format!("http://127.0.0.1:{port}/health"))
            .send()
            .await
            .unwrap();
        assert_eq!(ok.status(), 200);

        server.stop().await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn offloads_lan_address_enumeration_to_spawn_blocking_outside_state_lock() {
        let runtime_thread_id = std::thread::current().id();
        let server_cell: Arc<Mutex<Option<HealthSyncServer>>> = Arc::new(Mutex::new(None));
        let server_cell_clone = Arc::clone(&server_cell);
        let saw_blocking_thread = Arc::new(AtomicBool::new(false));
        let saw_blocking_clone = Arc::clone(&saw_blocking_thread);

        let provider: NetworkAddressesProvider = Arc::new(move || {
            // Must run on a Tokio blocking pool thread, NOT the current_thread executor thread.
            if std::thread::current().id() != runtime_thread_id {
                saw_blocking_clone.store(true, Ordering::SeqCst);
            }
            // Must NOT hold `state.lock()` while enumerating LAN addresses.
            if let Some(srv) = server_cell_clone.lock().unwrap().as_ref() {
                let guard = srv
                    .inner
                    .state
                    .try_lock()
                    .expect("state mutex must not be locked during network_addresses_provider");
                assert!(guard.bound_port > 0);
            }
            vec!["192.168.1.77".to_string()]
        });

        let server = HealthSyncServer::new(
            HealthSyncConfig::new(TEST_TOKEN)
                .with_host("127.0.0.1")
                .with_port(0)
                .with_network_addresses_provider(provider),
        )
        .unwrap();
        *server_cell.lock().unwrap() = Some(server.clone());

        server.start().await.unwrap();
        assert!(saw_blocking_thread.load(Ordering::SeqCst));

        saw_blocking_thread.store(false, Ordering::SeqCst);
        let port = server.bound_port();
        let client = test_client();
        let resp = client
            .get(format!("http://127.0.0.1:{port}/api/health/status"))
            .header("X-WinPlate-Health-Token", TEST_TOKEN)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        assert!(saw_blocking_thread.load(Ordering::SeqCst));

        *server_cell.lock().unwrap() = None;
        server.stop().await;
    }

    #[tokio::test]
    async fn background_persist_coalesces_dirty_updates() {
        let dir = TempDirGuard::new("coalesce");
        let history_path = dir.path.join("health-heart-rate-history.json");
        let now_ms = Utc::now().timestamp_millis();
        let server = HealthSyncServer::new(
            HealthSyncConfig::new(TEST_TOKEN)
                .with_host("127.0.0.1")
                .with_port(0)
                .with_history_file_path(&history_path)
                .with_now_fn(Arc::new(move || now_ms)),
        )
        .unwrap();

        {
            let mut state = server.lock_state();
            state.heart_rate_history = vec![HeartRatePoint {
                sample_at: format_timestamp_ms(now_ms).unwrap(),
                heart_rate: 72.0,
            }];
            state.history_revision = 1;
        }

        // Trigger multiple rapid background persists concurrently.
        for _ in 0..16 {
            server.trigger_background_persist();
        }

        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let done = {
                    let state = server.lock_state();
                    state.persisted_revision >= 1
                        && !server.inner.persist_in_flight.load(Ordering::SeqCst)
                };
                if done {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("coalesced background persist should finish");

        let persisted: Value =
            serde_json::from_str(&fs::read_to_string(&history_path).unwrap()).unwrap();
        assert_eq!(persisted["points"][0]["heartRate"], 72.0);
    }
}
